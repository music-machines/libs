//! Prism: two oscillators (wavetable or two-operator FM) with unison, a sub
//! oscillator and noise, into two multimode filters, with two envelopes, two
//! LFOs and a modulation matrix.

// Filters, sides and LFOs are walked by number across several arrays.
#![allow(clippy::needless_range_loop)]

mod params;
mod wavetable;

use std::sync::Arc;

use mm_midi::{Instrument, MidiMessage};

use self::params::*;
use self::wavetable::{tables, Wavetable};
use super::svf::{Mode, Svf, SvfCoefs};
use super::{NativeInstrument, NativeKind, Patch, MAX_PARAMS};
use crate::env::{AdsrParams, EnvCoefs, Envelope};
use crate::voices::{choose_voice, pan_gains, ChannelState, HasMeta, VoiceMeta, VIBRATO_HZ};

pub(crate) use self::params::params;

/// Notes it can sound at once in the polyphonic mode.
const VOICES: usize = 16;
/// Most copies of one oscillator.
const UNISON: usize = 7;
/// Frames between updates of pitch, filters and modulation, counted on the
/// timeline so a render doesn't depend on its block sizes.
const CONTROL: u64 = 32;
/// Keys a mono voice remembers to go back to.
const HELD: usize = 16;

/// A repeatable pseudo-random number from 0 to 1.
fn scatter(a: u64, b: u64) -> f32 {
    let mut x = a
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(b.wrapping_mul(0xBF58_476D_1CE4_E5B9))
        .wrapping_add(0x94D0_49BB_1331_11EB);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
}

/// An LFO `cycles` after its start, from -1 to 1.
fn lfo_shape(shape: u8, cycles: f64) -> f32 {
    let p = cycles.rem_euclid(1.0) as f32;
    match shape {
        0 => (p * std::f32::consts::TAU).sin(),
        // Starting at zero and rising, like the sine.
        1 => 1.0 - 4.0 * ((p + 0.25).fract() - 0.5).abs(),
        2 => 1.0 - 2.0 * p,
        3 => {
            if p < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        // Sample and hold: a new value each cycle.
        _ => scatter(cycles.floor() as u64, 71) * 2.0 - 1.0,
    }
}

#[derive(Clone, Copy, Default)]
struct OscState {
    phase: [f32; UNISON],
    /// The modulator's phase, and its last output for feedback.
    mod_phase: [f32; UNISON],
    feedback: [f32; UNISON],
    dt: [f32; UNISON],
    gain_l: [f32; UNISON],
    gain_r: [f32; UNISON],
    count: usize,
    level: f32,
    mip: usize,
    position: f32,
    index: f32,
}

#[derive(Clone, Copy)]
struct Voice {
    meta: VoiceMeta,
    amp: Envelope,
    menv: Envelope,
    osc: [OscState; 2],
    sub_phase: f32,
    sub_dt: f32,
    noise: u32,
    noise_level: f32,
    /// `[filter][stage][side]`.
    svf: [[[Svf; 2]; 2]; 2],
    coefs: [[SvfCoefs; 2]; 2],
    /// Where the pitch is now and where it is gliding to, in keys.
    pitch: f32,
    target: f32,
    velocity: f32,
    random: f32,
    /// Frames since the note started.
    age: u64,
    /// The timeline frame the voice was last updated at.
    clock: u64,
    /// LFO cycles since the note, for the retriggered ones.
    lfo: [f64; 2],
    lfo_value: [f32; 2],
    gain: [f32; 2],
    gain_to: [f32; 2],
}

impl Voice {
    fn new(sample_rate: f32) -> Self {
        let flat = SvfCoefs::new(1_000.0, 0.0, sample_rate);
        Self {
            meta: VoiceMeta::idle(),
            amp: Envelope::new(),
            menv: Envelope::new(),
            osc: [OscState::default(); 2],
            sub_phase: 0.0,
            sub_dt: 0.0,
            noise: 1,
            noise_level: 0.0,
            svf: Default::default(),
            coefs: [[flat; 2]; 2],
            pitch: 60.0,
            target: 60.0,
            velocity: 0.0,
            random: 0.0,
            age: 0,
            clock: 0,
            lfo: [0.0; 2],
            lfo_value: [0.0; 2],
            gain: [0.0; 2],
            gain_to: [0.0; 2],
        }
    }
}

impl HasMeta for Voice {
    fn meta(&self) -> &VoiceMeta {
        &self.meta
    }
}

/// What the voices share, worked out from the patch.
struct Shared {
    patch: Patch,
    sample_rate: f32,
    amp_c: EnvCoefs,
    menv_c: EnvCoefs,
    bpm: f32,
    /// Whether the patch routes the mod wheel itself; if not, it is vibrato.
    wheel_routed: bool,
}

impl Shared {
    fn at(&self, i: usize) -> f32 {
        self.patch[i]
    }

    fn choice(&self, i: usize) -> u8 {
        self.patch[i] as u8
    }

    fn lfo_hz(&self, lfo: usize) -> f32 {
        let base = LFO + lfo * LFO_PARAMS;
        let beats = SYNC_BEATS[self.choice(base + L_SYNC) as usize % SYNC_BEATS.len()];
        if beats > 0.0 {
            self.bpm / 60.0 / beats
        } else {
            self.at(base + L_RATE)
        }
    }
}

/// The wavetable and FM synthesizer. See [`NativeKind::Prism`] for its
/// parameters.
///
/// Voices are allocated up front; nothing allocates afterwards. Responds to
/// pitch bend, CC 1 (mod wheel: vibrato, unless the modulation matrix uses it),
/// CC 7, 10, 64, 120 and 123.
pub struct Prism {
    s: Shared,
    tables: Arc<[Wavetable]>,
    voices: Vec<Voice>,
    channels: ChannelState,
    /// The timeline frame of the next sample.
    pos: u64,
    /// Cycles of the free-running LFOs, and of the wheel's vibrato.
    lfo: [f64; 2],
    held: [(u8, u8); HELD],
    held_len: usize,
    /// The last key started, where a glide begins.
    last_key: Option<f32>,
    counter: u64,
}

fn envelopes(patch: &Patch, sr: f32) -> (EnvCoefs, EnvCoefs) {
    let adsr = |base: usize| {
        AdsrParams::new(
            patch[base],
            patch[base + 1],
            patch[base + 2],
            patch[base + 3],
        )
    };
    (
        EnvCoefs::new(adsr(AMP_ENV), sr),
        EnvCoefs::new(adsr(MOD_ENV), sr),
    )
}

fn legal(patch: &Patch) -> Patch {
    let mut out = [0.0; MAX_PARAMS];
    for ((to, from), spec) in out.iter_mut().zip(patch).zip(params()) {
        *to = spec.clamp(*from);
    }
    out
}

impl Prism {
    pub fn new(patch: &Patch, sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        let patch = legal(patch);
        let (amp_c, menv_c) = envelopes(&patch, sr);
        let mut prism = Self {
            s: Shared {
                patch,
                sample_rate: sr,
                amp_c,
                menv_c,
                bpm: 120.0,
                wheel_routed: false,
            },
            tables: tables(),
            voices: (0..VOICES).map(|_| Voice::new(sr)).collect(),
            channels: ChannelState::default(),
            pos: 0,
            lfo: [0.0; 2],
            held: [(0, 0); HELD],
            held_len: 0,
            last_key: None,
            counter: 0,
        };
        prism.set_patch(&patch);
        prism
    }

    /// A parameter's index, for tests and hosts.
    pub fn index_of(id: &str) -> Option<usize> {
        NativeKind::Prism.index_of(id)
    }

    fn mono(&self) -> bool {
        self.s.choice(VOICE_MODE) != 0
    }

    /// Recompute everything about one voice that doesn't change every sample.
    fn update(s: &Shared, ch: &ChannelState, lfo: [f64; 2], v: &mut Voice, dt_frames: u64) {
        let sr = s.sample_rate;
        let c = (v.meta.channel & 15) as usize;

        // Glide.
        let glide = s.at(GLIDE);
        if glide > 0.001 && dt_frames > 0 {
            let k = 1.0 - (-4.6 * dt_frames as f32 / (glide * sr)).exp();
            v.pitch += (v.target - v.pitch) * k;
        } else if glide <= 0.001 {
            v.pitch = v.target;
        }

        // Sources.
        let secs = v.age as f32 / sr;
        for l in 0..2 {
            let base = LFO + l * LFO_PARAMS;
            let cycles = if s.choice(base + L_RETRIG) == 1 {
                v.lfo[l]
            } else {
                lfo[l]
            };
            let fade = s.at(base + L_FADE);
            let grown = if fade > 0.0 {
                (secs / fade).min(1.0)
            } else {
                1.0
            };
            v.lfo_value[l] = lfo_shape(s.choice(base + L_SHAPE), cycles) * grown;
        }
        let sources: [f32; SOURCE_COUNT] = [
            0.0,
            v.lfo_value[0],
            v.lfo_value[1],
            v.menv.level(),
            v.amp.level(),
            v.velocity,
            (v.meta.key as f32 - 60.0) / 60.0,
            ch.modulation[c],
            ch.bend[c] / s.at(BEND).max(1.0),
            v.random,
        ];
        let mut to = [0.0f32; DEST_COUNT];
        for slot in 0..SLOTS {
            let base = MATRIX + slot * SLOT_PARAMS;
            let source = s.choice(base) as usize;
            let dest = s.choice(base + 1) as usize;
            if source > 0 && dest > 0 {
                to[dest] += sources[source % SOURCE_COUNT] * s.at(base + 2);
            }
        }

        // Pitch. Squaring gives small amounts, as for vibrato, room to work.
        let semis = |x: f32| x * x.abs() * 24.0;
        let bend = if s.wheel_routed {
            ch.bend[c]
        } else {
            // Vibrato on the shared rate, in step with the timeline.
            let secs = v.clock as f64 / f64::from(sr);
            ch.pitch(
                v.meta.channel,
                (secs * f64::from(VIBRATO_HZ)).fract() as f32,
            )
        };
        let key = v.pitch + bend + semis(to[D_PITCH]);
        let hz = 440.0 * ((key - 69.0) / 12.0).exp2();

        // Oscillators.
        for (n, o) in v.osc.iter_mut().enumerate() {
            let base = n * OSC_PARAMS;
            let own = if n == 0 { to[D_A_PITCH] } else { to[D_B_PITCH] };
            let tune = s.at(base + O_COARSE) + s.at(base + O_FINE) / 100.0 + semis(own);
            let f = hz * (tune / 12.0).exp2();
            let count = (s.at(base + O_UNISON) as usize).clamp(1, UNISON);
            let detune = (s.at(base + O_DETUNE) + to[D_DETUNE] * 100.0).max(0.0);
            let norm = std::f32::consts::SQRT_2 / (count as f32).sqrt();
            let mut top: f32 = 0.0;
            for u in 0..count {
                let off = if count == 1 {
                    0.0
                } else {
                    u as f32 / (count - 1) as f32 * 2.0 - 1.0
                };
                o.dt[u] = (f * (off * detune / 1200.0).exp2() / sr).min(0.49);
                top = top.max(o.dt[u]);
                let (l, r) = pan_gains(s.at(base + O_PAN) + off * s.at(base + O_SPREAD));
                o.gain_l[u] = l * norm;
                o.gain_r[u] = r * norm;
            }
            o.count = count;
            let level_to = if n == 0 { D_A_LEVEL } else { D_B_LEVEL };
            o.level = (s.at(base + O_LEVEL) + to[level_to]).clamp(0.0, 1.0);
            o.mip = Wavetable::level(top);
            let (pos_to, index_to) = if n == 0 {
                (D_A_POS, D_A_INDEX)
            } else {
                (D_B_POS, D_B_INDEX)
            };
            o.position = (s.at(base + O_POS) + to[pos_to]).clamp(0.0, 1.0);
            let index = (s.at(base + O_INDEX) + to[index_to] * 8.0).clamp(0.0, 16.0);
            // High notes get less modulation, to keep sidebands below Nyquist.
            let ratio = s.at(base + O_RATIO);
            let room = (0.45 / top.max(1e-6) - 1.0) / ratio.max(0.25) - 1.0;
            o.index = index.min(room.max(0.0));
        }
        let sub_octave = f32::from(s.choice(SUB_OCTAVE) + 1);
        v.sub_dt = (hz * (-sub_octave).exp2() / sr).min(0.49);
        v.noise_level = (s.at(NOISE) + to[D_NOISE]).clamp(0.0, 1.0);

        // Filters.
        let env = v.menv.level();
        let key_oct = (key - 60.0) / 12.0;
        for f in 0..2 {
            let base = FILTER + f * FILTER_PARAMS;
            let (cut_to, res_to) = if f == 0 {
                (D_CUT1, D_RES1)
            } else {
                (D_CUT2, D_RES2)
            };
            let octaves =
                key_oct * s.at(base + F_KEY) + env * s.at(base + F_ENV) + to[cut_to] * 5.0;
            let cutoff = s.at(base + F_CUTOFF) * octaves.clamp(-12.0, 12.0).exp2();
            let res = (s.at(base + F_RES) + to[res_to]).clamp(0.0, 1.0);
            v.coefs[f] = [
                SvfCoefs::new(cutoff, res, sr),
                // The second stage of a steep filter resonates less.
                SvfCoefs::new(cutoff, res * 0.5, sr),
            ];
        }

        // Level and position.
        let sens = s.at(AMP_VEL);
        let loud = 1.0 - sens + sens * v.velocity;
        let level = s.at(GAIN) * loud * ch.volume[c] * (1.0 + to[D_LEVEL]).max(0.0);
        let (l, r) = pan_gains((ch.pan[c] + to[D_PAN]).clamp(-1.0, 1.0));
        v.gain_to = [
            level * l * std::f32::consts::SQRT_2,
            level * r * std::f32::consts::SQRT_2,
        ];

        // Retriggered LFOs run on, at whatever rate they are pushed to now.
        for (l, to) in [to[D_LFO1_RATE], to[D_LFO2_RATE]].into_iter().enumerate() {
            if dt_frames == 0 {
                break;
            }
            let hz = s.lfo_hz(l) * (to * 3.0).clamp(-6.0, 6.0).exp2();
            v.lfo[l] += f64::from(hz) * CONTROL as f64 / f64::from(sr);
        }
    }

    /// One voice's samples, added to `l` and `r`.
    fn play(s: &Shared, tables: &[Wavetable], v: &mut Voice, l: &mut [f32], r: &mut [f32]) {
        use std::f32::consts::TAU;
        let cross = s.at(CROSS_FM);
        let sub_level = s.at(SUB_LEVEL);
        let fm = [s.choice(O_MODE) == 1, s.choice(OSC_PARAMS + O_MODE) == 1];
        let table = [0, 1].map(|n| {
            let i = s.choice(n * OSC_PARAMS + O_TABLE) as usize;
            &tables[i % tables.len()]
        });
        let ratio = [s.at(O_RATIO), s.at(OSC_PARAMS + O_RATIO)];
        let feedback = [s.at(O_FEEDBACK), s.at(OSC_PARAMS + O_FEEDBACK)];
        let kinds = [0, 1].map(|f| s.choice(FILTER + f * FILTER_PARAMS + F_TYPE));
        let drive = [0, 1].map(|f| s.at(FILTER + f * FILTER_PARAMS + F_DRIVE));
        let parallel = s.choice(ROUTING) == 1;

        for i in 0..l.len() {
            let a = v.amp.tick(&s.amp_c);
            v.menv.tick(&s.menv_c);
            if v.amp.is_idle() {
                v.meta.active = false;
                break;
            }
            let (mut left, mut right) = (0.0f32, 0.0f32);
            // Oscillator B first: its first copy can modulate A.
            let mut modulator = 0.0;
            for n in [1usize, 0] {
                let o = &mut v.osc[n];
                let sounds = o.level > 0.0 || (n == 1 && cross > 0.0);
                if !sounds {
                    continue;
                }
                let shift = if n == 0 { cross * modulator } else { 0.0 };
                for u in 0..o.count {
                    let dt = o.dt[u];
                    let x = if fm[n] {
                        let m = (TAU * o.mod_phase[u] + feedback[n] * 1.5 * o.feedback[u]).sin();
                        o.feedback[u] = m;
                        o.mod_phase[u] = (o.mod_phase[u] + dt * ratio[n]).fract();
                        (TAU * o.phase[u] + o.index * m + shift).sin()
                    } else {
                        let p = (o.phase[u] + shift / TAU).rem_euclid(1.0);
                        table[n].read(o.mip, o.position, p)
                    };
                    o.phase[u] = (o.phase[u] + dt).fract();
                    if n == 1 && u == 0 {
                        modulator = x;
                    }
                    left += x * o.gain_l[u] * o.level;
                    right += x * o.gain_r[u] * o.level;
                }
            }
            let mut mid = 0.0;
            if sub_level > 0.0 {
                mid += (TAU * v.sub_phase).sin() * sub_level;
                v.sub_phase = (v.sub_phase + v.sub_dt).fract();
            }
            if v.noise_level > 0.0 {
                // xorshift32.
                v.noise ^= v.noise << 13;
                v.noise ^= v.noise >> 17;
                v.noise ^= v.noise << 5;
                mid += (v.noise as f32 / u32::MAX as f32 * 2.0 - 1.0) * v.noise_level;
            }
            let dry = [left + mid, right + mid];
            let mut out = dry;
            for side in 0..2 {
                let mut x = dry[side];
                let mut sum = 0.0;
                let mut used = 0;
                for f in 0..2 {
                    if kinds[f] == 0 {
                        continue;
                    }
                    let mut y = if parallel { dry[side] } else { x };
                    if drive[f] > 0.0 {
                        let g = 1.0 + drive[f] * 9.0;
                        y = (y * g).tanh() / g.sqrt();
                    }
                    let (mode, steep) = FILTER_MODES[(kinds[f] - 1) as usize % FILTER_MODES.len()];
                    y = v.svf[f][0][side].tick(&v.coefs[f][0], mode, y);
                    if steep {
                        y = v.svf[f][1][side].tick(&v.coefs[f][1], mode, y);
                    }
                    x = y;
                    sum += y;
                    used += 1;
                }
                out[side] = match (parallel, used) {
                    (_, 0) => dry[side],
                    (true, n) => sum / n as f32,
                    (false, _) => x,
                };
            }
            for side in 0..2 {
                v.gain[side] += (v.gain_to[side] - v.gain[side]) * 0.1;
            }
            l[i] += out[0] * a * v.gain[0];
            r[i] += out[1] * a * v.gain[1];
        }
        v.meta.level = v.amp.level();
    }

    /// Start voice `i` on `key`; `retrigger` restarts its envelopes.
    fn start(&mut self, i: usize, channel: u8, key: u8, velocity: u8, retrigger: bool) {
        self.counter += 1;
        let pos = self.pos;
        let glide_from = self.last_key.filter(|_| self.s.at(GLIDE) > 0.001);
        let v = &mut self.voices[i];
        let fresh = !v.meta.active;
        if fresh {
            for o in &mut v.osc {
                o.mod_phase = [0.0; UNISON];
                o.feedback = [0.0; UNISON];
                for (u, p) in o.phase.iter_mut().enumerate() {
                    // The first copy starts clean; the rest are spread out.
                    *p = if u == 0 {
                        0.0
                    } else {
                        scatter(u64::from(key), u as u64)
                    };
                }
            }
            v.sub_phase = 0.0;
            v.svf = Default::default();
            v.amp = Envelope::new();
            v.menv = Envelope::new();
        }
        v.noise = (scatter(pos, u64::from(key)) * u32::MAX as f32) as u32 | 1;
        v.meta = VoiceMeta {
            active: true,
            releasing: false,
            level: v.amp.level(),
            channel,
            key,
            note_down: true,
            pedal_held: false,
            age: self.counter,
        };
        v.target = f32::from(key);
        v.velocity = f32::from(velocity) / 127.0;
        if fresh {
            v.pitch = glide_from.unwrap_or(v.target);
        }
        if fresh || retrigger {
            v.age = 0;
            v.lfo = [0.0; 2];
            v.random = scatter(pos, u64::from(key) + 1000) * 2.0 - 1.0;
            v.amp.note_on();
            v.menv.note_on();
        }
        v.clock = pos;
        Self::update(&self.s, &self.channels, self.lfo, v, 0);
        if fresh {
            v.gain = v.gain_to;
        }
        self.last_key = Some(f32::from(key));
    }

    fn release(v: &mut Voice) {
        v.amp.note_off();
        v.menv.note_off();
        v.meta.releasing = true;
        v.meta.note_down = false;
        v.meta.pedal_held = false;
    }

    fn forget(&mut self, key: u8) {
        if let Some(i) = self.held[..self.held_len].iter().position(|h| h.0 == key) {
            self.held.copy_within(i + 1..self.held_len, i);
            self.held_len -= 1;
        }
    }

    fn note_on(&mut self, channel: u8, key: u8, velocity: u8) {
        let channel = channel & 15;
        if !self.mono() {
            let i = choose_voice(&self.voices, channel, key);
            self.start(i, channel, key, velocity, true);
            return;
        }
        self.forget(key);
        if self.held_len == HELD {
            self.held.copy_within(1.., 0);
            self.held_len -= 1;
        }
        self.held[self.held_len] = (key, velocity);
        self.held_len += 1;
        let tied = self.voices[0].meta.active && !self.voices[0].meta.releasing;
        let legato = self.s.choice(VOICE_MODE) == 2;
        self.start(0, channel, key, velocity, !(legato && tied));
    }

    fn note_off(&mut self, channel: u8, key: u8) {
        let channel = channel & 15;
        let pedal = self.channels.sustain[channel as usize];
        if self.mono() {
            self.forget(key);
            let v = &self.voices[0];
            if !(v.meta.active && v.meta.note_down && v.meta.key == key) {
                return;
            }
            if self.held_len > 0 {
                // Back to the key still held, without a new attack.
                let (key, velocity) = self.held[self.held_len - 1];
                self.start(0, channel, key, velocity, false);
                return;
            }
        }
        for v in &mut self.voices {
            if v.meta.active && v.meta.note_down && v.meta.channel == channel && v.meta.key == key {
                if pedal {
                    v.meta.note_down = false;
                    v.meta.pedal_held = true;
                } else {
                    Self::release(v);
                }
            }
        }
    }
}

impl Instrument for Prism {
    fn event(&mut self, msg: MidiMessage) {
        match msg {
            MidiMessage::NoteOn {
                channel,
                key,
                velocity,
            } if velocity > 0 => self.note_on(channel, key, velocity),
            MidiMessage::NoteOn { channel, key, .. }
            | MidiMessage::NoteOff { channel, key, .. } => self.note_off(channel, key),
            MidiMessage::PitchBend { channel, value } => {
                let range = self.s.at(BEND);
                self.channels.set_bend(channel, value, range);
            }
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => match controller {
                120 => {
                    self.held_len = 0;
                    for v in &mut self.voices {
                        v.amp.kill();
                        v.menv.kill();
                        v.meta.active = false;
                    }
                }
                123 => self.all_notes_off(),
                _ => {
                    if let Some(ch) = self.channels.control(channel, controller, value) {
                        for v in &mut self.voices {
                            if v.meta.active && v.meta.pedal_held && v.meta.channel == ch & 15 {
                                Self::release(v);
                            }
                        }
                    }
                }
            },
            MidiMessage::ProgramChange { .. }
            | MidiMessage::ChannelPressure { .. }
            | MidiMessage::PolyPressure { .. } => {}
        }
    }

    fn scheduled(&mut self, frame: u64, msg: MidiMessage) {
        self.set_frame(frame);
        self.event(msg);
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let frames = l.len().min(r.len());
        let mut done = 0;
        while done < frames {
            let into = self.pos % CONTROL;
            if into == 0 {
                for v in self.voices.iter_mut().filter(|v| v.meta.active) {
                    v.clock = self.pos;
                    Self::update(&self.s, &self.channels, self.lfo, v, CONTROL);
                }
                for n in 0..2 {
                    self.lfo[n] += f64::from(self.s.lfo_hz(n)) * CONTROL as f64
                        / f64::from(self.s.sample_rate);
                }
            }
            let n = (frames - done).min((CONTROL - into) as usize);
            for v in self.voices.iter_mut().filter(|v| v.meta.active) {
                Self::play(
                    &self.s,
                    &self.tables,
                    v,
                    &mut l[done..done + n],
                    &mut r[done..done + n],
                );
                v.age += n as u64;
            }
            self.pos += n as u64;
            done += n;
        }
    }

    fn all_notes_off(&mut self) {
        self.held_len = 0;
        for v in &mut self.voices {
            if v.meta.active {
                Self::release(v);
            }
        }
    }

    fn set_frame(&mut self, frame: u64) {
        if frame == self.pos {
            return;
        }
        // A seek: the free LFOs go to where they would be at that moment.
        self.pos = frame;
        for n in 0..2 {
            self.lfo[n] = (frame / CONTROL) as f64 * CONTROL as f64 * f64::from(self.s.lfo_hz(n))
                / f64::from(self.s.sample_rate);
        }
    }
}

impl NativeInstrument for Prism {
    fn set_patch(&mut self, patch: &Patch) {
        let was_mono = self.mono();
        self.s.patch = legal(patch);
        let (amp, menv) = envelopes(&self.s.patch, self.s.sample_rate);
        self.s.amp_c = amp;
        self.s.menv_c = menv;
        self.s.wheel_routed =
            (0..SLOTS).any(|n| self.s.choice(MATRIX + n * SLOT_PARAMS) == SOURCE_WHEEL);
        if was_mono != self.mono() {
            self.all_notes_off();
        }
    }

    fn set_tempo(&mut self, bpm: f32) {
        if bpm.is_finite() && bpm > 0.0 {
            self.s.bpm = bpm;
        }
    }

    fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.meta.active).count()
    }
}

/// The filter types after "Off", and whether each is steep (24 dB an octave).
const FILTER_MODES: [(Mode, bool); 6] = [
    (Mode::Low, false),
    (Mode::Low, true),
    (Mode::High, false),
    (Mode::High, true),
    (Mode::Band, false),
    (Mode::Notch, false),
];
