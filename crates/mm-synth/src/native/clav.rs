//! A struck-string keyboard: under each key a short string, hit by a tangent,
//! heard by two pickups along it and stopped by a damper on release. The string
//! is a delay line that loses a little, and more of the highs, each time round.

use std::f32::consts::TAU;

use mm_midi::{Instrument, MidiMessage};

use super::keys::{drive, hz, Change, Keys};
use super::svf::{Mode, Svf, SvfCoefs};
use super::{NativeInstrument, ParamSpec, Patch};

const VOICES: usize = 24;
/// The lowest pitch a string is long enough for.
const LOWEST_HZ: f32 = 24.0;

const PICKUPS: usize = 0;
const BRILLIANCE: usize = 1;
const HARDNESS: usize = 2;
const DECAY: usize = 3;
const MUTE: usize = 4;
const RELEASE: usize = 5;
const CLICK: usize = 6;
const WAH: usize = 7;
const DRIVE: usize = 8;
const VELOCITY: usize = 9;
const GAIN: usize = 10;

const fn knob(
    id: &'static str,
    label: &'static str,
    group: &'static str,
    default: f32,
) -> ParamSpec {
    ParamSpec::new(id, label, group, 0.0, 1.0, default)
}

pub(super) static PARAMS: [ParamSpec; 11] = [
    ParamSpec::choice(
        "pickups",
        "Pickups",
        "Pickups",
        &["Neck", "Bridge", "Both", "Out of phase"],
        2,
    ),
    knob("brilliance", "Brilliance", "Pickups", 0.6),
    knob("hardness", "Tangent", "String", 0.6),
    ParamSpec::new("decay", "Decay", "String", 0.1, 8.0, 2.0)
        .log()
        .unit("s"),
    knob("mute", "Mute", "String", 0.0),
    ParamSpec::new("release", "Release", "String", 0.01, 0.5, 0.05)
        .log()
        .unit("s"),
    knob("click", "Key click", "String", 0.3),
    knob("wah", "Auto wah", "Output", 0.0),
    knob("drive", "Drive", "Output", 0.15),
    knob("velocity", "Velocity", "Output", 0.7),
    knob("gain", "Volume", "Output", 0.4),
];

struct Voice {
    line: Vec<f32>,
    write: usize,
    /// Samples round the string.
    length: f32,
    low: f32,
    /// What the string keeps each time round, held and damped.
    keep: f32,
    velocity: f32,
    releasing: bool,
    /// Loudness follower, for freeing the voice and for the wah.
    follow: f32,
    click: f32,
    noise: u32,
    dc_in: f32,
    dc_out: f32,
    wah: Svf,
}

impl Voice {
    fn at(&self, back: f32) -> f32 {
        let n = self.line.len();
        let i = back as usize;
        let t = back - i as f32;
        let a = self.line[(self.write + n - i) % n];
        let b = self.line[(self.write + n - i - 1) % n];
        a + (b - a) * t
    }

    fn noise(&mut self) -> f32 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 17;
        self.noise ^= self.noise << 5;
        self.noise as f32 / u32::MAX as f32 * 2.0 - 1.0
    }
}

pub(crate) struct Clav {
    patch: Patch,
    keys: Keys,
    voices: Vec<Voice>,
    sample_rate: f32,
}

impl Clav {
    pub(crate) fn new(patch: &Patch, sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        let longest = (sr / LOWEST_HZ) as usize + 4;
        Self {
            patch: *patch,
            keys: Keys::new(VOICES),
            voices: (0..VOICES)
                .map(|_| Voice {
                    line: vec![0.0; longest],
                    write: 0,
                    length: 100.0,
                    low: 0.0,
                    keep: 0.0,
                    velocity: 0.0,
                    releasing: false,
                    follow: 0.0,
                    click: 0.0,
                    noise: 1,
                    dc_in: 0.0,
                    dc_out: 0.0,
                    wah: Svf::default(),
                })
                .collect(),
            sample_rate: sr,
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
                let f = hz(key, 0.0).max(LOWEST_HZ);
                v.length = sr / f;
                v.velocity = velocity;
                v.releasing = false;
                v.click = 1.0;
                v.noise = u32::from(key).wrapping_mul(2_654_435_761) | 1;
                if fresh {
                    v.line.fill(0.0);
                    v.low = 0.0;
                    v.dc_in = 0.0;
                    v.dc_out = 0.0;
                    v.wah = Svf::default();
                }
                // The tangent presses one end of the string: a smooth bump,
                // narrower the harder it strikes, with a little grit.
                let n = v.line.len();
                let period = (v.length as usize).max(4);
                let hard = patch[HARDNESS] * 0.6 + velocity * 0.4;
                let width = ((period as f32 * (0.45 - 0.4 * hard)) as usize).max(2);
                for k in 0..period {
                    let bump = if k < width {
                        0.5 - 0.5 * (TAU * k as f32 / width as f32).cos()
                    } else {
                        0.0
                    };
                    let grit = v.noise() * 0.12 * hard;
                    let at = (v.write + n - period + k) % n;
                    v.line[at] = bump + grit - 0.5 * width as f32 / period as f32;
                }
                v.follow = 1.0;
            }
            Change::Release => v.releasing = true,
            Change::Kill => {
                v.line.fill(0.0);
                v.follow = 0.0;
            }
        }
    }
}

impl Instrument for Clav {
    fn event(&mut self, msg: MidiMessage) {
        let (voices, patch, sr) = (&mut self.voices, &self.patch, self.sample_rate);
        self.keys
            .event(msg, |i, c| Self::apply(voices, patch, sr, i, c));
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let sr = self.sample_rate;
        let p = self.patch;
        // Muting the strings takes highs and sustain alike.
        let smooth = (0.55 - 0.45 * p[BRILLIANCE]) + p[MUTE] * 0.3;
        let held = p[DECAY] * (1.0 - 0.9 * p[MUTE]);
        let pickups = p[PICKUPS] as u8;
        for (n, v) in self.voices.iter_mut().enumerate() {
            let m = self.keys.metas[n];
            if !m.active {
                continue;
            }
            let c = m.channel as usize;
            let bend = self.keys.channels.bend[c];
            let length = v.length / (bend / 12.0).exp2();
            let freq = sr / length;
            let time = if v.releasing { p[RELEASE] } else { held };
            v.keep = 10f32.powf(-3.0 / (freq * time.max(0.005)));
            // The loss filter delays the loop; take that off the length.
            let delay = (length - smooth / (1.0 - smooth)).clamp(2.0, (v.line.len() - 2) as f32);
            let loud = 1.0 - p[VELOCITY] + p[VELOCITY] * v.velocity;
            let level = loud * p[GAIN] * self.keys.channels.volume[c];
            let (pl, pr) = crate::voices::pan_gains(self.keys.channels.pan[c]);
            let (pl, pr) = (pl * std::f32::consts::SQRT_2, pr * std::f32::consts::SQRT_2);
            let click_fall = (-1.0 / (0.002 * sr)).exp();
            for i in 0..l.len().min(r.len()) {
                let x = v.at(delay - 1.0);
                v.low = x * (1.0 - smooth) + v.low * smooth;
                let fed = v.low * v.keep;
                v.write = (v.write + 1) % v.line.len();
                v.line[v.write] = fed;
                // A pickup at a point of the string hears the wave against its
                // echo from the end, which hollows out some harmonics.
                let near = fed - v.at(delay * 0.12);
                let far = fed - v.at(delay * 0.31);
                let mut s = match pickups {
                    0 => far,
                    1 => near,
                    2 => (near + far) * 0.6,
                    _ => near - far,
                };
                if v.click > 1e-3 {
                    s += v.noise() * v.click * p[CLICK] * 0.25;
                    v.click *= click_fall;
                }
                // Block the offset a one-sided strike leaves.
                v.dc_out = s - v.dc_in + 0.995 * v.dc_out;
                v.dc_in = s;
                let mut s = v.dc_out;
                v.follow += (s.abs() - v.follow) * if s.abs() > v.follow { 0.02 } else { 0.001 };
                if p[WAH] > 0.0 {
                    // Each note opens a band that falls with it.
                    let cutoff = 300.0 + 3_500.0 * (v.follow * 3.0).min(1.0);
                    let coefs = SvfCoefs::new(cutoff, 0.7, sr);
                    let band = v.wah.tick(&coefs, Mode::Band, s) * 2.0;
                    s += (band - s) * p[WAH];
                }
                let s = drive(s * 1.6, p[DRIVE]) * level;
                l[i] += s * pl;
                r[i] += s * pr;
                // Freed at the very sample, whatever the block size.
                if v.follow < 2e-4 && v.click <= 1e-3 {
                    self.keys.metas[n].active = false;
                    break;
                }
            }
            self.keys.metas[n].level = v.follow;
        }
    }

    fn all_notes_off(&mut self) {
        let (voices, patch, sr) = (&mut self.voices, &self.patch, self.sample_rate);
        self.keys
            .release_all(|i, c| Self::apply(voices, patch, sr, i, c));
    }
}

impl NativeInstrument for Clav {
    fn set_patch(&mut self, patch: &Patch) {
        self.patch = *patch;
    }

    fn active_voices(&self) -> usize {
        self.keys.active()
    }
}
