//! The keyboard instruments judged by what they render: spectra and envelopes.
//! Nothing here was listened to.

mod common;
use common::*;
use mm_core::AudioClip;
use mm_midi::{FrameEvent, Instrument};
use mm_synth::{factory_presets, NativeKind, Patch};

/// A new instrument, seen as the plain instrument a graph would play.
fn build(kind: NativeKind, patch: &Patch) -> Box<dyn Instrument> {
    kind.build(patch, SR)
}

fn play(
    kind: NativeKind,
    values: &[(&str, f32)],
    events: Vec<FrameEvent>,
    frames: usize,
) -> AudioClip {
    let patch = kind.patch(values.iter().copied());
    render(build(kind, &patch), events, frames, 256)
}

fn held(kind: NativeKind, values: &[(&str, f32)], key: u8, velocity: u8) -> AudioClip {
    play(kind, values, vec![on(0, key, velocity)], 96_000)
}

fn level(x: &AudioClip, from_ms: usize, to_ms: usize) -> f32 {
    rms(&x.l[from_ms * 48..to_ms * 48])
}

/// Harmonic `n` of `key` against its fundamental, over `from..from + 100 ms`.
fn harmonic(x: &AudioClip, key: u8, n: f32, from_ms: usize) -> f32 {
    let (a, b) = (from_ms * 48, (from_ms + 100) * 48);
    tone(&x.l, a, b, hz(key) * n) / tone(&x.l, a, b, hz(key))
}

#[test]
fn the_tine_piano_barks_when_hit_hard_pings_and_dies_away() {
    let kind = NativeKind::TinePiano;
    let soft = held(kind, &[], 57, 30);
    let hard = held(kind, &[], 57, 127);
    assert!((hz(57) - zero_cross_hz(&soft.l, 24_000, 48_000)).abs() < 1.0);
    let bark = |x: &AudioClip| harmonic(x, 57, 2.0, 100) + harmonic(x, 57, 3.0, 100);
    assert!(
        bark(&hard) > bark(&soft) * 1.3,
        "{} {}",
        bark(&hard),
        bark(&soft)
    );
    // The bar partial, not a harmonic, is there at the start and gone later.
    let bell = |ms: usize| harmonic(&hard, 57, 6.27, ms);
    assert!(
        bell(10) > 0.03 && bell(900) < bell(10) * 0.2,
        "{} {}",
        bell(10),
        bell(900)
    );
    assert!(level(&hard, 1_500, 1_900) < level(&hard, 100, 500) * 0.7);
    let released = play(kind, &[], vec![on(0, 57, 100), off(24_000, 57)], 72_000);
    assert!(level(&released, 900, 1_000) < level(&released, 400, 500) * 0.02);
}

#[test]
fn the_tremolo_sways_from_side_to_side() {
    let x = held(
        NativeKind::TinePiano,
        &[("tremolo", 1.0), ("tremolo_rate", 4.0), ("decay", 12.0)],
        69,
        90,
    );
    // Over one cycle of 250 ms, each side leads once.
    let balance = |ms: usize| {
        let range = ms * 48..(ms + 20) * 48;
        rms(&x.l[range.clone()]) / rms(&x.r[range])
    };
    assert!(
        balance(52) > 2.0 && balance(177) < 0.5,
        "{} {}",
        balance(52),
        balance(177)
    );
}

#[test]
fn the_clav_is_in_tune_decays_and_is_damped_on_release() {
    let kind = NativeKind::Clav;
    for key in [36, 60, 84] {
        let x = held(kind, &[("decay", 6.0)], key, 100);
        let at = |f: f32| tone(&x.l, 4_800, 28_800, f);
        // The fundamental is where it should be, not a quarter tone off.
        assert!(at(hz(key)) > at(hz(key) * 1.03) * 3.0, "{key} sharp");
        assert!(at(hz(key)) > at(hz(key) / 1.03) * 3.0, "{key} flat");
    }
    let x = held(kind, &[], 48, 100);
    assert!(level(&x, 1_500, 1_900) < level(&x, 50, 450) * 0.3);
    let x = play(kind, &[], vec![on(0, 48, 100), off(24_000, 48)], 48_000);
    assert!(level(&x, 650, 700) < level(&x, 400, 500) * 0.05);
    let muted = held(kind, &[("mute", 1.0)], 48, 100);
    let open = held(kind, &[], 48, 100);
    assert!(level(&muted, 400, 500) < level(&open, 400, 500) * 0.3);
}

#[test]
fn the_clav_pickups_each_hear_their_own_part_of_the_string() {
    let spectrum = |pickups: f32| {
        let x = held(
            NativeKind::Clav,
            &[("pickups", pickups), ("wah", 0.0)],
            45,
            100,
        );
        [1.0, 2.0, 3.0, 4.0, 5.0, 6.0].map(|n| harmonic(&x, 45, n, 50))
    };
    let all = [0.0, 1.0, 2.0, 3.0].map(spectrum);
    for i in 0..4 {
        for j in i + 1..4 {
            let difference: f32 = all[i].iter().zip(&all[j]).map(|(a, b)| (a - b).abs()).sum();
            assert!(difference > 0.2, "{i} {j}: {:?} {:?}", all[i], all[j]);
        }
    }
}

const BARS: [(&str, f32); 9] = [
    ("bar16", 0.5),
    ("bar5", 1.5),
    ("bar8", 1.0),
    ("bar4", 2.0),
    ("bar2_2", 3.0),
    ("bar2", 4.0),
    ("bar1_3", 5.0),
    ("bar1_1", 6.0),
    ("bar1", 8.0),
];

/// The organ with every bar in, no rotary, click or leakage, and `more`.
fn organ(more: &[(&str, f32)], events: Vec<FrameEvent>, frames: usize) -> AudioClip {
    let mut values: Vec<(&str, f32)> = BARS.iter().map(|b| (b.0, 0.0)).collect();
    values.extend([("rotary", 0.0), ("click", 0.0), ("leakage", 0.0)]);
    values.extend_from_slice(more);
    play(NativeKind::Organ, &values, events, frames)
}

#[test]
fn each_drawbar_sounds_its_own_pipe() {
    for (bar, ratio) in BARS {
        let x = organ(&[(bar, 8.0)], vec![on(0, 57, 100)], 48_000);
        for (_, other) in BARS {
            let got = tone(&x.l, 4_800, 48_000, hz(57) * other);
            if other == ratio {
                assert!(got > 0.03, "{bar}: {got}");
            } else {
                assert!(got < 0.002, "{bar} also sounds {other}: {got}");
            }
        }
    }
    let full = organ(&[("bar8", 8.0)], vec![on(0, 57, 100)], 24_000);
    let part = organ(&[("bar8", 6.0)], vec![on(0, 57, 100)], 24_000);
    // Two steps of a drawbar are 6 dB.
    assert!((level(&full, 100, 400) / level(&part, 100, 400) - 2.0).abs() < 0.05);
}

#[test]
fn percussion_fades_and_only_sounds_on_a_detached_key() {
    let events = vec![on(0, 57, 100), on(48_000, 64, 100)];
    let x = organ(&[("percussion", 2.0)], events, 96_000);
    let third = |ms: usize, key: u8| tone(&x.l, ms * 48, (ms + 50) * 48, hz(key) * 3.0);
    assert!(third(10, 57) > 0.02);
    assert!(third(800, 57) < third(10, 57) * 0.02);
    // The second key came while the first was held: no percussion.
    assert!(third(1_010, 64) < 0.002, "{}", third(1_010, 64));
}

#[test]
fn key_click_and_scanner_vibrato() {
    let clicked = organ(
        &[("bar8", 8.0), ("click", 1.0)],
        vec![on(0, 33, 100)],
        24_000,
    );
    let clean = organ(&[("bar8", 8.0)], vec![on(0, 33, 100)], 24_000);
    assert!(level(&clicked, 0, 3) > level(&clean, 0, 3) * 3.0);
    let steady = organ(&[("bar8", 8.0)], vec![on(0, 81, 100)], 96_000);
    let shaken = organ(
        &[("bar8", 8.0), ("vibrato", 3.0)],
        vec![on(0, 81, 100)],
        96_000,
    );
    let carrier = |x: &AudioClip| tone(&x.l, 4_800, 96_000, hz(81));
    assert!(carrier(&shaken) < carrier(&steady) * 0.6);
}

/// How many times a second the level swells, over `from..from + 1 s`.
fn swells(x: &[f32], from: usize) -> usize {
    let levels: Vec<f32> = x[from..from + 48_000].chunks(1_920).map(rms).collect();
    let mean = levels.iter().sum::<f32>() / levels.len() as f32;
    levels
        .windows(2)
        .filter(|w| w[0] < mean && w[1] >= mean)
        .count()
}

#[test]
fn the_rotary_speaker_spins_slow_or_fast_and_takes_time_to_change() {
    let at = |speed: f32| {
        organ(
            &[("bar1_3", 8.0), ("rotary", speed), ("rotary_width", 1.0)],
            vec![on(0, 81, 100)],
            96_000,
        )
    };
    assert!(swells(&at(1.0).l, 24_000) <= 2);
    let fast = swells(&at(2.0).l, 24_000);
    assert!((5..=8).contains(&fast), "{fast}");
    let x = at(2.0);
    assert_ne!(x.l, x.r, "two microphones");
    // The mod wheel speeds up a slow speaker, not at once.
    let x = organ(
        &[("bar1_3", 8.0), ("rotary", 1.0)],
        vec![on(0, 81, 100), cc(48_000, 1, 127)],
        336_000,
    );
    assert!(swells(&x.l, 288_000) >= 5);
    assert!(swells(&x.l, 48_000) < swells(&x.l, 288_000));
}

#[test]
fn every_keyboard_preset_uses_real_parameters_and_sounds() {
    for kind in [NativeKind::TinePiano, NativeKind::Clav, NativeKind::Organ] {
        let presets = factory_presets(kind);
        assert!(presets.len() >= 6);
        for preset in presets {
            for &(id, value) in preset.values {
                let i = kind
                    .index_of(id)
                    .unwrap_or_else(|| panic!("{}: {id}", preset.name));
                assert_eq!(
                    kind.params()[i].clamp(value),
                    value,
                    "{}: {id}",
                    preset.name
                );
            }
            // A four-note chord, the loudest these will usually be.
            let mut events: Vec<_> = [48, 55, 60, 64].map(|k| on(0, k, 110)).to_vec();
            events.extend([48, 55, 60, 64].map(|k| off(48_000, k)));
            let x = play(kind, preset.values, events, 96_000);
            assert!(
                x.l.iter().chain(&x.r).all(|v| v.is_finite()),
                "{}",
                preset.name
            );
            let peak = x.l.iter().chain(&x.r).fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(peak > 0.05, "{} is nearly silent: {peak}", preset.name);
            assert!(peak < 1.2, "{} is too loud: {peak}", preset.name);
        }
    }
}

#[test]
fn keyboard_renders_do_not_depend_on_block_size() {
    for kind in [NativeKind::TinePiano, NativeKind::Clav, NativeKind::Organ] {
        let events = vec![on(100, 57, 90), on(7_001, 64, 70), off(20_000, 57)];
        let a = render(build(kind, &kind.defaults()), events.clone(), 36_000, 1024);
        let b = render(build(kind, &kind.defaults()), events, 36_000, 37);
        let d = a.l.iter().zip(&b.l).position(|(x, y)| x != y);
        assert!(d.is_none(), "{kind:?}");
    }
}
