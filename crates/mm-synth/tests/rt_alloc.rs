//! The instruments must not allocate or free while playing.

mod common;
use std::sync::Arc;

use common::*;
use mm_core::{AudioClip, VoiceFeed};
use mm_midi::{Instrument, MidiMessage};
use mm_synth::{
    AdsrParams, DrumMachine, Pad, Sampler, SamplerParams, SoundFont, SoundFontParams,
    SoundFontSynth, Synth, SynthParams, Waveform, Zone, ZoneFilter, ZoneFilterKind, ZoneLfo,
};

#[global_allocator]
static A: mm_testing::CountingAllocator = mm_testing::CountingAllocator;

#[test]
fn counter_detects_allocation() {
    assert!(mm_testing::count_allocations(|| drop(std::hint::black_box(vec![1u8; 64]))) > 0);
}

/// A busy mix of notes, steals, controllers and pedal, in small and odd blocks.
fn drive(inst: &mut dyn Instrument) {
    // Stack buffers: the harness itself must not allocate.
    let (mut l, mut r) = ([0.0f32; 300], [0.0f32; 300]);
    for round in 0..400u32 {
        let key = 36 + (round * 7 % 60) as u8;
        inst.event(MidiMessage::NoteOn {
            channel: (round % 3) as u8,
            key,
            velocity: 20 + (round % 100) as u8,
        });
        if round % 3 == 0 {
            inst.event(MidiMessage::NoteOff {
                channel: (round % 3) as u8,
                key: key.wrapping_sub(7),
                velocity: 0,
            });
        }
        match round % 17 {
            0 => inst.event(MidiMessage::ControlChange {
                channel: 0,
                controller: 64,
                value: 127,
            }),
            5 => inst.event(MidiMessage::ControlChange {
                channel: 0,
                controller: 64,
                value: 0,
            }),
            8 => inst.event(MidiMessage::PitchBend {
                channel: 1,
                value: (round as i16 * 37) % 8000,
            }),
            11 => inst.event(MidiMessage::ControlChange {
                channel: 2,
                controller: 10,
                value: (round % 128) as u8,
            }),
            13 => inst.all_notes_off(),
            15 => {
                inst.event(MidiMessage::ChannelPressure {
                    channel: 1,
                    value: (round % 128) as u8,
                });
                inst.event(MidiMessage::ControlChange {
                    channel: 2,
                    controller: 74,
                    value: (round % 128) as u8,
                });
            }
            _ => {}
        }
        for chunk in [1usize, 7, 64, 228] {
            l.fill(0.0);
            r.fill(0.0);
            inst.render(&mut l[..chunk], &mut r[..chunk]);
        }
    }
}

#[test]
fn synth_never_allocates() {
    for params in [
        SynthParams::default(),
        SynthParams {
            voices: 3,
            osc1: Waveform::Square,
            osc2: Waveform::Triangle,
            mpe: Some(48.0),
            ..SynthParams::default()
        },
    ] {
        let mut s = Synth::new(params, SR);
        drive(&mut s); // warm up
        assert_eq!(mm_testing::count_allocations(|| drive(&mut s)), 0);
        let changed = SynthParams {
            filter_cutoff: 500.0,
            ..s.params().clone()
        };
        assert_eq!(
            mm_testing::count_allocations(|| s.set_params(changed.clone())),
            0
        );
    }
}

#[test]
fn prism_never_allocates() {
    use mm_synth::{factory_presets, NativeInstrument, NativeKind, Prism};
    let kind = NativeKind::Prism;
    // Every preset, so every oscillator type, table, filter and mode runs.
    for preset in factory_presets(kind) {
        let patch = kind.patch(preset.values.iter().copied());
        let mut s = Prism::new(&patch, SR);
        drive(&mut s);
        assert_eq!(
            mm_testing::count_allocations(|| {
                drive(&mut s);
                s.set_tempo(93.0);
                s.set_frame(12_345);
                s.set_patch(&kind.defaults());
                drive(&mut s);
                s.set_patch(&patch);
            }),
            0,
            "{}",
            preset.name
        );
    }
}

#[test]
fn the_keyboards_never_allocate() {
    use mm_synth::{factory_presets, NativeKind};
    for kind in [NativeKind::TinePiano, NativeKind::Clav, NativeKind::Organ] {
        for preset in factory_presets(kind) {
            let patch = kind.patch(preset.values.iter().copied());
            let mut s = kind.build(&patch, SR);
            drive(s.as_mut());
            assert_eq!(
                mm_testing::count_allocations(|| {
                    drive(s.as_mut());
                    s.set_patch(&kind.defaults());
                    s.set_frame(999);
                    drive(s.as_mut());
                }),
                0,
                "{}",
                preset.name
            );
        }
    }
}

#[test]
fn sampler_never_allocates() {
    let l: Vec<f32> = (0..20_000).map(|i| (i as f32 * 0.05).sin()).collect();
    let clip = Arc::new(AudioClip {
        sample_rate: 44_100,
        r: l.clone(),
        l,
    });
    let mut looped = Zone::new(clip.clone(), 60);
    looped.loop_range = Some((1_000, 15_000));
    looped.round_robin = 1;
    looped.crossfade = 500;
    looped.exclusive = 1;
    looped.lfo = Some(ZoneLfo {
        rate_hz: 5.0,
        pitch_cents: 20.0,
        filter_octaves: 1.0,
        tremolo: 0.5,
        fade_in: 0.1,
    });
    looped.filter = Some(ZoneFilter {
        kind: ZoneFilterKind::LowPass,
        cutoff_hz: 800.0,
        resonance: 0.5,
        key_track: 1.0,
        velocity_octaves: 1.0,
        env_octaves: 2.0,
        env: AdsrParams::new(0.01, 0.1, 0.5, 0.1),
    });
    looped.amp = Some(AdsrParams::new(0.01, 0.1, 0.5, 0.2));
    let head = Arc::new(AudioClip {
        sample_rate: 44_100,
        l: clip.l[..500].to_vec(),
        r: clip.r[..500].to_vec(),
    });
    let mut streamed = Zone::new(head, 60).streamed(clip.clone(), 0).keys(0, 70);
    streamed.round_robin = 2;
    let mut s = Sampler::new(
        vec![
            looped.keys(0, 70),
            streamed,
            Zone::new(clip, 72).keys(71, 127),
        ],
        SamplerParams {
            voices: 4,
            ..SamplerParams::default()
        },
        SR,
    )
    .with_feed(Arc::new(VoiceFeed::new(4)));
    drive(&mut s);
    assert_eq!(mm_testing::count_allocations(|| drive(&mut s)), 0);
}

#[test]
fn soundfont_does_not_allocate() {
    let font = SoundFont::read(&mut mm_testing::sf2::tiny().as_slice()).unwrap();
    let params = SoundFontParams {
        polyphony: 16, // small enough that voices are stolen
        ..SoundFontParams::default()
    };
    let mut synth = SoundFontSynth::new(&font, 48_000, &params).unwrap();
    // Drums and both pitched presets, so every path runs.
    let drive_all = |s: &mut SoundFontSynth| {
        s.event(MidiMessage::ProgramChange {
            channel: 1,
            program: 1,
        });
        s.event(MidiMessage::NoteOn {
            channel: 9,
            key: 38,
            velocity: 100,
        });
        drive(s);
    };
    assert_eq!(mm_testing::count_allocations(|| drive_all(&mut synth)), 0);
}

#[test]
fn the_drum_machine_does_not_allocate_while_playing() {
    let sample = Arc::new(AudioClip {
        sample_rate: 44_100,
        l: vec![0.1; 20_000],
        r: vec![0.1; 20_000],
    });
    let pads = (36..96)
        .map(|key| {
            let mut pad = Pad::new(key, sample.clone());
            pad.choke = key % 3;
            pad.tune = f32::from(key % 5) - 2.0;
            pad
        })
        .collect();
    let mut drums = DrumMachine::new(pads, 0.5, 48_000);
    assert_eq!(mm_testing::count_allocations(|| drive(&mut drums)), 0);
}
