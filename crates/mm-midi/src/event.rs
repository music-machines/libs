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
    /// Aftertouch for the whole channel.
    ChannelPressure {
        channel: u8,
        value: u8,
    },
    /// Aftertouch for one held key.
    PolyPressure {
        channel: u8,
        key: u8,
        value: u8,
    },
}

impl MidiMessage {
    pub fn channel(&self) -> u8 {
        match *self {
            Self::NoteOn { channel, .. }
            | Self::NoteOff { channel, .. }
            | Self::ControlChange { channel, .. }
            | Self::ProgramChange { channel, .. }
            | Self::PitchBend { channel, .. }
            | Self::ChannelPressure { channel, .. }
            | Self::PolyPressure { channel, .. } => channel,
        }
    }

    /// Decode one complete message as a device or Web MIDI delivers it: a
    /// status byte and its data bytes. A note-on with velocity 0 comes out as
    /// a note-off. Returns `None` for what this type cannot hold (system and
    /// sysex messages) and for truncated or malformed input,
    /// including running status.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (&status, data) = bytes.split_first()?;
        let channel = status & 0x0f;
        let byte = |i: usize| data.get(i).copied().filter(|b| *b < 0x80);
        let msg = match status & 0xf0 {
            0x80 => Self::NoteOff {
                channel,
                key: byte(0)?,
                velocity: byte(1)?,
            },
            0x90 => Self::NoteOn {
                channel,
                key: byte(0)?,
                velocity: byte(1)?,
            },
            0xa0 => Self::PolyPressure {
                channel,
                key: byte(0)?,
                value: byte(1)?,
            },
            0xb0 => Self::ControlChange {
                channel,
                controller: byte(0)?,
                value: byte(1)?,
            },
            0xc0 => Self::ProgramChange {
                channel,
                program: byte(0)?,
            },
            0xd0 => Self::ChannelPressure {
                channel,
                value: byte(0)?,
            },
            0xe0 => Self::PitchBend {
                channel,
                value: (i16::from(byte(1)?) << 7 | i16::from(byte(0)?)) - 8192,
            },
            _ => return None,
        };
        Some(msg.normalized())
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

#[cfg(test)]
mod tests {
    use super::MidiMessage::{self, *};

    #[test]
    fn decodes_channel_messages() {
        let d = MidiMessage::from_bytes;
        assert_eq!(
            d(&[0x91, 60, 100]),
            Some(NoteOn {
                channel: 1,
                key: 60,
                velocity: 100
            })
        );
        let off = Some(NoteOff {
            channel: 0,
            key: 60,
            velocity: 0,
        });
        assert_eq!(d(&[0x90, 60, 0]), off);
        assert_eq!(d(&[0x80, 60, 0]), off);
        assert_eq!(
            d(&[0xb2, 64, 127]),
            Some(ControlChange {
                channel: 2,
                controller: 64,
                value: 127
            })
        );
        assert_eq!(
            d(&[0xc0, 5]),
            Some(ProgramChange {
                channel: 0,
                program: 5
            })
        );
        for (lsb, msb, value) in [(0, 0, -8192), (0, 64, 0), (127, 127, 8191)] {
            assert_eq!(d(&[0xe0, lsb, msb]), Some(PitchBend { channel: 0, value }));
        }
        assert_eq!(
            d(&[0xd3, 90]),
            Some(ChannelPressure {
                channel: 3,
                value: 90
            })
        );
        assert_eq!(
            d(&[0xa1, 60, 40]),
            Some(PolyPressure {
                channel: 1,
                key: 60,
                value: 40
            })
        );
    }

    #[test]
    fn refuses_what_it_cannot_hold() {
        for bytes in [
            &[][..],
            &[60, 100],
            &[0x90, 60],
            &[0x90, 200, 1],
            &[0xa0, 60],
            &[0xd0, 200],
            &[0xf8],
            &[0xf0, 1, 0xf7],
        ] {
            assert_eq!(MidiMessage::from_bytes(bytes), None, "{bytes:?}");
        }
    }
}
