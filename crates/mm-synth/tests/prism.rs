//! Prism judged by what it renders: spectra and envelopes. Nothing here was
//! listened to.

mod common;
use common::*;
use mm_midi::Instrument;
use mm_synth::{factory_presets, NativeInstrument, NativeKind, Patch, Prism};

const KIND: NativeKind = NativeKind::Prism;

/// A plain sine, held at full level, no filter, no velocity: the base of most
/// tests, which change one thing.
fn plain(values: &[(&str, f32)]) -> Patch {
    let base = [
        ("a_position", 0.0),
        ("filter1_type", 0.0),
        ("amp_attack", 0.001),
        ("amp_sustain", 1.0),
        ("amp_velocity", 0.0),
        ("gain", 0.5),
    ];
    KIND.patch(base.iter().chain(values).copied())
}

fn note(patch: &Patch, key: u8, frames: usize) -> mm_core::AudioClip {
    render(Prism::new(patch, SR), vec![on(0, key, 100)], frames, 256)
}

/// Level of harmonic `n` of `key`, over a steady second.
fn partial(x: &[f32], key: u8, n: f32) -> f32 {
    tone(x, 4_800, 52_800, hz(key) * n)
}

#[test]
fn every_parameter_has_a_unique_id_and_a_default_in_range() {
    let mut seen = std::collections::HashSet::new();
    for p in KIND.params() {
        assert!(seen.insert(p.id), "{} twice", p.id);
        assert!(!p.id.is_empty() && p.min < p.max, "{}", p.id);
        assert_eq!(p.clamp(p.default), p.default, "{}", p.id);
        if !p.choices.is_empty() {
            assert_eq!(p.max as usize + 1, p.choices.len(), "{}", p.id);
        }
    }
}

#[test]
fn the_wavetable_position_morphs_from_sine_to_saw_to_square() {
    let sine = note(&plain(&[]), 57, 60_000);
    assert!(partial(&sine.l, 57, 1.0) > 0.3);
    assert!(partial(&sine.l, 57, 2.0) < 0.005);
    let saw = note(&plain(&[("a_position", 0.6667)]), 57, 60_000);
    let ratio = partial(&saw.l, 57, 2.0) / partial(&saw.l, 57, 1.0);
    assert!(
        (ratio - 0.5).abs() < 0.05,
        "a saw's second harmonic: {ratio}"
    );
    let square = note(&plain(&[("a_position", 1.0)]), 57, 60_000);
    assert!(partial(&square.l, 57, 2.0) / partial(&square.l, 57, 1.0) < 0.05);
    assert!(partial(&square.l, 57, 3.0) / partial(&square.l, 57, 1.0) > 0.25);
}

#[test]
fn high_notes_do_not_alias() {
    // A saw at about 4.4 kHz: anything between its harmonics is aliasing.
    let x = note(&plain(&[("a_position", 0.6667)]), 109, 60_000);
    let f = partial(&x.l, 109, 1.0);
    for ratio in [0.37, 0.7, 1.45, 2.6] {
        let got = partial(&x.l, 109, ratio);
        assert!(got < f * 0.01, "{ratio}: {got} against {f}");
    }
}

#[test]
fn fm_adds_sidebands_at_the_ratio() {
    let x = note(
        &plain(&[("a_mode", 1.0), ("a_ratio", 3.0), ("a_fm", 1.0)]),
        57,
        60_000,
    );
    let carrier = partial(&x.l, 57, 1.0);
    // Sidebands at |1 ± 3k|: 2, 4, 5, 7; nothing at 3 or 6.
    for n in [2.0, 4.0] {
        assert!(partial(&x.l, 57, n) > carrier * 0.3, "{n}");
    }
    assert!(partial(&x.l, 57, 3.0) < carrier * 0.02);
    let none = note(&plain(&[("a_mode", 1.0), ("a_fm", 0.0)]), 57, 60_000);
    assert!(partial(&none.l, 57, 4.0) < 0.002);
}

#[test]
fn unison_detunes_and_widens() {
    let one = note(&plain(&[]), 69, 96_000);
    assert_eq!(one.l, one.r, "one copy is in the middle");
    let many = note(
        &plain(&[("a_unison", 7.0), ("a_detune", 40.0), ("a_spread", 1.0)]),
        69,
        96_000,
    );
    let difference: Vec<f32> = many.l.iter().zip(&many.r).map(|(a, b)| a - b).collect();
    assert!(rms(&difference) > 0.05, "the sides differ");
    // Seven tunings beat, so the level moves; a single sine's does not.
    let swing = |x: &[f32]| {
        let levels: Vec<f32> = x[4_800..].chunks(2_400).map(rms).collect();
        let max = levels.iter().copied().fold(0.0, f32::max);
        let min = levels.iter().copied().fold(f32::MAX, f32::min);
        max / min.max(1e-6)
    };
    assert!(swing(&one.l) < 1.05);
    assert!(swing(&many.l) > 1.3, "{}", swing(&many.l));
}

#[test]
fn each_filter_type_keeps_its_own_part_of_the_spectrum() {
    // A saw at 110 Hz into a filter at 880 Hz, its eighth harmonic.
    let through = |kind: f32| {
        let x = note(
            &plain(&[
                ("a_position", 0.6667),
                ("filter1_type", kind),
                ("filter1_cutoff", 880.0),
                ("filter1_key", 0.0),
                ("filter1_resonance", 0.0),
            ]),
            45,
            60_000,
        );
        [1.0, 8.0, 40.0].map(|n| partial(&x.l, 45, n))
    };
    let open = through(0.0);
    let kept = |kind: f32| {
        let got = through(kind);
        [0, 1, 2].map(|i| got[i] / open[i])
    };
    let [low12, low24, high12, high24, band, notch] = [1., 2., 3., 4., 5., 6.].map(kept);
    assert!(low12[0] > 0.9 && low12[2] < 0.1, "{low12:?}");
    assert!(low24[2] < low12[2] * 0.3, "{low24:?}");
    assert!(high12[0] < 0.05 && high12[2] > 0.9, "{high12:?}");
    assert!(high24[0] < high12[0] * 0.3, "{high24:?}");
    assert!(band[1] > 0.9 && band[0] < 0.3 && band[2] < 0.35, "{band:?}");
    assert!(
        notch[1] < 0.1 && notch[0] > 0.9 && notch[2] > 0.9,
        "{notch:?}"
    );
}

#[test]
fn filters_run_in_series_or_side_by_side() {
    let two = |routing: f32| {
        let x = note(
            &plain(&[
                ("a_position", 0.6667),
                ("filter1_type", 2.0),
                ("filter1_cutoff", 300.0),
                ("filter1_key", 0.0),
                ("filter2_type", 4.0),
                ("filter2_cutoff", 2000.0),
                ("filter2_key", 0.0),
                ("filter_routing", routing),
            ]),
            45,
            60_000,
        );
        (partial(&x.l, 45, 1.0), partial(&x.l, 45, 40.0))
    };
    let serial = two(0.0);
    let parallel = two(1.0);
    assert!(parallel.0 > serial.0 * 8.0, "{serial:?} {parallel:?}");
    assert!(parallel.1 > serial.1 * 8.0, "{serial:?} {parallel:?}");
}

#[test]
fn the_two_envelopes_shape_level_and_brightness() {
    let patch = plain(&[
        ("amp_attack", 0.1),
        ("amp_decay", 0.1),
        ("amp_sustain", 0.5),
        ("amp_release", 0.1),
    ]);
    let x = render(
        Prism::new(&patch, SR),
        vec![on(0, 69, 100), off(24_000, 69)],
        48_000,
        256,
    );
    let at = |ms: usize| rms(&x.l[ms * 48..(ms + 5) * 48]);
    assert!(at(10) < at(50) && at(50) < at(95), "attack rises");
    assert!((at(400) / at(95) - 0.5).abs() < 0.07, "sustain is half");
    assert!(at(650) < at(400) * 0.02, "release ends");

    // The mod envelope opens the filter and lets it fall.
    let patch = plain(&[
        ("a_position", 0.6667),
        ("filter1_type", 2.0),
        ("filter1_cutoff", 200.0),
        ("filter1_env", 6.0),
        ("mod_attack", 0.001),
        ("mod_decay", 0.2),
        ("mod_sustain", 0.0),
    ]);
    let x = note(&patch, 45, 48_000);
    let bright = |from: usize| tone(&x.l, from, from + 4_800, hz(45) * 12.0);
    assert!(bright(480) > bright(24_000) * 20.0);
}

#[test]
fn an_lfo_through_the_matrix_makes_vibrato_and_tremolo() {
    // LFO 1 to level (destination 14).
    let patch = plain(&[
        ("lfo1_rate", 4.0),
        ("mod1_source", 1.0),
        ("mod1_dest", 14.0),
        ("mod1_amount", 0.8),
    ]);
    let x = note(&patch, 81, 96_000);
    let levels: Vec<f32> = x.l[..48_000].chunks(1_200).map(rms).collect();
    let mean = levels.iter().sum::<f32>() / levels.len() as f32;
    let rises = levels
        .windows(2)
        .filter(|w| w[0] < mean && w[1] >= mean)
        .count();
    assert!((3..=5).contains(&rises), "four swells a second: {rises}");

    // To pitch (destination 1), the carrier spreads into sidebands.
    let patch = plain(&[
        ("lfo1_rate", 6.0),
        ("mod1_source", 1.0),
        ("mod1_dest", 1.0),
        ("mod1_amount", 0.2),
    ]);
    let x = note(&patch, 81, 96_000);
    let still = note(&plain(&[]), 81, 96_000);
    assert!(partial(&x.l, 81, 1.0) < partial(&still.l, 81, 1.0) * 0.8);
}

#[test]
fn a_synced_lfo_follows_the_tempo() {
    let patch = plain(&[
        // A quarter note, square, onto the level.
        ("lfo1_sync", 5.0),
        ("lfo1_shape", 3.0),
        ("mod1_source", 1.0),
        ("mod1_dest", 14.0),
        ("mod1_amount", -1.0),
    ]);
    for (bpm, beat) in [(120.0, 24_000usize), (60.0, 48_000)] {
        let mut synth = Prism::new(&patch, SR);
        synth.set_tempo(bpm);
        let x = render(synth, vec![on(0, 69, 100)], 96_000, 256);
        let at = |f: usize| rms(&x.l[f..f + 2_000]);
        // Silent for the first half of the beat, sounding for the second.
        assert!(at(2_000) < 0.01, "{bpm}");
        assert!(at(beat / 2 + 2_000) > 0.3, "{bpm}");
        assert!(at(beat + 2_000) < 0.01, "{bpm}");
    }
}

#[test]
fn velocity_the_wheel_and_the_bend_reach_the_sound() {
    let patch = plain(&[("amp_velocity", 1.0)]);
    let soft = render(Prism::new(&patch, SR), vec![on(0, 69, 32)], 9_600, 256);
    let hard = render(Prism::new(&patch, SR), vec![on(0, 69, 127)], 9_600, 256);
    assert!((rms(&hard.l) / rms(&soft.l) - 127.0 / 32.0).abs() < 0.1);

    let x = render(
        Prism::new(&plain(&[("bend_range", 12.0)]), SR),
        vec![bend(0, 8191), on(0, 57, 100)],
        48_000,
        256,
    );
    assert!((zero_cross_hz(&x.l, 4_800, 48_000) - 440.0).abs() < 1.0);

    // With no slot using it, the wheel is vibrato; routed, it is only the route.
    let wheel = |patch: &Patch| {
        let x = render(
            Prism::new(patch, SR),
            vec![cc(0, 1, 127), on(0, 81, 100)],
            96_000,
            256,
        );
        partial(&x.l, 81, 1.0)
    };
    let routed = plain(&[
        ("mod1_source", 7.0),
        ("mod1_dest", 10.0),
        ("mod1_amount", 0.1),
    ]);
    assert!(wheel(&plain(&[])) < wheel(&routed) * 0.8);
}

#[test]
fn mono_keeps_one_voice_returns_to_held_keys_and_glides() {
    let patch = plain(&[("voice_mode", 2.0), ("glide", 0.3)]);
    let events = vec![on(0, 57, 100), on(24_000, 69, 100), off(72_000, 69)];
    let x = render(Prism::new(&patch, SR), events, 120_000, 256);
    let near = |from: usize, to: usize, want: f32| {
        let got = zero_cross_hz(&x.l, from, to);
        assert!((got / want - 1.0).abs() < 0.01, "{from}: {got} for {want}");
    };
    near(12_000, 24_000, 220.0);
    let sliding = zero_cross_hz(&x.l, 24_500, 27_000);
    assert!(sliding > 240.0 && sliding < 420.0, "{sliding}");
    near(60_000, 72_000, 440.0);
    near(100_000, 120_000, 220.0);
    let mut synth = Prism::new(&patch, SR);
    for key in [50, 52, 54] {
        synth.event(on(0, key, 90).msg);
    }
    assert_eq!(synth.active_voices(), 1);
}

#[test]
fn a_render_does_not_depend_on_its_block_size() {
    let patch = KIND.patch(factory_presets(KIND)[9].values.iter().copied());
    let events = vec![on(100, 57, 90), on(7_001, 64, 70), off(20_000, 57)];
    let a = render(Prism::new(&patch, SR), events.clone(), 48_000, 1024);
    let b = render(Prism::new(&patch, SR), events, 48_000, 37);
    assert_eq!(a.l, b.l);
    assert_eq!(a.r, b.r);
}

#[test]
fn every_factory_preset_uses_real_parameters_and_sounds() {
    let mut names = std::collections::HashSet::new();
    for preset in factory_presets(KIND) {
        assert!(names.insert(preset.name), "{} twice", preset.name);
        for &(id, value) in preset.values {
            let i = KIND
                .index_of(id)
                .unwrap_or_else(|| panic!("{}: {id}", preset.name));
            assert_eq!(
                KIND.params()[i].clamp(value),
                value,
                "{}: {id}",
                preset.name
            );
        }
        let patch = KIND.patch(preset.values.iter().copied());
        let events = vec![on(0, 48, 100), off(96_000, 48)];
        let x = render(Prism::new(&patch, SR), events, 144_000, 512);
        let peak = x.l.iter().chain(&x.r).fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(
            x.l.iter().chain(&x.r).all(|v| v.is_finite()),
            "{}",
            preset.name
        );
        assert!(peak > 0.02, "{} is nearly silent: {peak}", preset.name);
        assert!(peak < 1.0, "{} is too loud: {peak}", preset.name);
    }
    assert!(names.len() >= 24);
}

#[test]
fn settings_change_while_a_note_sounds_and_bad_values_are_tamed() {
    let mut synth = Prism::new(&plain(&[]), SR);
    synth.event(on(0, 69, 100).msg);
    let (mut l, mut r) = (vec![0.0; 4_800], vec![0.0; 4_800]);
    synth.render(&mut l, &mut r);
    let mut wild = [f32::NAN; mm_synth::MAX_PARAMS];
    synth.set_patch(&wild);
    wild = [1e30; mm_synth::MAX_PARAMS];
    synth.set_patch(&wild);
    let (mut l, mut r) = (vec![0.0; 9_600], vec![0.0; 9_600]);
    synth.render(&mut l, &mut r);
    assert!(l.iter().chain(&r).all(|v| v.is_finite() && v.abs() < 40.0));
}
