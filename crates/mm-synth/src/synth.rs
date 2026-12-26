use mm_dsp::{Biquad, FilterKind};
use mm_midi::{Instrument, MidiMessage};

use crate::env::{AdsrParams, EnvCoefs, Envelope};
use crate::voices::{
    choose_voice, pan_gains, ChannelState, HasMeta, NoteExpression, VoiceMeta, PRESSURE_LIFT,
    PRESSURE_OCTAVES, TIMBRE_OCTAVES, VIBRATO_HZ,
};

/// Frames between filter and pitch updates.
const CONTROL_PERIOD: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waveform {
    Sine,
    /// Band-limited with PolyBLEP.
    Saw,
    /// Band-limited with PolyBLEP.
    Square,
    Triangle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SynthParams {
    /// Maximum simultaneous notes. A new note beyond that steals a voice.
    pub voices: usize,
    pub osc1: Waveform,
    pub osc2: Waveform,
    /// Pitch of oscillator 2 relative to 1.
    pub osc2_semitones: f32,
    pub osc2_detune_cents: f32,
    /// Level of oscillator 2 relative to oscillator 1 (0 turns it off).
    pub osc2_level: f32,
    pub amp: AdsrParams,
    /// Low-pass cutoff in Hz, before the envelope and key tracking.
    pub filter_cutoff: f32,
    pub filter_q: f32,
    pub filter_env: AdsrParams,
    /// Octaves the filter envelope opens the cutoff at its peak.
    pub filter_env_octaves: f32,
    /// 0 = cutoff ignores the key, 1 = it follows the key an octave per octave.
    pub filter_key_tracking: f32,
    /// Output gain per voice.
    pub gain: f32,
    /// Pitch bend range in semitones, either way.
    pub bend_range: f32,
    /// MPE, with this bend range on the member channels
    /// ([`ChannelState::mpe`](crate::ChannelState)). Each note then follows its
    /// own channel's bend, its pressure makes it louder and brighter and its
    /// CC 74 opens or closes the filter.
    pub mpe: Option<f32>,
}

impl Default for SynthParams {
    fn default() -> Self {
        Self {
            voices: 16,
            osc1: Waveform::Saw,
            osc2: Waveform::Saw,
            osc2_semitones: 0.0,
            osc2_detune_cents: 7.0,
            osc2_level: 0.7,
            amp: AdsrParams::new(0.005, 0.2, 0.7, 0.25),
            filter_cutoff: 3_000.0,
            filter_q: 0.9,
            filter_env: AdsrParams::new(0.005, 0.3, 0.3, 0.3),
            filter_env_octaves: 2.0,
            filter_key_tracking: 0.5,
            gain: 0.18,
            bend_range: 2.0,
            mpe: None,
        }
    }
}

struct Voice {
    meta: VoiceMeta,
    /// Followed while the key is down, then kept for the release.
    expression: NoteExpression,
    amp: Envelope,
    fenv: Envelope,
    filter: Biquad,
    phase1: f32,
    phase2: f32,
    dt1: f32,
    dt2: f32,
    base_hz: f32,
    velocity: f32,
    gain_l: f32,
    gain_r: f32,
}

impl HasMeta for Voice {
    fn meta(&self) -> &VoiceMeta {
        &self.meta
    }
}

/// A polyphonic subtractive synthesizer: two oscillators into a low-pass
/// filter with its own envelope, under an amplitude envelope.
///
/// Voices are allocated up front; `event` and `render` never allocate.
/// Implements pitch bend, CC 7 (volume), CC 10 (pan), CC 64 (sustain pedal),
/// CC 120 (all sound off) and CC 123 (all notes off). Velocity scales the
/// level. When all voices are busy the quietest releasing voice is stolen, else
/// the oldest; a stolen voice restarts its envelopes from where they are, so
/// the steal does not click at the amplitude stage.
pub struct Synth {
    p: SynthParams,
    sample_rate: f32,
    amp_c: EnvCoefs,
    fenv_c: EnvCoefs,
    voices: Vec<Voice>,
    channels: ChannelState,
    /// Phase of the vibrato, 0 to 1.
    lfo: f32,
    until_control: usize,
    counter: u64,
}

impl Synth {
    pub fn new(params: SynthParams, sample_rate: u32) -> Self {
        let sr = sample_rate as f32;
        let n = params.voices.max(1);
        let channels = ChannelState {
            mpe: params.mpe,
            ..ChannelState::default()
        };
        let filter = Biquad::new(
            FilterKind::LowPass,
            params.filter_cutoff,
            params.filter_q,
            0.0,
            sr,
        );
        let voices = (0..n)
            .map(|_| Voice {
                meta: VoiceMeta::idle(),
                expression: NoteExpression::NONE,
                amp: Envelope::new(),
                fenv: Envelope::new(),
                filter,
                phase1: 0.0,
                phase2: 0.0,
                dt1: 0.0,
                dt2: 0.0,
                base_hz: 440.0,
                velocity: 0.0,
                gain_l: 0.0,
                gain_r: 0.0,
            })
            .collect();
        Self {
            amp_c: EnvCoefs::new(params.amp, sr),
            fenv_c: EnvCoefs::new(params.filter_env, sr),
            p: params,
            sample_rate: sr,
            voices,
            channels,
            lfo: 0.0,
            until_control: 0,
            counter: 0,
        }
    }

    pub fn params(&self) -> &SynthParams {
        &self.p
    }

    /// Change the settings of a playing synth. Sounding notes carry on:
    /// envelopes keep their level, and pitch, filter and level follow at the
    /// next control update. `voices` is fixed at construction and ignored.
    /// Never allocates, so it is safe on the audio thread.
    pub fn set_params(&mut self, params: SynthParams) {
        let voices = self.p.voices;
        self.p = SynthParams { voices, ..params };
        self.channels.mpe = self.p.mpe;
        self.amp_c = EnvCoefs::new(self.p.amp, self.sample_rate);
        self.fenv_c = EnvCoefs::new(self.p.filter_env, self.sample_rate);
    }

    /// Notes currently sounding, including ones in their release.
    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.meta.active).count()
    }

    fn update_voice(p: &SynthParams, ch: &ChannelState, lfo: f32, sr: f32, v: &mut Voice) {
        if v.meta.note_down || v.meta.pedal_held {
            v.expression = ch.expression(v.meta.channel);
        }
        let x = v.expression;
        let semitones = ch.pitch(v.meta.channel, lfo) + x.bend;
        let hz1 = v.base_hz * (semitones / 12.0).exp2();
        let hz2 = hz1 * ((p.osc2_semitones + p.osc2_detune_cents / 100.0) / 12.0).exp2();
        v.dt1 = (hz1 / sr).min(0.49);
        v.dt2 = (hz2 / sr).min(0.49);
        let key_oct = (v.meta.key as f32 - 60.0) / 12.0 * p.filter_key_tracking;
        let touch = PRESSURE_OCTAVES * x.pressure + TIMBRE_OCTAVES * x.timbre;
        let cutoff =
            p.filter_cutoff * (key_oct + p.filter_env_octaves * v.fenv.level() + touch).exp2();
        let f = Biquad::new(
            FilterKind::LowPass,
            cutoff.min(sr * 0.45),
            p.filter_q,
            0.0,
            sr,
        );
        v.filter.retune(&f);
        let (pl, pr) = pan_gains(ch.position(v.meta.channel));
        let g = v.velocity * p.gain * ch.level(v.meta.channel) * (1.0 + PRESSURE_LIFT * x.pressure);
        v.gain_l = g * pl * std::f32::consts::SQRT_2;
        v.gain_r = g * pr * std::f32::consts::SQRT_2;
    }

    fn note_on(&mut self, channel: u8, key: u8, velocity: u8) {
        let i = choose_voice(&self.voices, channel, key);
        self.counter += 1;
        let v = &mut self.voices[i];
        let fresh = !v.meta.active;
        if fresh {
            v.phase1 = 0.0;
            v.phase2 = 0.0;
            v.filter.reset();
            v.amp = Envelope::new();
            v.fenv = Envelope::new();
        }
        v.meta = VoiceMeta {
            active: true,
            releasing: false,
            level: v.amp.level(),
            channel: channel & 15,
            key,
            note_down: true,
            pedal_held: false,
            age: self.counter,
        };
        v.base_hz = 440.0 * ((key as f32 - 69.0) / 12.0).exp2();
        v.velocity = velocity as f32 / 127.0;
        // What its channel was set to before the key went down.
        v.expression = self.channels.expression(channel);
        v.amp.note_on();
        v.fenv.note_on();
        Self::update_voice(&self.p, &self.channels, self.lfo, self.sample_rate, v);
    }

    fn release(v: &mut Voice) {
        v.amp.note_off();
        v.fenv.note_off();
        v.meta.releasing = true;
        v.meta.note_down = false;
        v.meta.pedal_held = false;
    }

    fn note_off(&mut self, channel: u8, key: u8) {
        let pedal = self.channels.held(channel);
        for v in &mut self.voices {
            if v.meta.active
                && v.meta.note_down
                && v.meta.channel == channel & 15
                && v.meta.key == key
            {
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

#[inline]
fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

#[inline]
fn osc(wave: Waveform, phase: f32, dt: f32) -> f32 {
    match wave {
        Waveform::Sine => (phase * std::f32::consts::TAU).sin(),
        Waveform::Saw => 2.0 * phase - 1.0 - poly_blep(phase, dt),
        Waveform::Square => {
            let naive = if phase < 0.5 { 1.0 } else { -1.0 };
            naive + poly_blep(phase, dt) - poly_blep((phase + 0.5).fract(), dt)
        }
        Waveform::Triangle => 4.0 * (phase - 0.5).abs() - 1.0,
    }
}

impl Instrument for Synth {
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
                        v.amp.kill();
                        v.fenv.kill();
                        v.meta.active = false;
                    }
                }
                123 => self.all_notes_off(),
                _ => {
                    if let Some(ch) = self.channels.control(channel, controller, value) {
                        for v in &mut self.voices {
                            let lifted = self.channels.pedal_of(ch, v.meta.channel);
                            if v.meta.active && v.meta.pedal_held && lifted {
                                Self::release(v);
                            }
                        }
                    }
                }
            },
            MidiMessage::ChannelPressure { channel, value } => {
                self.channels.set_pressure(channel, value);
            }
            MidiMessage::ProgramChange { .. } | MidiMessage::PolyPressure { .. } => {}
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let frames = l.len().min(r.len());
        let mut done = 0;
        while done < frames {
            if self.until_control == 0 {
                self.lfo =
                    (self.lfo + CONTROL_PERIOD as f32 * VIBRATO_HZ / self.sample_rate).fract();
                for v in self.voices.iter_mut().filter(|v| v.meta.active) {
                    Self::update_voice(&self.p, &self.channels, self.lfo, self.sample_rate, v);
                }
                self.until_control = CONTROL_PERIOD;
            }
            let n = (frames - done).min(self.until_control);
            for v in self.voices.iter_mut().filter(|v| v.meta.active) {
                for i in done..done + n {
                    let a = v.amp.tick(&self.amp_c);
                    v.fenv.tick(&self.fenv_c);
                    if v.amp.is_idle() {
                        v.meta.active = false;
                        break;
                    }
                    let mut s = osc(self.p.osc1, v.phase1, v.dt1);
                    if self.p.osc2_level > 0.0 {
                        s += self.p.osc2_level * osc(self.p.osc2, v.phase2, v.dt2);
                    }
                    v.phase1 = (v.phase1 + v.dt1).fract();
                    v.phase2 = (v.phase2 + v.dt2).fract();
                    let s = v.filter.tick(s) * a;
                    l[i] += s * v.gain_l;
                    r[i] += s * v.gain_r;
                }
                v.meta.level = v.amp.level();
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
