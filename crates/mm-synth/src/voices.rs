//! Voice bookkeeping shared by the synth and the sampler.

/// What voice allocation needs to know about a voice.
#[derive(Clone, Copy, Debug)]
pub struct VoiceMeta {
    pub active: bool,
    pub releasing: bool,
    /// Envelope level, for choosing the quietest voice to steal.
    pub level: f32,
    pub channel: u8,
    pub key: u8,
    /// The key is still held down.
    pub note_down: bool,
    /// Released while the sustain pedal was down; ends when the pedal lifts.
    pub pedal_held: bool,
    /// Increases with each note started, so smaller = older.
    pub age: u64,
}

impl VoiceMeta {
    pub const fn idle() -> Self {
        Self {
            active: false,
            releasing: false,
            level: 0.0,
            channel: 0,
            key: 0,
            note_down: false,
            pedal_held: false,
            age: 0,
        }
    }
}

pub trait HasMeta {
    fn meta(&self) -> &VoiceMeta;
}

/// The voice to use for a new note: the same note again, else an idle voice,
/// else the quietest releasing voice, else the oldest. Never allocates.
pub fn choose_voice<V: HasMeta>(voices: &[V], channel: u8, key: u8) -> usize {
    let mut best: Option<(u8, f32, u64, usize)> = None; // class, level, age, index
    for (i, v) in voices.iter().enumerate() {
        let m = v.meta();
        let class = if m.active && m.channel == channel && m.key == key {
            return i;
        } else if !m.active {
            0
        } else if m.releasing {
            1
        } else {
            2
        };
        let cand = (class, m.level, m.age, i);
        let better = match best {
            None => true,
            Some(b) => {
                // Lower class first; within a class, quietest (releasing) or oldest.
                if cand.0 != b.0 {
                    cand.0 < b.0
                } else if cand.0 == 1 {
                    cand.1 < b.1
                } else {
                    cand.2 < b.2
                }
            }
        };
        if better {
            best = Some(cand);
        }
    }
    best.map_or(0, |b| b.3)
}

/// Vibrato of the built-in instruments at full mod wheel, either way.
pub const VIBRATO_SEMITONES: f32 = 0.5;
/// Vibrato cycles per second.
pub const VIBRATO_HZ: f32 = 5.5;

/// How far full pressure opens a filter under MPE, in octaves.
pub const PRESSURE_OCTAVES: f32 = 2.0;
/// How much louder full pressure makes a note, as a share of its level.
pub const PRESSURE_LIFT: f32 = 0.5;
/// How far CC 74 at either end moves a filter, in octaves.
pub const TIMBRE_OCTAVES: f32 = 3.0;
/// The channel an MPE controller speaks to every note on.
pub const MPE_MASTER: u8 = 0;

/// What one note of an MPE controller is doing, beyond its key and velocity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoteExpression {
    /// Semitones from the key, on top of the master channel's bend.
    pub bend: f32,
    /// 0 to 1.
    pub pressure: f32,
    /// The third axis (CC 74), -1 to 1 around its middle.
    pub timbre: f32,
}

impl NoteExpression {
    pub const NONE: Self = Self {
        bend: 0.0,
        pressure: 0.0,
        timbre: 0.0,
    };
}

/// Controller state per MIDI channel.
#[derive(Clone, Debug)]
pub struct ChannelState {
    /// Linear gain from CC 7.
    pub volume: [f32; 16],
    /// -1 (left) to 1 (right), from CC 10.
    pub pan: [f32; 16],
    /// Pitch bend in semitones.
    pub bend: [f32; 16],
    pub sustain: [bool; 16],
    /// Vibrato depth from the mod wheel, 0 to 1.
    pub modulation: [f32; 16],
    /// Channel pressure, 0 to 1.
    pub pressure: [f32; 16],
    /// CC 74, -1 to 1.
    pub timbre: [f32; 16],
    /// MPE: the pitch bend range of the member channels (2 to 16), either way,
    /// in semitones. With it, channel 1's pedal, wheels and bend act on every
    /// note and each other channel carries one note's expression. `None` is
    /// ordinary MIDI, where pressure and CC 74 are not heard.
    pub mpe: Option<f32>,
}

impl Default for ChannelState {
    fn default() -> Self {
        Self {
            volume: [1.0; 16],
            pan: [0.0; 16],
            bend: [0.0; 16],
            sustain: [false; 16],
            modulation: [0.0; 16],
            pressure: [0.0; 16],
            timbre: [0.0; 16],
            mpe: None,
        }
    }
}

impl ChannelState {
    /// Apply CC 1 (mod wheel), 7 (volume), 10 (pan) and 64 (sustain). Returns `Some(channel)`
    /// when the sustain pedal was lifted.
    pub fn control(&mut self, channel: u8, controller: u8, value: u8) -> Option<u8> {
        let ch = (channel & 15) as usize;
        match controller {
            1 => self.modulation[ch] = value.min(127) as f32 / 127.0,
            7 => self.volume[ch] = value as f32 / 127.0,
            10 => self.pan[ch] = ((value as f32 - 64.0) / 63.0).clamp(-1.0, 1.0),
            74 => self.timbre[ch] = ((value as f32 - 64.0) / 63.0).clamp(-1.0, 1.0),
            64 => {
                let down = value >= 64;
                let was = std::mem::replace(&mut self.sustain[ch], down);
                if was && !down {
                    return Some(channel);
                }
            }
            _ => {}
        }
        None
    }

    /// Whether `channel` is one note's own, under MPE.
    pub fn is_member(&self, channel: u8) -> bool {
        self.mpe.is_some() && channel & 15 != MPE_MASTER
    }

    /// What the note on `channel` is doing. Nothing, without MPE or for a note
    /// on the master channel but its pressure and timbre.
    pub fn expression(&self, channel: u8) -> NoteExpression {
        if self.mpe.is_none() {
            return NoteExpression::NONE;
        }
        let c = (channel & 15) as usize;
        NoteExpression {
            bend: if self.is_member(channel) {
                self.bend[c]
            } else {
                0.0
            },
            pressure: self.pressure[c],
            timbre: self.timbre[c],
        }
    }

    /// The channel whose bend and wheels move every note of `channel`.
    fn common(&self, channel: u8) -> usize {
        if self.mpe.is_some() {
            MPE_MASTER as usize
        } else {
            (channel & 15) as usize
        }
    }

    /// How far a channel's voices are from their keys, in semitones: the bend
    /// plus the mod wheel's vibrato at `lfo`, a phase from 0 to 1. Under MPE
    /// this is the master channel's share; add the note's own bend.
    pub fn pitch(&self, channel: u8, lfo: f32) -> f32 {
        let c = self.common(channel);
        // Untouched without the wheel, so the sine can't disturb a plain note.
        if self.modulation[c] == 0.0 {
            return self.bend[c];
        }
        self.bend[c] + self.modulation[c] * VIBRATO_SEMITONES * (lfo * std::f32::consts::TAU).sin()
    }

    /// The volume of a channel's notes.
    pub fn level(&self, channel: u8) -> f32 {
        self.volume[self.common(channel)]
    }

    /// The pan of a channel's notes.
    pub fn position(&self, channel: u8) -> f32 {
        self.pan[self.common(channel)]
    }

    /// Whether the sustain pedal holds `channel`'s notes.
    pub fn held(&self, channel: u8) -> bool {
        self.sustain[self.common(channel)]
    }

    /// Whether lifting the pedal of `pedal` lets go of notes on `channel`.
    pub fn pedal_of(&self, pedal: u8, channel: u8) -> bool {
        self.common(channel) == (pedal & 15) as usize
    }

    pub fn set_pressure(&mut self, channel: u8, value: u8) {
        self.pressure[(channel & 15) as usize] = value.min(127) as f32 / 127.0;
    }

    pub fn set_bend(&mut self, channel: u8, value: i16, range_semitones: f32) {
        let range = match self.mpe {
            Some(member) if self.is_member(channel) => member,
            _ => range_semitones,
        };
        self.bend[(channel & 15) as usize] = value as f32 / 8192.0 * range;
    }
}

/// Left and right gains for an equal-power pan position.
#[inline]
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    (a.cos(), a.sin())
}
