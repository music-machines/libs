//! Moving hits in time, checked on generated audio.

use mm_stretch::{onsets, stretch, warp, warp_along, Cancelled};

const RATE: u32 = 48_000;

fn run(audio: &[f32], anchors: &[(usize, usize)], len: usize) -> Vec<f32> {
    warp(&[audio], anchors, len, RATE, &mut |_| true)
        .unwrap()
        .remove(0)
}

fn noise(seed: &mut u32) -> f32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed as f32 / u32::MAX as f32 * 2.0 - 1.0
}

/// Short decaying hits of noise, and silence between them.
fn hits(at: &[usize], frames: usize) -> Vec<f32> {
    let mut seed = 9;
    let mut audio = vec![0.0; frames];
    for &a in at {
        for (i, x) in audio[a..].iter_mut().take(4000).enumerate() {
            *x += noise(&mut seed) * 0.7 * (-(i as f32) / 500.0).exp();
        }
    }
    audio
}

fn found(audio: &[f32]) -> Vec<usize> {
    let all = onsets(&[audio], RATE, &mut |_| true).unwrap();
    all.iter().map(|o| o.frame).collect()
}

#[test]
fn no_anchors_and_no_change_in_length_is_the_input() {
    let audio = hits(&[10_000], 48_000);
    assert_eq!(run(&audio, &[], audio.len()), audio);
    assert_eq!(run(&audio, &[(10_000, 10_000)], audio.len()), audio);
}

#[test]
fn no_anchors_is_a_plain_stretch() {
    let audio = hits(&[10_000, 30_000], 48_000);
    let plain = stretch(&[&audio], 60_000, RATE, &mut |_| true).unwrap();
    assert_eq!(run(&audio, &[], 60_000), plain[0]);
}

#[test]
fn hits_land_where_their_anchors_say() {
    let from = [24_000, 60_000, 96_000, 132_000];
    let to = [24_000, 70_123, 88_888, 132_000];
    let audio = hits(&from, 168_000);
    let anchors: Vec<_> = from.into_iter().zip(to).collect();
    let out = run(&audio, &anchors, audio.len());
    assert_eq!(out.len(), audio.len());
    let got = found(&out);
    assert_eq!(got.len(), 4, "{got:?}");
    for (g, t) in got.iter().zip(to) {
        assert!(g.abs_diff(t) <= 96, "{got:?}, not {to:?}");
    }
}

#[test]
fn a_hit_is_copied_as_it_is() {
    let audio = hits(&[30_000, 80_000], 120_000);
    let out = run(&audio, &[(30_000, 41_000), (80_000, 72_000)], 120_000);
    for (from, to) in [(30_000, 41_000), (80_000, 72_000)] {
        let worst = (0..600)
            .map(|i| (out[to + i] - audio[from + i]).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 0.02, "the hit at {from} changed by {worst}");
    }
    // And nothing of it is left behind, or heard early.
    let peak = |a: usize, b: usize| out[a..b].iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!(
        peak(30_000, 38_000) < 0.02,
        "left behind: {}",
        peak(30_000, 38_000)
    );
    assert!(
        peak(64_000, 71_000) < 0.02,
        "heard early: {}",
        peak(64_000, 71_000)
    );
}

#[test]
fn pitch_is_kept_between_anchors() {
    let hz = 440.0;
    let audio: Vec<f32> = (0..192_000)
        .map(|i| 0.4 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin())
        .collect();
    let out = run(&audio, &[(96_000, 130_000)], 192_000);
    for part in [&out[30_000..110_000], &out[145_000..180_000]] {
        let rises = part
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        let got = rises as f32 * RATE as f32 / part.len() as f32;
        assert!((got - hz).abs() < 6.0, "{got} Hz");
    }
}

#[test]
fn anchors_out_of_order_or_out_of_range_are_left_out() {
    let audio = hits(&[20_000], 48_000);
    let good = run(&audio, &[(20_000, 26_000)], 48_000);
    let messy = run(
        &audio,
        &[(20_000, 26_000), (10_000, 30_000), (60_000, 40_000)],
        48_000,
    );
    assert_eq!(good, messy);
}

#[test]
fn channels_move_together() {
    let audio = hits(&[20_000], 72_000);
    let out = warp(
        &[&audio, &audio],
        &[(20_000, 33_000)],
        72_000,
        RATE,
        &mut |_| true,
    )
    .unwrap();
    assert_eq!(out[0], out[1]);
}

#[test]
fn it_can_be_cancelled() {
    let audio = vec![0.1; 48_000];
    let stopped = warp(&[&audio], &[(10_000, 20_000)], 48_000, RATE, &mut |_| false);
    assert_eq!(stopped, Err(Cancelled));
}

#[test]
fn bends_move_hits_between_them_without_holding_the_audio() {
    let audio = hits(&[24_000, 72_000], 96_000);
    // The first half twice as long, the second as it was.
    let out = warp_along(
        &[&audio],
        &[],
        &[(48_000, 96_000)],
        144_000,
        RATE,
        &mut |_| true,
    )
    .unwrap()
    .remove(0);
    let got = found(&out);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got[0].abs_diff(48_000) < 1_500, "{got:?}");
    assert!(got[1].abs_diff(120_000) < 1_500, "{got:?}");

    // Many close together, all on one line, are the plain stretch.
    let bends: Vec<(usize, usize)> = (1..96).map(|i| (i * 1_000, i * 1_250)).collect();
    let bent = warp_along(&[&audio], &[], &bends, 120_000, RATE, &mut |_| true)
        .unwrap()
        .remove(0);
    let plain = stretch(&[&audio], 120_000, RATE, &mut |_| true)
        .unwrap()
        .remove(0);
    let apart = bent
        .iter()
        .zip(&plain)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(apart < 1e-3, "{apart}");
}
