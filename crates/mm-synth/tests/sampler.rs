mod common;
use std::sync::Arc;

use common::*;
use mm_core::{AudioClip, VoiceFeed};
use mm_midi::{Instrument, MidiMessage};
use mm_synth::{AdsrParams, Sampler, SamplerParams, Zone, ZoneFilter, ZoneFilterKind, ZoneLfo};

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

fn hit(s: &mut Sampler, key: u8, velocity: u8) {
    s.event(MidiMessage::NoteOn {
        channel: 0,
        key,
        velocity,
    });
}

fn kill(s: &mut Sampler) {
    s.event(MidiMessage::ControlChange {
        channel: 0,
        controller: 120,
        value: 0,
    });
}

fn pull(s: &mut Sampler, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
    s.render(&mut l, &mut r);
    (l, r)
}

#[test]
fn zones_in_a_round_robin_take_turns_per_key() {
    let zone = |freq, turn| {
        let mut z = Zone::new(sine(freq, SR, 1.0), 60);
        z.round_robin = turn;
        z
    };
    let alone = |freq, key| {
        let mut s = sampler(vec![Zone::new(sine(freq, SR, 1.0), 60)]);
        hit(&mut s, key, 127);
        pull(&mut s, 2000)
    };
    // Listed out of order: the numbers say who is first.
    let mut s = sampler(vec![zone(500.0, 2), zone(300.0, 1), zone(700.0, 3)]);
    for (key, freq) in [
        (60, 300.0),
        (60, 500.0),
        (62, 300.0),
        (60, 700.0),
        (60, 300.0),
    ] {
        kill(&mut s);
        hit(&mut s, key, 127);
        assert_eq!(pull(&mut s, 2000), alone(freq, key), "{key} {freq}");
    }
}

#[test]
fn a_streamed_zone_sounds_like_the_whole_sample() {
    let whole = sine(317.0, SR, 3.0);
    let head = Arc::new(AudioClip {
        sample_rate: SR,
        l: whole.l[..4_000].to_vec(),
        r: whole.r[..4_000].to_vec(),
    });
    let play = |zone: Zone| {
        let mut s = sampler(vec![zone]);
        hit(&mut s, 67, 100);
        pull(&mut s, 60_000)
    };
    for looped in [None, Some((1_000, 90_001)), Some((20_000, 30_011))] {
        let mut plain = Zone::new(whole.clone(), 60);
        plain.loop_range = looped;
        let mut streamed = Zone::new(head.clone(), 60).streamed(whole.clone(), 0);
        streamed.loop_range = looped;
        assert_eq!(play(plain), play(streamed), "{looped:?}");
    }
}

#[test]
fn a_streamed_voice_says_where_it_is() {
    let clip = sine(100.0, SR, 3.0);
    let feed = Arc::new(VoiceFeed::new(16));
    let zone = Zone::new(clip.clone(), 60).streamed(clip, 3);
    let mut s = sampler(vec![zone]).with_feed(feed.clone());
    assert_eq!(feed.reads().count(), 0);
    hit(&mut s, 72, 100);
    pull(&mut s, 960);
    let read: Vec<_> = feed.reads().collect();
    assert_eq!((read[0].stream, read[0].at, read[0].step), (3, 1920, 2.0));
    kill(&mut s);
    assert_eq!(feed.reads().count(), 0);
}

/// The biggest jump between neighbouring samples, which a click raises.
fn biggest_step(x: &[f32]) -> f32 {
    x.windows(2).fold(0.0, |m, w| m.max((w[1] - w[0]).abs()))
}

/// A loop of a 100 Hz sine that ends a third of a cycle off where it started.
fn uneven_loop(crossfade: usize) -> Zone {
    let mut zone = Zone::new(sine(100.0, SR, 1.0), 60);
    zone.loop_range = Some((9_600, 9_600 + 10 * 480 + 160));
    zone.crossfade = crossfade;
    zone
}

fn play_zone(zone: Zone, key: u8, frames: usize) -> AudioClip {
    render(sampler(vec![zone]), vec![on(0, key, 127)], frames, 256)
}

#[test]
fn a_crossfade_takes_the_click_out_of_an_uneven_loop() {
    let clicked = play_zone(uneven_loop(0), 60, 48_000);
    let faded = play_zone(uneven_loop(2_400), 60, 48_000);
    // Past the attack; a 100 Hz sine moves at most about 0.007 a sample here.
    let (a, b) = (
        biggest_step(&clicked.l[1_000..]),
        biggest_step(&faded.l[1_000..]),
    );
    assert!(a > 0.1, "{a}");
    assert!(b < 0.01, "{b}");
    // Before the fade begins the two are the same.
    assert_eq!(clicked.l[..9_600], faded.l[..9_600]);
}

#[test]
fn a_crossfade_longer_than_it_can_be_is_cut_short() {
    let mut zone = uneven_loop(1_000_000);
    zone.loop_range = Some((100, 9_700));
    let out = play_zone(zone, 60, 48_000);
    assert!(out.l.iter().all(|v| v.is_finite()));
    assert!(rms(&out.l[20_000..]) > 0.05);
}

#[test]
fn a_streamed_loop_crossfades_like_one_in_memory() {
    let zone = uneven_loop(2_400);
    let head = Arc::new(AudioClip {
        sample_rate: SR,
        l: zone.sample.l[..500].to_vec(),
        r: zone.sample.r[..500].to_vec(),
    });
    let mut streamed = Zone::new(head, 60).streamed(zone.sample.clone(), 0);
    streamed.loop_range = zone.loop_range;
    streamed.crossfade = zone.crossfade;
    let feed = Arc::new(VoiceFeed::new(16));
    let mut s = sampler(vec![streamed]).with_feed(feed.clone());
    s.event(MidiMessage::NoteOn {
        channel: 0,
        key: 60,
        velocity: 127,
    });
    let (mut l, mut r) = (vec![0.0; 48_000], vec![0.0; 48_000]);
    s.render(&mut l, &mut r);
    assert_eq!(l, play_zone(zone, 60, 48_000).l);
    let read = feed.reads().next().unwrap();
    assert_eq!(read.crossfade, 2_400);
}

fn low_pass(cutoff_hz: f32) -> ZoneFilter {
    ZoneFilter {
        kind: ZoneFilterKind::LowPass,
        cutoff_hz,
        resonance: 0.0,
        key_track: 0.0,
        velocity_octaves: 0.0,
        env_octaves: 0.0,
        env: AdsrParams::new(0.001, 0.0, 1.0, 0.1),
    }
}

/// A 4 kHz tone through `filter`, against the same tone unfiltered.
fn through(filter: ZoneFilter, velocity: u8, from: usize) -> f32 {
    let mut zone = Zone::new(sine(4_000.0, SR, 2.0), 60);
    let hit = |zone: Zone| render(sampler(vec![zone]), vec![on(0, 60, velocity)], 48_000, 256);
    let open = hit(zone.clone());
    zone.filter = Some(filter);
    let shut = hit(zone);
    rms(&shut.l[from..from + 4_800]) / rms(&open.l[from..from + 4_800])
}

#[test]
fn a_zone_filters_its_own_voices() {
    assert!(through(low_pass(500.0), 127, 4_800) < 0.03);
    assert!(through(low_pass(18_000.0), 127, 4_800) > 0.9);
    let high = ZoneFilter {
        kind: ZoneFilterKind::HighPass,
        ..low_pass(500.0)
    };
    assert!(through(high, 127, 4_800) > 0.9);
    // A soft hit is darker.
    let by_velocity = ZoneFilter {
        velocity_octaves: 5.0,
        ..low_pass(8_000.0)
    };
    assert!(through(by_velocity, 127, 4_800) > 0.8);
    assert!(through(by_velocity, 20, 4_800) < 0.05);
    // The envelope opens the filter and lets it close again.
    let swept = ZoneFilter {
        env_octaves: 5.0,
        env: AdsrParams::new(0.001, 0.2, 0.0, 0.1),
        ..low_pass(300.0)
    };
    let (early, late) = (through(swept, 127, 480), through(swept, 127, 40_000));
    assert!(early > 0.15, "{early}");
    assert!(late < 0.02, "{late}");
}

#[test]
fn a_zone_lfo_shakes_pitch_level_and_cutoff() {
    let mut zone = Zone::new(sine(1_000.0, SR, 3.0), 60);
    zone.lfo = Some(ZoneLfo {
        rate_hz: 2.0,
        tremolo: 1.0,
        ..ZoneLfo::default()
    });
    let x = play_zone(zone.clone(), 60, 48_000);
    // A quarter of the way through a cycle it is full, three quarters silent.
    assert!(rms(&x.l[5_500..6_500]) > 0.2);
    assert!(rms(&x.l[17_500..18_500]) < 0.03);
    zone.lfo = Some(ZoneLfo {
        rate_hz: 2.0,
        pitch_cents: 1_200.0,
        ..ZoneLfo::default()
    });
    let x = play_zone(zone.clone(), 60, 48_000);
    assert!(zero_cross_hz(&x.l, 5_500, 6_500) > 1_900.0);
    assert!(zero_cross_hz(&x.l, 17_000, 19_000) < 600.0);
    zone.filter = Some(low_pass(1_000.0));
    zone.lfo = Some(ZoneLfo {
        rate_hz: 2.0,
        filter_octaves: 4.0,
        ..ZoneLfo::default()
    });
    let x = play_zone(zone, 60, 48_000);
    assert!(rms(&x.l[5_500..6_500]) > rms(&x.l[17_500..18_500]) * 20.0);
}

#[test]
fn an_exclusive_class_cuts_its_own_and_a_zone_may_have_its_own_envelope() {
    let tone = |freq, key: u8, exclusive| {
        let mut zone = Zone::new(sine(freq, SR, 2.0), key).keys(key, key);
        zone.exclusive = exclusive;
        zone
    };
    let zones = || {
        vec![
            tone(500.0, 60, 1),
            tone(2_000.0, 61, 1),
            tone(3_000.0, 62, 0),
        ]
    };
    let events = vec![on(0, 60, 100), on(0, 62, 100), on(12_000, 61, 100)];
    let x = render(sampler(zones()), events, 24_000, 256);
    assert!(common::tone(&x.l, 2_000, 11_000, 500.0) > 0.1);
    assert!(common::tone(&x.l, 13_000, 23_000, 500.0) < 0.001);
    assert!(common::tone(&x.l, 13_000, 23_000, 3_000.0) > 0.1);

    let mut slow = tone(500.0, 60, 0);
    slow.amp = Some(AdsrParams::new(0.5, 0.0, 1.0, 0.1));
    let x = play_zone(slow, 60, 48_000);
    assert!(rms(&x.l[0..2_400]) < rms(&x.l[30_000..32_400]) * 0.15);
}

#[test]
fn shaped_zones_do_not_depend_on_block_size() {
    let mut zone = uneven_loop(2_400);
    zone.filter = Some(ZoneFilter {
        env_octaves: 3.0,
        env: AdsrParams::new(0.01, 0.2, 0.3, 0.1),
        ..low_pass(400.0)
    });
    zone.lfo = Some(ZoneLfo {
        rate_hz: 5.0,
        pitch_cents: 30.0,
        filter_octaves: 1.0,
        tremolo: 0.3,
        fade_in: 0.2,
    });
    let events = vec![on(100, 60, 90), on(7_001, 67, 70), off(20_000, 60)];
    let a = render(sampler(vec![zone.clone()]), events.clone(), 36_000, 1024);
    let b = render(sampler(vec![zone]), events, 36_000, 37);
    assert_eq!(a.l, b.l);
}
