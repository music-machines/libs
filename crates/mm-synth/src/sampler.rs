use std::sync::Arc;

use mm_core::{AudioClip, SampleSource, VoiceFeed, VoiceRead};
use mm_midi::{Instrument, MidiMessage};

use crate::env::{AdsrParams, EnvCoefs, Envelope};
use crate::native::{Mode, Svf, SvfCoefs};
use crate::voices::{
    choose_voice, pan_gains, ChannelState, HasMeta, NoteExpression, VoiceMeta, PRESSURE_LIFT,
    PRESSURE_OCTAVES, TIMBRE_OCTAVES, VIBRATO_HZ,
};

/// Frames between pitch updates.
const CONTROL_PERIOD: usize = 32;

/// Frames of a streamed sample read at a time past its head.
const BLOCK: usize = 256;

/// Seconds a voice takes to fade when its exclusive class is struck again.
const CHOKE: f32 = 0.005;

/// What a zone's filter lets through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneFilterKind {
    LowPass,
    HighPass,
    BandPass,
}

/// A 12 dB filter of each voice of a zone, with its own envelope.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneFilter {
    pub kind: ZoneFilterKind,
    pub cutoff_hz: f32,
    /// 0 (flat) to 1 (close to oscillating).
    pub resonance: f32,
    /// How far the cutoff follows the key: 0 not at all, 1 as far as the pitch.
    /// It is `cutoff_hz` on the root key.
    pub key_track: f32,
    /// Octaves the cutoff drops from the hardest hit to none.
    pub velocity_octaves: f32,
    /// Octaves the envelope opens the filter at its peak; negative closes it.
    pub env_octaves: f32,
    pub env: AdsrParams,
}

/// A sine that starts with each note of a zone.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ZoneLfo {
    pub rate_hz: f32,
    /// How far the pitch swings each way.
    pub pitch_cents: f32,
    /// How far the filter's cutoff swings each way.
    pub filter_octaves: f32,
    /// How deep the level dips, 0 to 1.
    pub tremolo: f32,
    /// Seconds over which the swing grows from nothing.
    pub fade_in: f32,
}

/// The rest of a sample whose start alone is in [`Zone::sample`].
#[derive(Clone)]
pub struct Tail {
    /// All of the sample, the head included.
    pub source: Arc<dyn SampleSource>,
    /// What the sampler's [`VoiceFeed`] calls this audio.
    pub stream: usize,
}

/// A sample mapped to a range of keys and velocities.
#[derive(Clone)]
pub struct Zone {
    /// The sample, or its first frames if there is a [`Zone::tail`].
    pub sample: Arc<AudioClip>,
    /// Where the rest of a long sample is read from.
    pub tail: Option<Tail>,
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
    /// Frames before the loop's end that fade into the frames before its start,
    /// so that the wrap is not heard. Limited by the loop's own length and by
    /// how much of the sample lies before it.
    pub crossfade: usize,
    pub filter: Option<ZoneFilter>,
    pub lfo: Option<ZoneLfo>,
    /// Instead of the sampler's [`SamplerParams::amp`].
    pub amp: Option<AdsrParams>,
    /// A note of a zone with a number here cuts off the sounding notes of the
    /// zones with the same number, as a closing hi-hat does. 0 is none.
    pub exclusive: u8,
    /// Play to the end whatever happens to the key (drums).
    pub one_shot: bool,
    /// Zones that match the same note and have a number here take turns, in
    /// the order of their numbers. 0 is no round robin.
    pub round_robin: u8,
}

impl Zone {
    /// A zone covering the whole keyboard and velocity range.
    pub fn new(sample: Arc<AudioClip>, root_key: u8) -> Self {
        Self {
            sample,
            tail: None,
            root_key,
            key_lo: 0,
            key_hi: 127,
            vel_lo: 1,
            vel_hi: 127,
            tune_cents: 0.0,
            gain: 1.0,
            pan: 0.0,
            loop_range: None,
            crossfade: 0,
            filter: None,
            lfo: None,
            amp: None,
            exclusive: 0,
            one_shot: false,
            round_robin: 0,
        }
    }

    /// Keep only `head` in memory and read the rest from `source`, which holds
    /// the whole sample at the head's rate. A source that reads a
    /// `StreamCache` is kept filled by whoever watches the sampler's
    /// [`VoiceFeed`], where this audio is called `stream`.
    pub fn streamed(mut self, source: Arc<dyn SampleSource>, stream: usize) -> Self {
        self.tail = Some(Tail { source, stream });
        self
    }

    /// Frames in the whole sample.
    fn frames(&self) -> usize {
        let head = self.sample.l.len().min(self.sample.r.len());
        match &self.tail {
            Some(t) => t.source.frames() as usize,
            None => head,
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

    /// The loop that is played, if any, and the frames of it that crossfade.
    fn looped(&self, len: usize) -> Option<(usize, usize, usize)> {
        // A one-shot plays through once, so its loop points are ignored.
        let (start, end) = self
            .loop_range
            .filter(|&(start, end)| !self.one_shot && end > start && end <= len)?;
        Some((start, end, self.crossfade.min(start).min(end - start)))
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
    /// MPE, with this bend range on the member channels. Each note then follows
    /// its own channel's bend, its pressure makes it louder and its zone's
    /// filter, if it has one, brighter, and CC 74 opens or closes that filter.
    pub mpe: Option<f32>,
}

impl Default for SamplerParams {
    fn default() -> Self {
        Self {
            voices: 16,
            amp: AdsrParams::new(0.002, 0.0, 1.0, 0.15),
            gain: 0.5,
            bend_range: 2.0,
            mpe: None,
        }
    }
}

/// The part of a streamed sample that was read last.
struct Block {
    start: usize,
    len: usize,
    l: [f32; BLOCK],
    r: [f32; BLOCK],
}

impl Block {
    fn boxed() -> Box<Self> {
        Box::new(Self {
            start: 0,
            len: 0,
            l: [0.0; BLOCK],
            r: [0.0; BLOCK],
        })
    }

    /// The frame at `i`, which is inside the sample.
    fn at(&mut self, z: &Zone, i: usize) -> (f32, f32) {
        let s = &*z.sample;
        if let (Some(&l), Some(&r)) = (s.l.get(i), s.r.get(i)) {
            return (l, r);
        }
        let Some(tail) = &z.tail else {
            return (0.0, 0.0);
        };
        if i < self.start || i >= self.start + self.len {
            self.start = i;
            self.len = BLOCK;
            tail.source.read(i as u64, &mut self.l, &mut self.r);
        }
        (self.l[i - self.start], self.r[i - self.start])
    }
}

struct Voice {
    meta: VoiceMeta,
    /// Followed while the key is down, then kept for the release.
    expression: NoteExpression,
    zone: usize,
    env: Envelope,
    pos: f64,
    base_step: f64,
    step: f64,
    velocity: f32,
    gain_l: f32,
    gain_r: f32,
    env_c: EnvCoefs,
    filter_env: Envelope,
    filter_env_c: EnvCoefs,
    filter: SvfCoefs,
    filter_l: Svf,
    filter_r: Svf,
    lfo_phase: f32,
    /// Seconds since the note began, in control periods.
    age: f32,
}

impl HasMeta for Voice {
    fn meta(&self) -> &VoiceMeta {
        &self.meta
    }
}

/// Plays audio zones, pitched by key with linear interpolation.
///
/// The first zone whose key and velocity ranges match starts the note, so put
/// more specific zones first. If that zone takes part in round robin, the note
/// goes to each matching round-robin zone in turn, counted per key. Zones are fixed when the sampler is built (swap
/// in a new one through the graph to change them), and playing never allocates.
/// Supports pitch bend, CC 7, CC 10, CC 64 sustain, CC 120 and CC 123, and
/// the same voice stealing as [`crate::Synth`].
pub struct Sampler {
    p: SamplerParams,
    zones: Vec<Zone>,
    sample_rate: f64,
    env_c: EnvCoefs,
    choke_c: EnvCoefs,
    voices: Vec<Voice>,
    channels: ChannelState,
    /// Phase of the vibrato, 0 to 1.
    lfo: f32,
    until_control: usize,
    counter: u64,
    /// Round-robin notes started on each key.
    turns: [u32; 128],
    block: Box<Block>,
    /// The frames a crossfade reads beside those in `block`.
    fade_block: Box<Block>,
    feed: Option<Arc<VoiceFeed>>,
}

impl Sampler {
    pub fn new(zones: Vec<Zone>, params: SamplerParams, sample_rate: u32) -> Self {
        let env_c = EnvCoefs::new(params.amp, sample_rate as f32);
        let channels = ChannelState {
            mpe: params.mpe,
            ..ChannelState::default()
        };
        let choke = AdsrParams {
            release: CHOKE,
            ..params.amp
        };
        let voices = (0..params.voices.max(1))
            .map(|_| Voice {
                meta: VoiceMeta::idle(),
                expression: NoteExpression::NONE,
                zone: 0,
                env: Envelope::new(),
                pos: 0.0,
                base_step: 1.0,
                step: 1.0,
                velocity: 0.0,
                gain_l: 0.0,
                gain_r: 0.0,
                env_c,
                filter_env: Envelope::new(),
                filter_env_c: env_c,
                filter: SvfCoefs::new(20_000.0, 0.0, sample_rate as f32),
                filter_l: Svf::default(),
                filter_r: Svf::default(),
                lfo_phase: 0.0,
                age: 0.0,
            })
            .collect();
        Self {
            env_c,
            choke_c: EnvCoefs::new(choke, sample_rate as f32),
            p: params,
            zones,
            sample_rate: sample_rate as f64,
            voices,
            channels,
            lfo: 0.0,
            until_control: 0,
            counter: 0,
            turns: [0; 128],
            block: Block::boxed(),
            fade_block: Block::boxed(),
            feed: None,
        }
    }

    /// Report where the voices of streamed zones are reading.
    pub fn with_feed(mut self, feed: Arc<VoiceFeed>) -> Self {
        self.feed = Some(feed);
        self
    }

    /// The zone to play a note with, taking turns if it is one of a round robin.
    fn pick(&mut self, key: u8, velocity: u8) -> Option<usize> {
        let first = self.zones.iter().position(|z| z.matches(key, velocity))?;
        if self.zones[first].round_robin == 0 {
            return Some(first);
        }
        let turns = || {
            self.zones
                .iter()
                .enumerate()
                .filter(|(_, z)| z.round_robin > 0 && z.matches(key, velocity))
                .map(|(i, z)| (z.round_robin, i))
        };
        let turn = &mut self.turns[usize::from(key.min(127))];
        let rank = *turn as usize % turns().count();
        *turn = turn.wrapping_add(1);
        // The zone with `rank` others before it.
        turns()
            .find(|a| turns().filter(|b| b < a).count() == rank)
            .map(|(_, i)| i)
    }

    /// Tell the disk reader where voice `i` is.
    fn report(feed: &Option<Arc<VoiceFeed>>, zones: &[Zone], i: usize, v: &Voice) {
        let Some(feed) = feed else {
            return;
        };
        let z = &zones[v.zone];
        match &z.tail {
            Some(tail) if v.meta.active => feed.set(
                i,
                VoiceRead {
                    stream: tail.stream,
                    at: v.pos as u64,
                    step: v.step as f32,
                    loop_range: z.looped(z.frames()).map(|(a, b, _)| (a as u64, b as u64)),
                    crossfade: z.looped(z.frames()).map_or(0, |(_, _, fade)| fade as u64),
                },
            ),
            _ => feed.clear(i),
        }
    }

    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.meta.active).count()
    }

    /// Bring a voice's pitch, level and filter up to date.
    fn update_voice(
        ch: &ChannelState,
        vibrato: f32,
        p: &SamplerParams,
        zone: &Zone,
        v: &mut Voice,
        sample_rate: f32,
    ) {
        let lfo = zone.lfo.unwrap_or_default();
        let grown = if lfo.fade_in > 0.0 {
            (v.age / lfo.fade_in).min(1.0)
        } else {
            1.0
        };
        let swing = (v.lfo_phase * std::f32::consts::TAU).sin() * grown;
        if v.meta.note_down || v.meta.pedal_held {
            v.expression = ch.expression(v.meta.channel);
        }
        let x = v.expression;
        let semitones =
            ch.pitch(v.meta.channel, vibrato) + x.bend + lfo.pitch_cents * swing / 100.0;
        v.step = v.base_step * (f64::from(semitones) / 12.0).exp2();
        let (pl, pr) = pan_gains((zone.pan + ch.position(v.meta.channel)).clamp(-1.0, 1.0));
        // Tremolo only ever takes level away.
        let dip = 1.0 - lfo.tremolo.clamp(0.0, 1.0) * (0.5 * grown - 0.5 * swing);
        let g = v.velocity
            * p.gain
            * zone.gain
            * ch.level(v.meta.channel)
            * std::f32::consts::SQRT_2
            * dip
            * (1.0 + PRESSURE_LIFT * x.pressure);
        v.gain_l = g * pl;
        v.gain_r = g * pr;
        if let Some(f) = zone.filter {
            let octaves = f.key_track * (f32::from(v.meta.key) - f32::from(zone.root_key)) / 12.0
                + f.velocity_octaves * (v.velocity - 1.0)
                + f.env_octaves * v.filter_env.level()
                + lfo.filter_octaves * swing
                + PRESSURE_OCTAVES * x.pressure
                + TIMBRE_OCTAVES * x.timbre;
            v.filter = SvfCoefs::new(f.cutoff_hz * octaves.exp2(), f.resonance, sample_rate);
        }
    }

    fn note_on(&mut self, channel: u8, key: u8, velocity: u8) {
        let Some(zi) = self.pick(key, velocity) else {
            return;
        };
        let exclusive = self.zones[zi].exclusive;
        if exclusive > 0 {
            for v in &mut self.voices {
                if v.meta.active && self.zones[v.zone].exclusive == exclusive {
                    v.env_c = self.choke_c;
                    Self::release(v);
                }
            }
        }
        let i = choose_voice(&self.voices, channel, key);
        self.counter += 1;
        let z = &self.zones[zi];
        let v = &mut self.voices[i];
        let rate = self.sample_rate as f32;
        if !v.meta.active {
            v.env = Envelope::new();
            v.filter_env = Envelope::new();
            v.filter_l = Svf::default();
            v.filter_r = Svf::default();
        }
        v.env_c = z.amp.map_or(self.env_c, |amp| EnvCoefs::new(amp, rate));
        if let Some(f) = z.filter {
            v.filter_env_c = EnvCoefs::new(f.env, rate);
            v.filter_env.note_on();
        }
        v.lfo_phase = 0.0;
        v.age = 0.0;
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
        // What its channel was set to before the key went down.
        v.expression = self.channels.expression(channel);
        Self::update_voice(&self.channels, self.lfo, &self.p, z, v, rate);
        Self::report(&self.feed, &self.zones, i, v);
    }

    fn release(v: &mut Voice) {
        v.env.note_off();
        v.filter_env.note_off();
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
                    for (i, v) in self.voices.iter_mut().enumerate() {
                        v.env.kill();
                        v.meta.active = false;
                        Self::report(&self.feed, &self.zones, i, v);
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
                self.lfo = (self.lfo
                    + CONTROL_PERIOD as f32 * VIBRATO_HZ / self.sample_rate as f32)
                    .fract();
                let rate = self.sample_rate as f32;
                let period = CONTROL_PERIOD as f32 / rate;
                for v in self.voices.iter_mut().filter(|v| v.meta.active) {
                    let zone = &self.zones[v.zone];
                    if let Some(lfo) = zone.lfo {
                        v.lfo_phase = (v.lfo_phase + lfo.rate_hz * period).fract();
                        v.age += period;
                    }
                    Self::update_voice(&self.channels, self.lfo, &self.p, zone, v, rate);
                }
                self.until_control = CONTROL_PERIOD;
            }
            let n = (frames - done).min(self.until_control);
            let (block, fade_block) = (&mut *self.block, &mut *self.fade_block);
            for (index, v) in self.voices.iter_mut().enumerate() {
                if !v.meta.active {
                    continue;
                }
                let z = &self.zones[v.zone];
                let len = z.frames();
                // The blocks hold another voice's audio.
                block.len = 0;
                fade_block.len = 0;
                let looped = z.looped(len);
                for i in done..done + n {
                    let a = v.env.tick(&v.env_c);
                    if v.env.is_idle() {
                        v.meta.active = false;
                        break;
                    }
                    if z.filter.is_some() {
                        v.filter_env.tick(&v.filter_env_c);
                    }
                    if let Some((ls, le, _)) = looped {
                        if v.pos >= le as f64 {
                            v.pos = ls as f64 + (v.pos - ls as f64) % (le - ls) as f64;
                        }
                    }
                    let p = v.pos as usize;
                    // The sample after `p`, which at the loop end is the loop start.
                    let q = match looped {
                        Some((ls, le, _)) if p + 1 >= le => ls,
                        _ => p + 1,
                    };
                    if p >= len || q >= len {
                        v.meta.active = false;
                        v.env.kill();
                        break;
                    }
                    let f = (v.pos - p as f64) as f32;
                    let (pl, pr) = block.at(z, p);
                    let (ql, qr) = block.at(z, q);
                    let mut sl = pl + (ql - pl) * f;
                    let mut sr = pr + (qr - pr) * f;
                    if let Some((ls, le, fade)) = looped {
                        if p + fade >= le {
                            // One loop earlier, so that at the end this is
                            // what the wrap goes on to.
                            let back = p - (le - ls);
                            let (pl, pr) = fade_block.at(z, back);
                            let (ql, qr) = fade_block.at(z, back + 1);
                            let t = (v.pos - (le - fade) as f64) as f32 / fade as f32;
                            sl += (pl + (ql - pl) * f - sl) * t;
                            sr += (pr + (qr - pr) * f - sr) * t;
                        }
                    }
                    if let Some(filter) = z.filter {
                        let mode = match filter.kind {
                            ZoneFilterKind::LowPass => Mode::Low,
                            ZoneFilterKind::HighPass => Mode::High,
                            ZoneFilterKind::BandPass => Mode::Band,
                        };
                        sl = v.filter_l.tick(&v.filter, mode, sl);
                        sr = v.filter_r.tick(&v.filter, mode, sr);
                    }
                    l[i] += sl * v.gain_l * a;
                    r[i] += sr * v.gain_r * a;
                    v.pos += v.step;
                }
                v.meta.level = v.env.level();
                Self::report(&self.feed, &self.zones, index, v);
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
