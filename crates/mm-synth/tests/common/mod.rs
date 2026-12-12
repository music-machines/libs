#![allow(dead_code)]

use mm_core::AudioClip;
use mm_graph::GraphBuilder;
use mm_midi::{offline, FrameEvent, Instrument, MidiMessage, MidiNode};

pub const SR: u32 = 48_000;

pub fn on(frame: u64, key: u8, velocity: u8) -> FrameEvent {
    FrameEvent {
        frame,
        msg: MidiMessage::NoteOn {
            channel: 0,
            key,
            velocity,
        },
    }
}

pub fn off(frame: u64, key: u8) -> FrameEvent {
    FrameEvent {
        frame,
        msg: MidiMessage::NoteOff {
            channel: 0,
            key,
            velocity: 0,
        },
    }
}

pub fn cc(frame: u64, controller: u8, value: u8) -> FrameEvent {
    FrameEvent {
        frame,
        msg: MidiMessage::ControlChange {
            channel: 0,
            controller,
            value,
        },
    }
}

pub fn bend(frame: u64, value: i16) -> FrameEvent {
    FrameEvent {
        frame,
        msg: MidiMessage::PitchBend { channel: 0, value },
    }
}

pub fn render(
    instrument: impl Instrument + 'static,
    events: Vec<FrameEvent>,
    frames: usize,
    block: usize,
) -> AudioClip {
    let mut g = GraphBuilder::new();
    let n = g.add(MidiNode::new(instrument, events));
    let mut g = g.compile(n, 1024).unwrap();
    offline::render(&mut g, SR, 0, frames, block).unwrap()
}

/// Amplitude of the component at `freq` Hz in `x[from..to]` (Goertzel).
pub fn tone(x: &[f32], from: usize, to: usize, freq: f32) -> f32 {
    let w = std::f64::consts::TAU * freq as f64 / SR as f64;
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (n, &s) in x[from..to].iter().enumerate() {
        re += s as f64 * (w * n as f64).cos();
        im -= s as f64 * (w * n as f64).sin();
    }
    ((re * re + im * im).sqrt() * 2.0 / (to - from) as f64) as f32
}

pub fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

pub fn hz(key: u8) -> f32 {
    440.0 * 2f32.powf((key as f32 - 69.0) / 12.0)
}

/// Frequency from positive-going zero crossings in `x[from..to]`.
pub fn zero_cross_hz(x: &[f32], from: usize, to: usize) -> f32 {
    let (mut first, mut last, mut count) = (None, 0.0f64, 0u32);
    for i in from + 1..to {
        if x[i - 1] < 0.0 && x[i] >= 0.0 {
            let t = i as f64 - 1.0 + (-x[i - 1] / (x[i] - x[i - 1])) as f64;
            first.get_or_insert(t);
            last = t;
            count += 1;
        }
    }
    ((count - 1) as f64 * SR as f64 / (last - first.unwrap())) as f32
}
