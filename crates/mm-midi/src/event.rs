/// A MIDI channel message. Channels are 0 to 15, data bytes 0 to 127.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiMessage {
    NoteOn {
        channel: u8,
        key: u8,
        velocity: u8,
    },
    NoteOff {
        channel: u8,
        key: u8,
        velocity: u8,
    },
    ControlChange {
        channel: u8,
        controller: u8,
        value: u8,
    },
    ProgramChange {
        channel: u8,
        program: u8,
    },
    /// `value` is -8192 to 8191, 0 being centred.
    PitchBend {
        channel: u8,
        value: i16,
    },
}

impl MidiMessage {
    pub fn channel(&self) -> u8 {
        match *self {
            Self::NoteOn { channel, .. }
            | Self::NoteOff { channel, .. }
            | Self::ControlChange { channel, .. }
            | Self::ProgramChange { channel, .. }
            | Self::PitchBend { channel, .. } => channel,
        }
    }

    /// A note-on with velocity 0 means note-off in MIDI; this resolves that.
    pub fn normalized(self) -> Self {
        match self {
            Self::NoteOn {
                channel,
                key,
                velocity: 0,
            } => Self::NoteOff {
                channel,
                key,
                velocity: 0,
            },
            other => other,
        }
    }
}

/// A message at a position in ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub tick: u64,
    pub msg: MidiMessage,
}
