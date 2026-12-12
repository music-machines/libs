mod common;
use std::sync::Arc;

use common::*;
use mm_core::AudioClip;
use mm_midi::{Instrument, MidiMessage};
use mm_synth::{Sampler, SamplerParams, Zone};

/// One second of a pure tone at `freq`, stereo.
fn sine(freq: f32, rate: u32, seconds: f32) -> Arc<AudioClip> {
    let l: Vec<f32> = (0..(rate as f32 * seconds) as usize)
        .map(|i| (i as f32 / rate as f32 * freq * std::f32::consts::TAU).sin() * 0.8)
        .collect();
    Arc::new(AudioClip {
        sample_rate: rate,
        r: l.clone(),
        l,
    })
}

fn sampler(zones: Vec<Zone>) -> Sampler {
    Sampler::new(zones, SamplerParams::default(), SR)
}

#[test]
fn keys_play_the_sample_at_the_mapped_pitch() {
    // 220 Hz sample, root key A3 (57).
    let zone = Zone::new(sine(220.0, SR, 2.0), 57);
    for (key, want) in [
        (57u8, 220.0),
        (69, 440.0),
        (45, 110.0),
        (64, 220.0 * 2f32.powf(7.0 / 12.0)),
    ] {
        let out = render(
            sampler(vec![zone.clone()]),
            vec![on(0, key, 100)],
            40_000,
            256,
        );
        let f = zero_cross_hz(&out.l, 1_000, 30_000);
        assert!((f - want).abs() < want * 0.003, "key {key}: {f} vs {want}");
    }
}

#[test]
fn sample_rate_differences_are_compensated() {
    let zone = Zone::new(sine(441.0, 44_100, 2.0), 69);
    let out = render(sampler(vec![zone]), vec![on(0, 69, 100)], 40_000, 256);
    let f = zero_cross_hz(&out.l, 1_000, 30_000);
    assert!((f - 441.0).abs() < 1.0, "{f}");
}

#[test]
fn fine_tuning_and_pitch_bend() {
    let mut zone = Zone::new(sine(440.0, SR, 2.0), 69);
    zone.tune_cents = 100.0;
    let out = render(
        sampler(vec![zone.clone()]),
        vec![on(0, 69, 100)],
        30_000,
        256,
    );
    let want = 440.0 * 2f32.powf(1.0 / 12.0);
    assert!((zero_cross_hz(&out.l, 1_000, 28_000) - want).abs() < 1.0);

    zone.tune_cents = 0.0;
    let out = render(
        sampler(vec![zone]),
        vec![bend(0, -8192), on(0, 69, 100)],
        30_000,
        256,
    );
    let want = 440.0 * 2f32.powf(-2.0 / 12.0);
    assert!((zero_cross_hz(&out.l, 1_000, 28_000) - want).abs() < 1.0);
}

#[test]
fn zones_are_chosen_by_key_and_velocity() {
    let low = Zone::new(sine(100.0, SR, 1.0), 60).keys(0, 59);
    let soft = Zone::new(sine(300.0, SR, 1.0), 60)
        .keys(60, 127)
        .velocities(1, 63);
    let loud = Zone::new(sine(500.0, SR, 1.0), 60)
        .keys(60, 127)
        .velocities(64, 127);
    let zones = vec![low, soft, loud];
    // Peak level is about 0.31 at velocity 100 and 0.09 at velocity 30.
    let at = |key, vel, f: f32| {
        let out = render(sampler(zones.clone()), vec![on(0, key, vel)], 12_000, 256);
        tone(&out.l, 1_000, 11_000, f)
    };
    assert!(at(59, 100, 100.0 * 2f32.powf(-1.0 / 12.0)) > 0.1);
    assert!(at(60, 30, 300.0) > 0.05 && at(60, 30, 500.0) < 0.02);
    assert!(at(60, 100, 500.0) > 0.1 && at(60, 100, 300.0) < 0.02);
    // No zone, no sound.
    let none = render(
        sampler(vec![Zone::new(sine(200.0, SR, 1.0), 60).keys(60, 60)]),
        vec![on(0, 90, 100)],
        4_800,
        256,
    );
    assert!(none.l.iter().all(|&s| s == 0.0));
}

#[test]
fn playback_ends_with_the_sample_and_frees_the_voice() {
    let mut s = sampler(vec![Zone::new(sine(440.0, SR, 0.05), 69)]);
    s.event(MidiMessage::NoteOn {
        channel: 0,
        key: 69,
        velocity: 100,
    });
    let (mut l, mut r) = (vec![0.0; 4_800], vec![0.0; 4_800]);
    s.render(&mut l, &mut r);
    assert_eq!(s.active_voices(), 0);
    assert!(l[4_000..].iter().all(|&x| x == 0.0));
}

#[test]
fn loops_sustain_while_held_and_one_shots_ignore_note_off() {
    let mut looped = Zone::new(sine(480.0, SR, 0.1), 69); // 4800 frames, 48 whole cycles
    looped.loop_range = Some((0, 4_800));
    let out = render(
        sampler(vec![looped]),
        vec![on(0, 69, 100), off(60_000, 69)],
        70_000,
        256,
    );
    assert!(
        rms(&out.l[20_000..50_000]) > 0.15,
        "still sounding long after the sample ended"
    );
    assert!(rms(&out.l[69_000..]) < 1e-3, "released");
    assert!(
        (zero_cross_hz(&out.l, 10_000, 50_000) - 480.0).abs() < 1.0,
        "the loop is seamless"
    );

    let mut shot = Zone::new(sine(440.0, SR, 0.5), 69);
    shot.one_shot = true;
    let out = render(
        sampler(vec![shot]),
        vec![on(0, 69, 100), off(1_000, 69)],
        20_000,
        256,
    );
    assert!(rms(&out.l[10_000..20_000]) > 0.15);
}

#[test]
fn output_is_identical_for_any_block_size() {
    let zones = vec![Zone::new(sine(330.0, 44_100, 3.0), 64)];
    let events = vec![
        on(0, 60, 90),
        on(555, 67, 100),
        bend(2_000, 3000),
        off(10_000, 60),
        on(15_001, 72, 70),
        cc(20_000, 10, 100),
    ];
    let reference = render(sampler(zones.clone()), events.clone(), 40_000, 1_024);
    for block in [1, 31, 32, 200] {
        let got = render(sampler(zones.clone()), events.clone(), 40_000, block);
        assert!(
            got.l == reference.l && got.r == reference.r,
            "block {block}"
        );
    }
}
