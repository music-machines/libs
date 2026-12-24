//! What the keyboard instruments share: which voice a key gets, the sustain
//! pedal and the controllers.

use mm_midi::MidiMessage;

use crate::voices::{choose_voice, ChannelState, HasMeta, VoiceMeta};

impl HasMeta for VoiceMeta {
    fn meta(&self) -> &VoiceMeta {
        self
    }
}

/// What a message asks of voice `i`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Change {
    /// A key went down; `fresh` if the voice was silent.
    Start { key: u8, velocity: f32, fresh: bool },
    /// The key (and the pedal) let go.
    Release,
    /// Stop at once.
    Kill,
}

/// The keys of an instrument with a fixed number of voices. Allocates only when
/// built.
pub(crate) struct Keys {
    pub(crate) metas: Vec<VoiceMeta>,
    pub(crate) channels: ChannelState,
    pub(crate) bend_range: f32,
    counter: u64,
}

impl Keys {
    pub(crate) fn new(voices: usize) -> Self {
        Self {
            metas: vec![VoiceMeta::idle(); voices],
            channels: ChannelState::default(),
            bend_range: 2.0,
            counter: 0,
        }
    }

    fn release(m: &mut VoiceMeta) {
        m.releasing = true;
        m.note_down = false;
        m.pedal_held = false;
    }

    pub(crate) fn release_all(&mut self, mut change: impl FnMut(usize, Change)) {
        for (i, m) in self.metas.iter_mut().enumerate() {
            if m.active && !m.releasing {
                Self::release(m);
                change(i, Change::Release);
            }
        }
    }

    pub(crate) fn event(&mut self, msg: MidiMessage, mut change: impl FnMut(usize, Change)) {
        match msg {
            MidiMessage::NoteOn {
                channel,
                key,
                velocity,
            } if velocity > 0 => {
                let channel = channel & 15;
                let i = choose_voice(&self.metas, channel, key);
                self.counter += 1;
                let fresh = !self.metas[i].active;
                self.metas[i] = VoiceMeta {
                    active: true,
                    releasing: false,
                    level: self.metas[i].level,
                    channel,
                    key,
                    note_down: true,
                    pedal_held: false,
                    age: self.counter,
                };
                change(
                    i,
                    Change::Start {
                        key,
                        velocity: f32::from(velocity) / 127.0,
                        fresh,
                    },
                );
            }
            MidiMessage::NoteOn { channel, key, .. }
            | MidiMessage::NoteOff { channel, key, .. } => {
                let pedal = self.channels.sustain[(channel & 15) as usize];
                for (i, m) in self.metas.iter_mut().enumerate() {
                    if m.active && m.note_down && m.channel == channel & 15 && m.key == key {
                        if pedal {
                            m.note_down = false;
                            m.pedal_held = true;
                        } else {
                            Self::release(m);
                            change(i, Change::Release);
                        }
                    }
                }
            }
            MidiMessage::PitchBend { channel, value } => {
                self.channels.set_bend(channel, value, self.bend_range);
            }
            MidiMessage::ControlChange {
                channel,
                controller,
                value,
            } => match controller {
                120 => {
                    for (i, m) in self.metas.iter_mut().enumerate() {
                        m.active = false;
                        change(i, Change::Kill);
                    }
                }
                123 => self.release_all(change),
                _ => {
                    if let Some(ch) = self.channels.control(channel, controller, value) {
                        for (i, m) in self.metas.iter_mut().enumerate() {
                            if m.active && m.pedal_held && m.channel == ch & 15 {
                                Self::release(m);
                                change(i, Change::Release);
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

    pub(crate) fn active(&self) -> usize {
        self.metas.iter().filter(|m| m.active).count()
    }
}

/// The frequency of `key` bent by `semitones`.
pub(crate) fn hz(key: u8, semitones: f32) -> f32 {
    440.0 * ((f32::from(key) - 69.0 + semitones) / 12.0).exp2()
}

/// A gentle overdrive that leaves quiet signals as they are. `amount` is 0 to 1.
#[inline]
pub(crate) fn drive(x: f32, amount: f32) -> f32 {
    if amount <= 0.0 {
        return x;
    }
    let g = 1.0 + amount * 9.0;
    (x * g).tanh() / g.sqrt()
}
