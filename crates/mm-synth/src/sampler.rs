use std::sync::Arc;

use mm_core::AudioClip;
use mm_midi::{Instrument, MidiMessage};

use crate::env::{AdsrParams, EnvCoefs, Envelope};
use crate::voices::{choose_voice, pan_gains, ChannelState, HasMeta, VoiceMeta, VIBRATO_HZ};

/// Frames between pitch updates.
const CONTROL_PERIOD: usize = 32;

/// A sample mapped to a range of keys and velocities.
#[derive(Clone)]
pub struct Zone {
    pub sample: Arc<AudioClip>,
    /// The key at which the sample plays at its original pitch.
    pub root_key: u8,
    pub key_lo: u8,
    pub key_hi: u8,
    pub vel_lo: u8,
    pub vel_hi: u8,
    /// Fine tuning in cents.
    pub tune_cents: f32,
    pub gain: f32,
    /// -1 (left) to 1 (right).
    pub pan: f32,
    /// Sustain loop in frames `(start, end)`: while the key is held (and during
    /// the release) playback wraps from `end` back to `start`. `end` may be the
    /// sample length. Ignored for one-shot zones.
    pub loop_range: Option<(usize, usize)>,
    /// Play to the end whatever happens to the key (drums).
    pub one_shot: bool,
}

impl Zone {
    /// A zone covering the whole keyboard and velocity range.
    pub fn new(sample: Arc<AudioClip>, root_key: u8) -> Self {
        Self {
            sample,
            root_key,
            key_lo: 0,
            key_hi: 127,
            vel_lo: 1,
            vel_hi: 127,
            tune_cents: 0.0,
            gain: 1.0,
            pan: 0.0,
            loop_range: None,
            one_shot: false,
        }
    }

    pub fn keys(mut self, lo: u8, hi: u8) -> Self {
        self.key_lo = lo;
        self.key_hi = hi;
        self
    }

    pub fn velocities(mut self, lo: u8, hi: u8) -> Self {
        self.vel_lo = lo;
        self.vel_hi = hi;
        self
    }

    fn matches(&self, key: u8, velocity: u8) -> bool {
        (self.key_lo..=self.key_hi).contains(&key)
            && (self.vel_lo..=self.vel_hi).contains(&velocity)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SamplerParams {
    pub voices: usize,
    pub amp: AdsrParams,
    pub gain: f32,
    pub bend_range: f32,
}

impl Default for SamplerParams {
    fn default() -> Self {
        Self {
            voices: 16,
            amp: AdsrParams::new(0.002, 0.0, 1.0, 0.15),
            gain: 0.5,
            bend_range: 2.0,
        }
    }
}

struct Voice {
    meta: VoiceMeta,
    zone: usize,
    env: Envelope,
    pos: f64,
    base_step: f64,
    step: f64,
    velocity: f32,
    gain_l: f32,
    gain_r: f32,
}

impl HasMeta for Voice {
    fn meta(&self) -> &VoiceMeta {
        &self.meta
    }
}

/// Plays audio zones, pitched by key with linear interpolation.
///
/// The first zone whose key and velocity ranges match starts the note, so put
/// more specific zones first. Zones are fixed when the sampler is built (swap
/// in a new one through the graph to change them), and playing never allocates.
/// Supports pitch bend, CC 7, CC 10, CC 64 sustain, CC 120 and CC 123, and
/// the same voice stealing as [`crate::Synth`].
pub struct Sampler {
    p: SamplerParams,
    zones: Vec<Zone>,
    sample_rate: f64,
    env_c: EnvCoefs,
    voices: Vec<Voice>,
    channels: ChannelState,
    /// Phase of the vibrato, 0 to 1.
    lfo: f32,
    until_control: usize,
    counter: u64,
}

impl Sampler {
    pub fn new(zones: Vec<Zone>, params: SamplerParams, sample_rate: u32) -> Self {
        let voices = (0..params.voices.max(1))
            .map(|_| Voice {
                meta: VoiceMeta::idle(),
                zone: 0,
                env: Envelope::new(),
                pos: 0.0,
                base_step: 1.0,
                step: 1.0,
                velocity: 0.0,
                gain_l: 0.0,
                gain_r: 0.0,
            })
            .collect();
        Self {
            env_c: EnvCoefs::new(params.amp, sample_rate as f32),
            p: params,
            zones,
            sample_rate: sample_rate as f64,
            voices,
            channels: ChannelState::default(),
            lfo: 0.0,
            until_control: 0,
            counter: 0,
        }
    }

    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.meta.active).count()
    }

    fn update_voice(ch: &ChannelState, lfo: f32, p: &SamplerParams, zone: &Zone, v: &mut Voice) {
        let c = (v.meta.channel & 15) as usize;
        v.step = v.base_step * (ch.pitch(v.meta.channel, lfo) as f64 / 12.0).exp2();
        let (pl, pr) = pan_gains((zone.pan + ch.pan[c]).clamp(-1.0, 1.0));
        let g = v.velocity * p.gain * zone.gain * ch.volume[c] * std::f32::consts::SQRT_2;
        v.gain_l = g * pl;
        v.gain_r = g * pr;
    }

    fn note_on(&mut self, channel: u8, key: u8, velocity: u8) {
        let Some(zi) = self.zones.iter().position(|z| z.matches(key, velocity)) else {
            return;
        };
        let i = choose_voice(&self.voices, channel, key);
        self.counter += 1;
        let z = &self.zones[zi];
        let v = &mut self.voices[i];
        if !v.meta.active {
            v.env = Envelope::new();
        }
        v.meta = VoiceMeta {
            active: true,
            releasing: false,
            level: v.env.level(),
            channel: channel & 15,
            key,
            note_down: true,
            pedal_held: false,
            age: self.counter,
        };
        v.zone = zi;
        v.pos = 0.0;
        let semis = key as f64 - z.root_key as f64 + z.tune_cents as f64 / 100.0;
        v.base_step = (semis / 12.0).exp2() * z.sample.sample_rate as f64 / self.sample_rate;
        v.env.note_on();
        v.velocity = velocity as f32 / 127.0;
        Self::update_voice(&self.channels, self.lfo, &self.p, z, v);
    }

    fn release(v: &mut Voice) {
        v.env.note_off();
        v.meta.releasing = true;
        v.meta.note_down = false;
        v.meta.pedal_held = false;
    }

    fn note_off(&mut self, channel: u8, key: u8) {
        let pedal = self.channels.sustain[(channel & 15) as usize];
        for v in &mut self.voices {
            if v.meta.active
                && v.meta.note_down
                && v.meta.channel == channel & 15
                && v.meta.key == key
            {
                if self.zones[v.zone].one_shot {
                    v.meta.note_down = false;
                } else if pedal {
                    v.meta.note_down = false;
                    v.meta.pedal_held = true;
                } else {
                    Self::release(v);
                }
            }
        }
    }
}

impl Instrument for Sampler {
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
                self.channels.set_bend(channel, value, self.p.bend_range);
            }
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => match controller {
                120 => {
                    for v in &mut self.voices {
                        v.env.kill();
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
            MidiMessage::ProgramChange { .. } => {}
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let frames = l.len().min(r.len());
        let mut done = 0;
        while done < frames {
            if self.until_control == 0 {
                self.lfo = (self.lfo
                    + CONTROL_PERIOD as f32 * VIBRATO_HZ / self.sample_rate as f32)
                    .fract();
                for v in self.voices.iter_mut().filter(|v| v.meta.active) {
                    Self::update_voice(&self.channels, self.lfo, &self.p, &self.zones[v.zone], v);
                }
                self.until_control = CONTROL_PERIOD;
            }
            let n = (frames - done).min(self.until_control);
            for v in self.voices.iter_mut().filter(|v| v.meta.active) {
                let z = &self.zones[v.zone];
                let s = &*z.sample;
                let len = s.l.len().min(s.r.len());
                // A one-shot plays through once, so its loop points are ignored.
                let looped = z
                    .loop_range
                    .filter(|&(ls, le)| !z.one_shot && le > ls && le <= len);
                for i in done..done + n {
                    let a = v.env.tick(&self.env_c);
                    if v.env.is_idle() {
                        v.meta.active = false;
                        break;
                    }
                    if let Some((ls, le)) = looped {
                        if v.pos >= le as f64 {
                            v.pos = ls as f64 + (v.pos - ls as f64) % (le - ls) as f64;
                        }
                    }
                    let p = v.pos as usize;
                    // The sample after `p`, which at the loop end is the loop start.
                    let q = match looped {
                        Some((ls, le)) if p + 1 >= le => ls,
                        _ => p + 1,
                    };
                    if p >= len || q >= len {
                        v.meta.active = false;
                        v.env.kill();
                        break;
                    }
                    let f = (v.pos - p as f64) as f32;
                    let sl = s.l[p] + (s.l[q] - s.l[p]) * f;
                    let sr = s.r[p] + (s.r[q] - s.r[p]) * f;
                    l[i] += sl * v.gain_l * a;
                    r[i] += sr * v.gain_r * a;
                    v.pos += v.step;
                }
                v.meta.level = v.env.level();
            }
            self.until_control -= n;
            done += n;
        }
    }

    fn all_notes_off(&mut self) {
        for v in &mut self.voices {
            if v.meta.active {
                Self::release(v);
            }
        }
    }
}
