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
}

impl Default for ChannelState {
    fn default() -> Self {
        Self {
            volume: [1.0; 16],
            pan: [0.0; 16],
            bend: [0.0; 16],
            sustain: [false; 16],
            modulation: [0.0; 16],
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

    /// How far a channel's voices are from their keys, in semitones: the bend
    /// plus the mod wheel's vibrato at `lfo`, a phase from 0 to 1.
    pub fn pitch(&self, channel: u8, lfo: f32) -> f32 {
        let c = (channel & 15) as usize;
        // Untouched without the wheel, so the sine can't disturb a plain note.
        if self.modulation[c] == 0.0 {
            return self.bend[c];
        }
        self.bend[c] + self.modulation[c] * VIBRATO_SEMITONES * (lfo * std::f32::consts::TAU).sin()
    }

    pub fn set_bend(&mut self, channel: u8, value: i16, range_semitones: f32) {
        self.bend[(channel & 15) as usize] = value as f32 / 8192.0 * range_semitones;
    }
}

/// Left and right gains for an equal-power pan position.
#[inline]
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    (a.cos(), a.sin())
}
