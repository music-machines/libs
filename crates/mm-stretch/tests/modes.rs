//! The warping modes, checked on generated audio.

use mm_stretch::{track_pitch, warp_mode, Mode};

const RATE: u32 = 48_000;

fn tone(hz: f64, secs: f64) -> Vec<f32> {
    (0..(secs * f64::from(RATE)) as usize)
        .map(|i| {
            let p = std::f64::consts::TAU * hz * i as f64 / f64::from(RATE);
            (0.4 * p.sin() + 0.2 * (2.0 * p).sin()) as f32
        })
        .collect()
}

fn run(
    mode: Mode,
    audio: &[f32],
    anchors: &[(usize, usize)],
    hits: &[usize],
    len: usize,
) -> Vec<f32> {
    warp_mode(mode, &[audio], anchors, &[], hits, len, RATE, &mut |_| true)
        .unwrap()
        .remove(0)
}

fn energy(a: &[f32], from: f64, to: f64) -> f32 {
    let r = |s: f64| (s * f64::from(RATE)) as usize;
    a[r(from)..r(to)].iter().map(|x| x * x).sum::<f32>() / (r(to) - r(from)) as f32
}

fn pitch_of(a: &[f32]) -> f32 {
    let t = track_pitch(&[a], RATE, &mut |_| true).unwrap();
    let mut p: Vec<f32> = t.pitch.iter().copied().filter(|p| !p.is_nan()).collect();
    p.sort_by(f32::total_cmp);
    p[p.len() / 2]
}

#[test]
fn every_mode_makes_the_length_asked_for() {
    let audio = tone(220.0, 1.0);
    for mode in [
        Mode::Polyphonic,
        Mode::Monophonic,
        Mode::Slicing,
        Mode::Rhythmic,
        Mode::Speed,
    ] {
        let out = run(mode, &audio, &[], &[], 72_000);
        assert_eq!(out.len(), 72_000, "{mode:?}");
    }
}

#[test]
fn speed_changes_the_pitch_and_monophonic_keeps_it() {
    let audio = tone(220.0, 1.0);
    let (a4, a3) = (69.0, 57.0);
    let slow = run(Mode::Speed, &audio, &[], &[], 96_000);
    // Twice as long: an octave down, 220 Hz is A3, 110 Hz is A2.
    assert!(
        (pitch_of(&slow) - (a3 - 12.0)).abs() < 0.3,
        "{}",
        pitch_of(&slow)
    );
    let kept = run(Mode::Monophonic, &audio, &[], &[], 72_000);
    assert!((pitch_of(&kept) - a3).abs() < 0.3, "{}", pitch_of(&kept));
    let e = energy(&kept, 0.2, 1.3);
    assert!(e > 0.05 && e < 0.2, "{e}");
    let _ = a4;
}

fn clicks(at: &[f64]) -> Vec<f32> {
    let mut a = vec![0.0f32; RATE as usize];
    for &s in at {
        for n in 0..2400 {
            a[(s * f64::from(RATE)) as usize + n] =
                0.8 * (n as f32 * 0.9).sin() * (-(n as f32) / 500.0).exp();
        }
    }
    a
}

#[test]
fn slicing_moves_a_hit_whole_and_leaves_silence() {
    let audio = clicks(&[0.1, 0.3]);
    let hits = [4800, 14_400];
    // The second hit plays 0.2 s later.
    let anchor = [(14_400, 24_000)];
    let out = run(Mode::Slicing, &audio, &anchor, &hits, RATE as usize);
    assert!(energy(&out, 0.5, 0.55) > 0.01, "the moved hit");
    assert!(energy(&out, 0.35, 0.45) < 1e-6, "silence where it was");
    // As sharp as it was: same energy in its first 50 ms.
    let before = energy(&audio, 0.3, 0.35);
    let after = energy(&out, 0.5, 0.55);
    assert!((after / before - 1.0).abs() < 0.1, "{before} {after}");
}

#[test]
fn rhythmic_fills_the_room_with_the_tail() {
    // A short note then a held one.
    let mut audio = tone(220.0, 1.0);
    for (n, x) in audio.iter_mut().enumerate().take(24_000) {
        *x *= (-(n as f32) / 20_000.0).exp();
    }
    let out = run(
        Mode::Rhythmic,
        &audio,
        &[(24_000, 48_000)],
        &[24_000],
        96_000,
    );
    // Slicing leaves it silent, rhythmic keeps sounding.
    let slice = run(
        Mode::Slicing,
        &audio,
        &[(24_000, 48_000)],
        &[24_000],
        96_000,
    );
    assert!(energy(&out, 0.7, 0.9) > 0.002, "{}", energy(&out, 0.7, 0.9));
    assert!(energy(&slice, 0.7, 0.9) < 1e-6);
}

#[test]
fn cancelling_stops_each_mode() {
    let audio = tone(220.0, 1.0);
    for mode in [Mode::Monophonic, Mode::Slicing, Mode::Speed] {
        let r = warp_mode(mode, &[&audio], &[], &[], &[], 72_000, RATE, &mut |_| false);
        assert!(r.is_err(), "{mode:?}");
    }
}
