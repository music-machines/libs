//! A tonewheel organ: nine drawbars of sine waves per key, percussion, key
//! click, a scanner vibrato and chorus, and a rotary speaker whose horn and
//! drum take time to change speed.

use std::f32::consts::TAU;

use mm_midi::{Instrument, MidiMessage};

use super::keys::{drive, hz, Change, Keys};
use super::{NativeInstrument, ParamSpec, Patch};

/// Every key of a five-octave manual at once.
const VOICES: usize = 61;
/// The pitch of each drawbar against the key: 16', 5⅓', 8', 4', 2⅔', 2', 1⅗',
/// 1⅓' and 1'.
const RATIOS: [f32; 9] = [0.5, 1.5, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0];
/// Above this the wheels repeat an octave down.
const FOLD_HZ: f32 = 6_000.0;
const SINES: usize = 4096;

const BARS: usize = 0;
const PERC: usize = 9;
const PERC_DECAY: usize = 10;
const PERC_LEVEL: usize = 11;
const CLICK: usize = 12;
const LEAKAGE: usize = 13;
const VIBRATO: usize = 14;
const DRIVE: usize = 15;
const ROTARY: usize = 16;
const ROTARY_WIDTH: usize = 17;
const GAIN: usize = 18;

const fn bar(id: &'static str, label: &'static str, default: f32) -> ParamSpec {
    ParamSpec::new(id, label, "Drawbars", 0.0, 8.0, default).whole()
}

const fn knob(
    id: &'static str,
    label: &'static str,
    group: &'static str,
    default: f32,
) -> ParamSpec {
    ParamSpec::new(id, label, group, 0.0, 1.0, default)
}

pub(super) static PARAMS: [ParamSpec; 19] = [
    bar("bar16", "16'", 8.0),
    bar("bar5", "5⅓'", 8.0),
    bar("bar8", "8'", 8.0),
    bar("bar4", "4'", 0.0),
    bar("bar2_2", "2⅔'", 0.0),
    bar("bar2", "2'", 0.0),
    bar("bar1_3", "1⅗'", 0.0),
    bar("bar1_1", "1⅓'", 0.0),
    bar("bar1", "1'", 0.0),
    ParamSpec::choice(
        "percussion",
        "Harmonic",
        "Percussion",
        &["Off", "2nd", "3rd"],
        0,
    ),
    ParamSpec::choice(
        "percussion_decay",
        "Decay",
        "Percussion",
        &["Fast", "Slow"],
        0,
    ),
    ParamSpec::choice(
        "percussion_level",
        "Level",
        "Percussion",
        &["Soft", "Loud"],
        1,
    ),
    knob("click", "Key click", "Tone", 0.3),
    knob("leakage", "Leakage", "Tone", 0.1),
    ParamSpec::choice(
        "vibrato",
        "Vibrato",
        "Tone",
        &["Off", "V1", "V2", "V3", "C1", "C2", "C3"],
        0,
    ),
    knob("drive", "Drive", "Tone", 0.0),
    ParamSpec::choice(
        "rotary",
        "Speed",
        "Rotary",
        &["Off", "Slow", "Fast", "Brake"],
        1,
    ),
    knob("rotary_width", "Width", "Rotary", 0.8),
    knob("gain", "Volume", "Rotary", 0.35),
];

#[derive(Clone, Copy, Default)]
struct Voice {
    phase: [f32; 9],
    dt: [f32; 9],
    /// Rises on the key, falls after it.
    gate: f32,
    releasing: bool,
    perc_phase: f32,
    perc_dt: f32,
    perc: f32,
    click: f32,
    noise: u32,
}

/// A delay line read at a moving point, for the scanner and the horn.
struct Delay {
    line: Vec<f32>,
    write: usize,
}

impl Delay {
    fn new(length: usize) -> Self {
        Self {
            line: vec![0.0; length.max(4)],
            write: 0,
        }
    }

    #[inline]
    fn push(&mut self, x: f32) {
        self.write = (self.write + 1) % self.line.len();
        self.line[self.write] = x;
    }

    #[inline]
    fn read(&self, back: f32) -> f32 {
        let n = self.line.len();
        let back = back.clamp(0.0, (n - 2) as f32);
        let i = back as usize;
        let t = back - i as f32;
        let a = self.line[(self.write + n - i) % n];
        let b = self.line[(self.write + n - i - 1) % n];
        a + (b - a) * t
    }
}

/// One spinning part of the speaker.
#[derive(Clone, Copy, Default)]
struct Rotor {
    angle: f32,
    hz: f32,
}

impl Rotor {
    #[inline]
    fn turn(&mut self, target: f32, seconds: f32, sr: f32) {
        self.hz += (target - self.hz) / (seconds * sr);
        self.angle = (self.angle + self.hz / sr).fract();
    }
}

pub(crate) struct Organ {
    patch: Patch,
    keys: Keys,
    voices: Vec<Voice>,
    sine: Vec<f32>,
    sample_rate: f32,
    pos: u64,
    scanner: Delay,
    horn_line: Delay,
    drum_line: Delay,
    horn: Rotor,
    drum: Rotor,
    crossover: f32,
    /// Keys down, to know when percussion may sound again.
    down: usize,
}

impl Organ {
    pub(crate) fn new(patch: &Patch, sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        let ms = |t: f32| (sr * t / 1000.0) as usize + 4;
        let mut organ = Self {
            patch: *patch,
            keys: Keys::new(VOICES),
            voices: vec![Voice::default(); VOICES],
            sine: (0..SINES)
                .map(|i| (TAU * i as f32 / SINES as f32).sin())
                .collect(),
            sample_rate: sr,
            pos: 0,
            scanner: Delay::new(ms(6.0)),
            horn_line: Delay::new(ms(4.0)),
            drum_line: Delay::new(ms(4.0)),
            horn: Rotor::default(),
            drum: Rotor::default(),
            crossover: 0.0,
            down: 0,
        };
        // The speaker starts already at its speed.
        let (horn, drum) = organ.speeds();
        organ.horn.hz = horn;
        organ.drum.hz = drum;
        organ
    }

    /// Where the horn and drum are heading, in turns a second.
    fn speeds(&self) -> (f32, f32) {
        let wheel = self.keys.channels.modulation.iter().any(|&m| m >= 0.5);
        match self.patch[ROTARY] as u8 {
            0 | 3 => (0.0, 0.0),
            1 if !wheel => (0.8, 0.7),
            _ => (6.7, 5.7),
        }
    }

    fn event_on(&mut self, msg: MidiMessage) {
        let Self {
            keys,
            voices,
            patch,
            sample_rate,
            pos,
            down,
            ..
        } = self;
        let (sr, pos) = (*sample_rate, *pos);
        keys.event(msg, |i, change| {
            let v = &mut voices[i];
            match change {
                Change::Start {
                    key,
                    velocity: _,
                    fresh,
                } => {
                    let f = hz(key, 0.0);
                    for (n, ratio) in RATIOS.iter().enumerate() {
                        let mut wheel = f * ratio;
                        while wheel > FOLD_HZ {
                            wheel *= 0.5;
                        }
                        v.dt[n] = wheel / sr;
                        if fresh {
                            // The wheels never stop: the key finds them where
                            // they are by now.
                            v.phase[n] =
                                (f64::from(wheel) * pos as f64 / f64::from(sr)).fract() as f32;
                        }
                    }
                    if fresh {
                        v.gate = 0.0;
                    }
                    v.releasing = false;
                    // Percussion sounds only on a key struck from silence.
                    let harmonic = match patch[PERC] as u8 {
                        1 => 2.0,
                        2 => 3.0,
                        _ => 0.0,
                    };
                    v.perc = if harmonic > 0.0 && *down == 0 {
                        1.0
                    } else {
                        0.0
                    };
                    v.perc_dt = (f * harmonic / sr).min(0.45);
                    v.perc_phase = 0.0;
                    v.click = 1.0;
                    v.noise = u32::from(key).wrapping_mul(2_654_435_761) ^ pos as u32 | 1;
                    *down += 1;
                }
                Change::Release => {
                    v.releasing = true;
                    v.click = v.click.max(0.5);
                    *down = down.saturating_sub(1);
                }
                Change::Kill => {
                    *v = Voice::default();
                    *down = 0;
                }
            }
        });
    }
}

impl Instrument for Organ {
    fn event(&mut self, msg: MidiMessage) {
        self.event_on(msg);
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let sr = self.sample_rate;
        let p = self.patch;
        // Each step of a drawbar is 3 dB.
        let levels: [f32; 9] = std::array::from_fn(|n| {
            let steps = p[BARS + n];
            if steps < 0.5 {
                // A wheel leaks a little even with its bar in.
                p[LEAKAGE] * 0.004
            } else {
                10f32.powf(-3.0 * (8.0 - steps) / 20.0)
            }
        });
        let perc_fall = (-6.9 / (if p[PERC_DECAY] > 0.5 { 1.2 } else { 0.35 } * sr)).exp();
        let perc_level = if p[PERC_LEVEL] > 0.5 { 1.4 } else { 0.7 };
        let click_fall = (-1.0 / (0.0015 * sr)).exp();
        let edge = 1.0 / (0.002 * sr);
        let vibrato = p[VIBRATO] as u8;
        let depth_ms = match vibrato {
            1 | 4 => 0.25,
            2 | 5 => 0.5,
            _ => 1.0,
        };
        let (horn_to, drum_to) = self.speeds();
        let rotary = p[ROTARY] as u8 != 0;
        let low_pass = 1.0 - (-TAU * 800.0 / sr).exp();
        for i in 0..l.len().min(r.len()) {
            let mut sum = 0.0;
            for (n, v) in self.voices.iter_mut().enumerate() {
                let m = self.keys.metas[n];
                if !m.active {
                    continue;
                }
                let c = m.channel as usize;
                let bend = self.keys.channels.bend[c];
                let ratio = if bend == 0.0 {
                    1.0
                } else {
                    (bend / 12.0).exp2()
                };
                if v.releasing {
                    v.gate -= edge;
                } else {
                    v.gate = (v.gate + edge).min(1.0);
                }
                let mut s = 0.0;
                for k in 0..9 {
                    s += self.sine[(v.phase[k] * SINES as f32) as usize % SINES] * levels[k];
                    v.phase[k] = (v.phase[k] + v.dt[k] * ratio).fract();
                }
                s *= v.gate.max(0.0);
                if v.perc > 1e-3 {
                    s += self.sine[(v.perc_phase * SINES as f32) as usize % SINES]
                        * v.perc
                        * perc_level;
                    v.perc_phase = (v.perc_phase + v.perc_dt * ratio).fract();
                    v.perc *= perc_fall;
                }
                if v.click > 1e-3 {
                    v.noise ^= v.noise << 13;
                    v.noise ^= v.noise >> 17;
                    v.noise ^= v.noise << 5;
                    let noise = v.noise as f32 / u32::MAX as f32 * 2.0 - 1.0;
                    s += noise * v.click * p[CLICK] * 5.0;
                    v.click *= click_fall;
                }
                sum += s * self.keys.channels.volume[c];
                if v.releasing && v.gate <= 0.0 && v.click <= 1e-3 {
                    self.keys.metas[n].active = false;
                }
                self.keys.metas[n].level = v.gate.max(0.0);
            }
            let mut x = drive(sum * 0.14, p[DRIVE]);
            // The scanner sweeps along a delay line, about seven times a second.
            self.scanner.push(x);
            if vibrato > 0 {
                let t = (self.pos + i as u64) as f64 / f64::from(sr);
                let phase = (t * 6.9).fract() as f32;
                let tri = 1.0 - (2.0 * phase - 1.0).abs();
                let moved = self.scanner.read(tri * depth_ms * sr / 1000.0);
                // The chorus settings keep the dry signal beside the moved one.
                x = if vibrato >= 4 {
                    (x + moved) * 0.6
                } else {
                    moved
                };
            }
            let (mut left, mut right) = (x, x);
            self.horn.turn(horn_to, 0.9, sr);
            self.drum.turn(drum_to, 4.0, sr);
            if rotary {
                self.crossover += (x - self.crossover) * low_pass;
                let (low, high) = (self.crossover, x - self.crossover);
                self.horn_line.push(high);
                self.drum_line.push(low);
                let width = p[ROTARY_WIDTH];
                // Two microphones a quarter turn apart, hearing the mouth
                // come and go: louder and sooner as it faces them.
                let mics = [0.0, 0.25];
                let mut out = [0.0; 2];
                for (side, mic) in mics.into_iter().enumerate() {
                    let h = (TAU * (self.horn.angle + mic * width * 2.0)).cos();
                    let d = (TAU * (self.drum.angle + mic * width * 2.0)).cos();
                    let horn = self.horn_line.read((1.0 - h) * 0.00035 * sr);
                    let drum = self.drum_line.read((1.0 - d) * 0.00012 * sr);
                    out[side] = horn * (0.7 + 0.3 * h) + drum * (0.85 + 0.15 * d);
                }
                [left, right] = out;
            }
            l[i] += left * p[GAIN] * 2.0;
            r[i] += right * p[GAIN] * 2.0;
        }
        self.pos += l.len() as u64;
    }

    fn all_notes_off(&mut self) {
        let Self {
            keys, voices, down, ..
        } = self;
        keys.release_all(|i, _| {
            voices[i].releasing = true;
        });
        *down = 0;
    }

    fn set_frame(&mut self, frame: u64) {
        self.pos = frame;
    }
}

impl NativeInstrument for Organ {
    fn set_patch(&mut self, patch: &Patch) {
        self.patch = *patch;
    }

    fn active_voices(&self) -> usize {
        self.keys.active()
    }
}
