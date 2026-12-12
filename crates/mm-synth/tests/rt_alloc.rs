//! The instruments must not allocate or free while playing.

mod common;
use std::sync::Arc;

use common::*;
use mm_core::AudioClip;
use mm_midi::{Instrument, MidiMessage};
use mm_synth::{Sampler, SamplerParams, Synth, SynthParams, Waveform, Zone};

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
fn sampler_never_allocates() {
    let l: Vec<f32> = (0..20_000).map(|i| (i as f32 * 0.05).sin()).collect();
    let clip = Arc::new(AudioClip {
        sample_rate: 44_100,
        r: l.clone(),
        l,
    });
    let mut looped = Zone::new(clip.clone(), 60);
    looped.loop_range = Some((1_000, 15_000));
    let mut s = Sampler::new(
        vec![looped.keys(0, 70), Zone::new(clip, 72).keys(71, 127)],
        SamplerParams {
            voices: 4,
            ..SamplerParams::default()
        },
        SR,
    );
    drive(&mut s);
    assert_eq!(mm_testing::count_allocations(|| drive(&mut s)), 0);
}
