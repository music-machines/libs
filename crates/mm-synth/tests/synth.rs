mod common;
use common::*;
use mm_midi::{Instrument, MidiMessage};
use mm_synth::{AdsrParams, Synth, SynthParams, Waveform};

/// A clean sine patch with an instant attack, so tones are easy to measure.
fn sine_patch() -> SynthParams {
    SynthParams {
        osc1: Waveform::Sine,
        osc2_level: 0.0,
        amp: AdsrParams::new(0.0005, 0.0, 1.0, 0.05),
        filter_cutoff: 18_000.0,
        filter_q: 0.7,
        filter_env_octaves: 0.0,
        filter_key_tracking: 0.0,
        gain: 0.5,
        ..SynthParams::default()
    }
}

#[test]
fn a_note_sounds_at_its_pitch() {
    for key in [45u8, 60, 69, 81] {
        let out = render(
            Synth::new(sine_patch(), SR),
            vec![on(0, key, 100)],
            24_000,
            256,
        );
        let f = zero_cross_hz(&out.l, 2_000, 22_000);
        assert!(
            (f - hz(key)).abs() < hz(key) * 0.002,
            "key {key}: {f} vs {}",
            hz(key)
        );
        let at = tone(&out.l, 2_000, 22_000, hz(key));
        let off_pitch = tone(&out.l, 2_000, 22_000, hz(key) * 1.5);
        assert!(
            at > 0.2 && at > 30.0 * off_pitch,
            "key {key}: {at} vs {off_pitch}"
        );
    }
}

#[test]
fn onset_lands_on_the_event_frame_and_silence_before_is_exact() {
    let start = 12_345u64;
    let out = render(
        Synth::new(sine_patch(), SR),
        vec![on(start, 69, 100)],
        30_000,
        100,
    );
    assert!(out.l[..start as usize].iter().all(|&s| s == 0.0));
    assert!(out.r[..start as usize].iter().all(|&s| s == 0.0));
    let onset = out.l.iter().position(|&s| s.abs() > 1e-3).unwrap();
    assert!(
        onset as u64 >= start && onset as u64 <= start + 60,
        "onset {onset}"
    );
}

#[test]
fn chord_contains_every_note_and_nothing_between() {
    let events = vec![on(0, 60, 100), on(0, 64, 100), on(0, 67, 100)];
    let out = render(Synth::new(sine_patch(), SR), events, 30_000, 512);
    for key in [60u8, 64, 67] {
        assert!(tone(&out.l, 4_000, 28_000, hz(key)) > 0.1, "key {key}");
    }
    assert!(tone(&out.l, 4_000, 28_000, hz(62)) < 0.02);
}

#[test]
fn release_fades_to_silence_and_frees_the_voice() {
    let mut s = Synth::new(sine_patch(), SR);
    s.event(MidiMessage::NoteOn {
        channel: 0,
        key: 69,
        velocity: 100,
    });
    assert_eq!(s.active_voices(), 1);
    let (mut l, mut r) = (vec![0.0; 4_800], vec![0.0; 4_800]);
    s.render(&mut l, &mut r);
    s.event(MidiMessage::NoteOff {
        channel: 0,
        key: 69,
        velocity: 0,
    });
    for _ in 0..10 {
        l.fill(0.0);
        s.render(&mut l, &mut r);
    }
    assert_eq!(s.active_voices(), 0);
    assert!(l.iter().all(|&x| x == 0.0));
}

#[test]
fn sustain_pedal_holds_released_notes() {
    let events = vec![
        cc(0, 64, 127),
        on(0, 69, 100),
        off(4_800, 69),
        cc(24_000, 64, 0),
    ];
    let out = render(Synth::new(sine_patch(), SR), events, 36_000, 256);
    assert!(rms(&out.l[10_000..22_000]) > 0.1, "held by the pedal");
    assert!(
        rms(&out.l[30_000..36_000]) < 1e-4,
        "released with the pedal"
    );
}

#[test]
fn pitch_bend_moves_the_pitch() {
    let events = vec![bend(0, 8191), on(0, 69, 100)];
    let out = render(Synth::new(sine_patch(), SR), events, 24_000, 256);
    let expect = 440.0 * 2f32.powf(2.0 / 12.0);
    let f = zero_cross_hz(&out.l, 2_000, 22_000);
    assert!((f - expect).abs() < 1.0, "{f} vs {expect}");
}

#[test]
fn the_mod_wheel_wavers_the_pitch_and_leaves_it_alone_at_rest() {
    let play = |wheel| {
        let events = vec![cc(0, 1, wheel), on(0, 69, 100)];
        render(Synth::new(sine_patch(), SR), events, 48_000, 256)
    };
    let (plain, wavering) = (play(0), play(127));
    let untouched = render(
        Synth::new(sine_patch(), SR),
        vec![on(0, 69, 100)],
        48_000,
        256,
    );
    assert_eq!(plain.l, untouched.l);
    // Pitch over short stretches swings either side of the note, up to half a semitone.
    let pitches: Vec<f32> = (1..19)
        .map(|i| zero_cross_hz(&wavering.l, i * 2_400, i * 2_400 + 2_400))
        .collect();
    let (lo, hi) = pitches
        .iter()
        .fold((f32::MAX, 0f32), |(lo, hi), &f| (lo.min(f), hi.max(f)));
    assert!(lo < 434.0 && hi > 446.0, "{pitches:?}");
    assert!(lo > 424.0 && hi < 456.0, "{pitches:?}");
}

#[test]
fn velocity_scales_level_and_controllers_set_volume_and_pan() {
    let quiet = render(
        Synth::new(sine_patch(), SR),
        vec![on(0, 69, 32)],
        12_000,
        256,
    );
    let loud = render(
        Synth::new(sine_patch(), SR),
        vec![on(0, 69, 127)],
        12_000,
        256,
    );
    let ratio = rms(&loud.l[2_000..]) / rms(&quiet.l[2_000..]);
    assert!((ratio - 127.0 / 32.0).abs() < 0.05, "{ratio}");

    let panned = render(
        Synth::new(sine_patch(), SR),
        vec![cc(0, 10, 0), on(0, 69, 100)],
        12_000,
        256,
    );
    assert!(rms(&panned.l[2_000..]) > 20.0 * rms(&panned.r[2_000..]));
    let soft = render(
        Synth::new(sine_patch(), SR),
        vec![cc(0, 7, 64), on(0, 69, 100)],
        12_000,
        256,
    );
    let full = render(
        Synth::new(sine_patch(), SR),
        vec![on(0, 69, 100)],
        12_000,
        256,
    );
    assert!((rms(&soft.l[2_000..]) / rms(&full.l[2_000..]) - 64.0 / 127.0).abs() < 0.02);
}

#[test]
fn the_filter_shapes_the_sound() {
    let patch = |cutoff| SynthParams {
        osc1: Waveform::Saw,
        osc2_level: 0.0,
        filter_cutoff: cutoff,
        filter_env_octaves: 0.0,
        filter_key_tracking: 0.0,
        amp: AdsrParams::new(0.001, 0.0, 1.0, 0.1),
        ..SynthParams::default()
    };
    let bright = render(
        Synth::new(patch(12_000.0), SR),
        vec![on(0, 57, 100)],
        24_000,
        256,
    );
    let dark = render(
        Synth::new(patch(300.0), SR),
        vec![on(0, 57, 100)],
        24_000,
        256,
    );
    // The 10th harmonic of 220 Hz.
    let h = 2_200.0;
    assert!(tone(&bright.l, 4_000, 22_000, h) > 20.0 * tone(&dark.l, 4_000, 22_000, h));
    // The fundamental is still there.
    assert!(tone(&dark.l, 4_000, 22_000, 220.0) > 0.05);
}

#[test]
fn voices_are_stolen_when_all_are_busy() {
    let p = SynthParams {
        voices: 4,
        ..sine_patch()
    };
    let mut s = Synth::new(p, SR);
    let keys = [60u8, 62, 64, 65, 67, 69];
    for (i, &k) in keys.iter().enumerate() {
        s.event(MidiMessage::NoteOn {
            channel: 0,
            key: k,
            velocity: 100,
        });
        assert_eq!(s.active_voices(), (i + 1).min(4));
    }
    let (mut l, mut r) = (vec![0.0; 24_000], vec![0.0; 24_000]);
    s.render(&mut l, &mut r);
    // The oldest two were stolen; the newest four sound.
    assert!(tone(&l, 4_000, 22_000, hz(60)) < 0.02);
    assert!(tone(&l, 4_000, 22_000, hz(62)) < 0.02);
    for &k in &keys[2..] {
        assert!(tone(&l, 4_000, 22_000, hz(k)) > 0.05, "key {k}");
    }
}

#[test]
fn a_releasing_voice_is_stolen_before_a_held_one() {
    let p = SynthParams {
        voices: 2,
        amp: AdsrParams::new(0.0005, 0.0, 1.0, 2.0),
        ..sine_patch()
    };
    let events = vec![
        on(0, 60, 100),
        on(100, 64, 100),
        off(2_000, 60),
        on(4_000, 72, 100),
    ];
    let out = render(Synth::new(p, SR), events, 24_000, 256);
    // Key 64 was still held, so it survives; 60 was releasing, so it was taken.
    assert!(tone(&out.l, 8_000, 22_000, hz(64)) > 0.1);
    assert!(tone(&out.l, 8_000, 22_000, hz(60)) < 0.02);
    assert!(tone(&out.l, 8_000, 22_000, hz(72)) > 0.1);
}

#[test]
fn output_is_identical_for_any_block_size() {
    let events = vec![
        bend(0, 2000),
        on(0, 48, 100),
        on(777, 55, 80),
        cc(1_500, 10, 20),
        on(2_001, 60, 127),
        off(9_001, 48),
        on(12_345, 67, 40),
        off(20_000, 55),
        cc(21_000, 64, 127),
        off(22_000, 67),
    ];
    let reference = render(
        Synth::new(SynthParams::default(), SR),
        events.clone(),
        40_000,
        1_024,
    );
    assert!(rms(&reference.l) > 0.01);
    for block in [1, 13, 32, 33, 100, 500] {
        let got = render(
            Synth::new(SynthParams::default(), SR),
            events.clone(),
            40_000,
            block,
        );
        assert!(
            got.l == reference.l && got.r == reference.r,
            "block size {block}"
        );
    }
}

#[test]
fn saw_is_band_limited_much_better_than_naive() {
    // A high saw: with PolyBLEP the energy above the harmonics' roll-off stays small.
    let p = SynthParams {
        osc1: Waveform::Saw,
        osc2_level: 0.0,
        filter_cutoff: 20_000.0,
        filter_env_octaves: 0.0,
        filter_key_tracking: 0.0,
        amp: AdsrParams::new(0.001, 0.0, 1.0, 0.1),
        ..SynthParams::default()
    };
    let out = render(Synth::new(p, SR), vec![on(0, 96, 100)], 24_000, 256); // 2093 Hz
    let f0 = hz(96);
    let fundamental = tone(&out.l, 2_000, 22_000, f0);
    // Inharmonic content (an aliased partial would land between harmonics).
    let between = tone(&out.l, 2_000, 22_000, f0 * 4.5);
    assert!(fundamental > 20.0 * between, "{fundamental} vs {between}");
}

#[test]
fn set_params_changes_a_sounding_note_without_retriggering() {
    let mut s = Synth::new(sine_patch(), SR);
    s.event(MidiMessage::NoteOn {
        channel: 0,
        key: 69,
        velocity: 100,
    });
    let (mut l, mut r) = (vec![0.0; 24_000], vec![0.0; 24_000]);
    s.render(&mut l, &mut r);
    let before = tone(&l, 4_000, 24_000, 440.0);
    s.set_params(SynthParams {
        gain: 0.25,
        voices: 1,
        ..sine_patch()
    });
    assert_eq!(s.params().voices, SynthParams::default().voices);
    let (mut l, mut r) = (vec![0.0; 24_000], vec![0.0; 24_000]);
    s.render(&mut l, &mut r);
    assert_eq!(s.active_voices(), 1, "the note is still sounding");
    let after = tone(&l, 4_000, 24_000, 440.0);
    assert!((after / before - 0.5).abs() < 0.02, "{after} vs {before}");
}
