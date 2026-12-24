//! An electric piano: each note is a tine (a slowly dying fundamental, with a
//! bar partial that pings and fades) moving past a magnetic pickup, whose
//! uneven field gives the tone and makes hard notes bark.

use std::f32::consts::TAU;

use mm_midi::{Instrument, MidiMessage};

use super::keys::{drive, hz, Change, Keys};
use super::{NativeInstrument, ParamSpec, Patch};

const VOICES: usize = 32;
/// The first bar mode of a struck tine against its fundamental.
const BELL_RATIO: f32 = 6.27;

const TIMBRE: usize = 0;
const BARK: usize = 1;
const BELL: usize = 2;
const HAMMER: usize = 3;
const DECAY: usize = 4;
const RELEASE: usize = 5;
const TREMOLO: usize = 6;
const TREMOLO_RATE: usize = 7;
const TREMOLO_SHAPE: usize = 8;
const DRIVE: usize = 9;
const VELOCITY: usize = 10;
const GAIN: usize = 11;

const fn knob(
    id: &'static str,
    label: &'static str,
    group: &'static str,
    default: f32,
) -> ParamSpec {
    ParamSpec::new(id, label, group, 0.0, 1.0, default)
}

pub(super) static PARAMS: [ParamSpec; 12] = [
    knob("timbre", "Timbre", "Pickup", 0.45),
    knob("bark", "Bark", "Pickup", 0.5),
    knob("bell", "Bell", "Tine", 0.4),
    knob("hammer", "Hammer", "Tine", 0.5),
    ParamSpec::new("decay", "Decay", "Tine", 0.2, 12.0, 5.0)
        .log()
        .unit("s"),
    ParamSpec::new("release", "Release", "Tine", 0.02, 2.0, 0.18)
        .log()
        .unit("s"),
    knob("tremolo", "Depth", "Tremolo", 0.0),
    ParamSpec::new("tremolo_rate", "Rate", "Tremolo", 0.5, 12.0, 4.5)
        .log()
        .unit("Hz"),
    ParamSpec::choice("tremolo_shape", "Shape", "Tremolo", &["Pan", "Volume"], 0),
    knob("drive", "Drive", "Output", 0.0),
    knob("velocity", "Velocity", "Output", 0.7),
    knob("gain", "Volume", "Output", 0.3),
];

#[derive(Clone, Copy, Default)]
struct Voice {
    phase: f32,
    bell_phase: f32,
    level: f32,
    bell_level: f32,
    /// Gain of the release, falling once the key is up.
    damper: f32,
    releasing: bool,
    /// The flux at the last sample, whose change is the pickup's signal.
    flux: f32,
    velocity: f32,
    dt: f32,
    /// Rises over the hammer's contact time.
    strike: f32,
    strike_step: f32,
}

pub(crate) struct TinePiano {
    patch: Patch,
    keys: Keys,
    voices: Vec<Voice>,
    sample_rate: f32,
    pos: u64,
}

/// The pickup's field at `x`, a bell curve read off its centre.
#[inline]
fn flux(x: f32) -> f32 {
    (-x * x).exp()
}

/// How far the tine sits from the pickup's centre.
fn offset(timbre: f32) -> f32 {
    0.08 + timbre * 0.9
}

impl TinePiano {
    pub(crate) fn new(patch: &Patch, sample_rate: u32) -> Self {
        Self {
            patch: *patch,
            keys: Keys::new(VOICES),
            voices: vec![Voice::default(); VOICES],
            sample_rate: sample_rate as f32,
            pos: 0,
        }
    }

    fn apply(voices: &mut [Voice], patch: &Patch, sr: f32, i: usize, change: Change) {
        let v = &mut voices[i];
        match change {
            Change::Start {
                key,
                velocity,
                fresh,
            } => {
                if fresh {
                    *v = Voice {
                        flux: flux(offset(patch[TIMBRE])),
                        ..Voice::default()
                    };
                }
                v.velocity = velocity;
                v.level = 1.0;
                v.bell_level = patch[BELL] * velocity;
                v.damper = 1.0;
                v.releasing = false;
                v.strike = if fresh { 0.0 } else { v.strike };
                // A harder hammer and a harder hit make a shorter contact.
                let contact = 0.004 - 0.0035 * (patch[HAMMER] * 0.5 + velocity * 0.5);
                v.strike_step = 1.0 / (contact * sr);
                v.dt = hz(key, 0.0) / sr;
            }
            Change::Release => v.releasing = true,
            Change::Kill => *v = Voice::default(),
        }
    }
}

impl Instrument for TinePiano {
    fn event(&mut self, msg: MidiMessage) {
        let (voices, patch, sr) = (&mut self.voices, &self.patch, self.sample_rate);
        self.keys
            .event(msg, |i, c| Self::apply(voices, patch, sr, i, c));
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let sr = self.sample_rate;
        let p = self.patch;
        let decay = (-6.9 / (p[DECAY] * sr)).exp();
        let release = (-6.9 / (p[RELEASE] * sr)).exp();
        let off = offset(p[TIMBRE]);
        for i in 0..l.len().min(r.len()) {
            let (mut left, mut right) = (0.0, 0.0);
            for (n, v) in self.voices.iter_mut().enumerate() {
                let m = self.keys.metas[n];
                if !m.active {
                    continue;
                }
                let bend = self.keys.channels.bend[m.channel as usize];
                let dt = if bend == 0.0 {
                    v.dt
                } else {
                    v.dt * (bend / 12.0).exp2()
                };
                v.strike = (v.strike + v.strike_step).min(1.0);
                // The tine's swing: how hard it was struck sets how far it
                // reaches into the uneven part of the field.
                let swing = v.level * v.strike * (0.12 + v.velocity * (0.25 + p[BARK] * 0.9));
                let x = off + swing * (TAU * v.phase).sin();
                let now = flux(x);
                // The pickup hears the change of the field. Dividing by the
                // frequency keeps high and low notes equally loud.
                let mut s = (now - v.flux) / (TAU * dt);
                v.flux = now;
                if v.bell_level > 1e-4 && v.dt * BELL_RATIO < 0.45 {
                    s += v.bell_level * v.strike * 0.12 * (TAU * v.bell_phase).sin();
                    v.bell_phase = (v.bell_phase + dt * BELL_RATIO).fract();
                    // The bell dies in a fraction of a second.
                    v.bell_level *= (-6.9 / (0.35 * sr)).exp();
                }
                v.phase = (v.phase + dt).fract();
                // High tines die sooner than low ones.
                v.level *= decay.powf((f32::from(m.key) / 60.0).max(0.4));
                if v.releasing {
                    v.damper *= release;
                }
                let loud = 1.0 - p[VELOCITY] + p[VELOCITY] * v.velocity;
                let out = s * v.damper * loud * self.keys.channels.volume[m.channel as usize];
                let (pl, pr) = crate::voices::pan_gains(self.keys.channels.pan[m.channel as usize]);
                left += out * pl * std::f32::consts::SQRT_2;
                right += out * pr * std::f32::consts::SQRT_2;
                if v.damper * v.level < 1e-4 {
                    self.keys.metas[n].active = false;
                } else {
                    self.keys.metas[n].level = v.damper * v.level;
                }
            }
            let gain = p[GAIN];
            left = drive(left * gain * 1.5, p[DRIVE]);
            right = drive(right * gain * 1.5, p[DRIVE]);
            if p[TREMOLO] > 0.0 {
                let t = (self.pos + i as u64) as f64 / f64::from(sr);
                let s = ((t * f64::from(p[TREMOLO_RATE])).fract() as f32 * TAU).sin();
                let down = p[TREMOLO] * 0.5;
                if p[TREMOLO_SHAPE] < 0.5 {
                    left *= 1.0 - down + down * s;
                    right *= 1.0 - down - down * s;
                } else {
                    let g = 1.0 - down + down * s;
                    left *= g;
                    right *= g;
                }
            }
            l[i] += left;
            r[i] += right;
        }
        self.pos += l.len() as u64;
    }

    fn all_notes_off(&mut self) {
        let (voices, patch, sr) = (&mut self.voices, &self.patch, self.sample_rate);
        self.keys
            .release_all(|i, c| Self::apply(voices, patch, sr, i, c));
    }

    fn set_frame(&mut self, frame: u64) {
        self.pos = frame;
    }
}

impl NativeInstrument for TinePiano {
    fn set_patch(&mut self, patch: &Patch) {
        self.patch = *patch;
    }

    fn active_voices(&self) -> usize {
        self.keys.active()
    }
}
