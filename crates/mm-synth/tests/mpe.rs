//! MPE: each note's own bend, pressure and timbre, checked on rendered audio.

use std::sync::Arc;

use mm_core::AudioClip;
use mm_midi::{Instrument, MidiMessage};
use mm_synth::{Sampler, SamplerParams, Synth, SynthParams, Waveform, Zone};

const SR: u32 = 48_000;

fn on(channel: u8, key: u8) -> MidiMessage {
    MidiMessage::NoteOn {
        channel,
        key,
        velocity: 100,
    }
}

fn bend(channel: u8, value: i16) -> MidiMessage {
    MidiMessage::PitchBend { channel, value }
}

fn cc(channel: u8, controller: u8, value: u8) -> MidiMessage {
    MidiMessage::ControlChange {
        channel,
        controller,
        value,
    }
}

fn render(i: &mut impl Instrument, frames: usize) -> Vec<f32> {
    let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
    i.render(&mut l, &mut r);
    l
}

/// The amplitude at `hz`, by correlating with a sine and cosine.
fn level_at(signal: &[f32], hz: f64) -> f64 {
    let (mut s, mut c) = (0.0, 0.0);
    for (i, x) in signal.iter().enumerate() {
        let a = std::f64::consts::TAU * hz * i as f64 / f64::from(SR);
        s += f64::from(*x) * a.sin();
        c += f64::from(*x) * a.cos();
    }
    2.0 * s.hypot(c) / signal.len() as f64
}

fn rms(signal: &[f32]) -> f32 {
    (signal.iter().map(|x| x * x).sum::<f32>() / signal.len() as f32).sqrt()
}

fn key_hz(semitones_from_a: f64) -> f64 {
    440.0 * (semitones_from_a / 12.0).exp2()
}

fn sine(mpe: Option<f32>) -> Synth {
    let p = SynthParams {
        osc1: Waveform::Sine,
        osc2_level: 0.0,
        filter_cutoff: 18_000.0,
        filter_env_octaves: 0.0,
        mpe,
        ..SynthParams::default()
    };
    Synth::new(p, SR)
}

/// A second of a sine at 440 Hz, a sample long.
fn sampler(mpe: Option<f32>) -> Sampler {
    let wave: Vec<f32> = (0..SR)
        .map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / SR as f32).sin())
        .collect();
    let clip = AudioClip {
        sample_rate: SR,
        r: wave.clone(),
        l: wave,
    };
    let mut zone = Zone::new(Arc::new(clip), 69);
    zone.loop_range = Some((0, SR as usize));
    let p = SamplerParams {
        mpe,
        ..SamplerParams::default()
    };
    Sampler::new(vec![zone], p, SR)
}

/// The bends of two notes a fifth apart move them apart, each on its own.
fn each_note_bends_alone(i: &mut impl Instrument) {
    // A member range of 48: a twelfth of it up is 4 semitones.
    i.event(bend(1, 8192 / 12));
    i.event(on(1, 69));
    i.event(on(2, 76));
    render(i, 4096);
    let out = render(i, SR as usize / 2);
    let bent = key_hz(4.0 * f64::from(8192 / 12) / (8192.0 / 12.0));
    let still = key_hz(7.0);
    assert!(level_at(&out, bent) > 20.0 * level_at(&out, key_hz(0.0)));
    assert!(level_at(&out, still) > 20.0 * level_at(&out, key_hz(11.0)));
    // The master channel's bend (2 semitones either way) moves both.
    i.event(bend(0, -8192));
    render(i, 4096);
    let out = render(i, SR as usize / 2);
    assert!(level_at(&out, key_hz(2.0)) > 20.0 * level_at(&out, bent));
    assert!(level_at(&out, key_hz(5.0)) > 20.0 * level_at(&out, still));
}

#[test]
fn synth_notes_bend_on_their_own_channels() {
    each_note_bends_alone(&mut sine(Some(48.0)));
}

#[test]
fn sampler_notes_bend_on_their_own_channels() {
    each_note_bends_alone(&mut sampler(Some(48.0)));
}

#[test]
fn pressure_and_timbre_shape_a_note_only_under_mpe() {
    let play = |mpe: Option<f32>, extra: &[MidiMessage]| {
        let p = SynthParams {
            filter_cutoff: 600.0,
            filter_env_octaves: 0.0,
            mpe,
            ..SynthParams::default()
        };
        let mut s = Synth::new(p, SR);
        for m in extra {
            s.event(*m);
        }
        s.event(on(1, 57));
        render(&mut s, 4096);
        let out = render(&mut s, 9600);
        // Loudness, and the sixth harmonic: what an open filter lets through.
        (rms(&out), level_at(&out, 1320.0))
    };
    let pressed = [MidiMessage::ChannelPressure {
        channel: 1,
        value: 127,
    }];
    let bright = [cc(1, 74, 127)];
    let dark = [cc(1, 74, 0)];
    let plain = play(Some(48.0), &[]);
    let hard = play(Some(48.0), &pressed);
    assert!(hard.0 > plain.0 * 1.3 && hard.1 > plain.1 * 2.0);
    assert!(play(Some(48.0), &bright).1 > plain.1 * 4.0);
    assert!(play(Some(48.0), &dark).1 < plain.1 * 0.2);
    let ordinary = play(None, &[]);
    assert_eq!(play(None, &pressed), ordinary);
    assert_eq!(play(None, &bright), ordinary);
}

#[test]
fn a_released_note_keeps_its_bend_and_the_master_pedal_holds_members() {
    let mut s = sine(Some(48.0));
    s.event(bend(1, 8192 / 4));
    s.event(on(1, 69));
    render(&mut s, 4096);
    s.event(MidiMessage::NoteOff {
        channel: 1,
        key: 69,
        velocity: 0,
    });
    // The channel is taken up again by a controller's next note.
    s.event(bend(1, 0));
    let tail = render(&mut s, 4096);
    assert!(level_at(&tail, key_hz(12.0)) > 5.0 * level_at(&tail, key_hz(0.0)));

    s.event(cc(0, 123, 0));
    render(&mut s, SR as usize);
    s.event(cc(0, 64, 127));
    s.event(on(2, 69));
    s.event(MidiMessage::NoteOff {
        channel: 2,
        key: 69,
        velocity: 0,
    });
    render(&mut s, SR as usize / 2);
    assert!(rms(&render(&mut s, 4096)) > 0.01, "the pedal holds it");
    s.event(cc(0, 64, 0));
    render(&mut s, SR as usize);
    assert!(rms(&render(&mut s, 4096)) < 1e-4);
}
