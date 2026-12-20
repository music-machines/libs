//! Synchronisation messages: MIDI clock and MIDI timecode (MTC).
//!
//! MIDI clock counts 24 ticks to the quarter note, with start, stop, continue
//! and song position: it carries the tempo and the place in the song. MTC
//! carries a time of day as hours, minutes, seconds and frames, either whole
//! in one full-frame message or a quarter frame at a time.

use std::collections::VecDeque;

/// Clock ticks in a quarter note.
pub const CLOCKS_PER_QUARTER: u64 = 24;
/// Clock ticks in one unit of song position, a sixteenth note.
pub const CLOCKS_PER_SIXTEENTH: u64 = 6;

/// How many timecode frames there are to a second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameRate {
    Fps24,
    #[default]
    Fps25,
    /// 29.97 frames a second, counted as 30 with two numbers left out of every
    /// minute but each tenth, so that the reading keeps to the clock.
    Fps2997Drop,
    Fps30,
}

impl FrameRate {
    /// The rate's code in an MTC message.
    pub fn code(self) -> u8 {
        match self {
            Self::Fps24 => 0,
            Self::Fps25 => 1,
            Self::Fps2997Drop => 2,
            Self::Fps30 => 3,
        }
    }

    pub fn from_code(code: u8) -> Self {
        match code & 3 {
            0 => Self::Fps24,
            1 => Self::Fps25,
            2 => Self::Fps2997Drop,
            _ => Self::Fps30,
        }
    }

    /// Frame numbers in a second of timecode.
    pub fn count(self) -> u64 {
        match self {
            Self::Fps24 => 24,
            Self::Fps25 => 25,
            Self::Fps2997Drop | Self::Fps30 => 30,
        }
    }

    /// Frames that pass in a second of real time.
    pub fn per_second(self) -> f64 {
        match self {
            Self::Fps2997Drop => 30_000.0 / 1001.0,
            other => other.count() as f64,
        }
    }
}

/// Real frames in ten minutes of drop-frame timecode, and in one of the nine
/// minutes of each ten that drop.
const DROP_TEN_MINUTES: u64 = 10 * 60 * 30 - 9 * 2;
const DROP_MINUTE: u64 = 60 * 30 - 2;

/// A timecode reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timecode {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
    pub rate: FrameRate,
}

impl Timecode {
    /// The reading of the `n`th frame after midnight, wrapping after a day.
    pub fn from_frame_number(n: u64, rate: FrameRate) -> Self {
        let mut n = n;
        if rate == FrameRate::Fps2997Drop {
            let day = DROP_TEN_MINUTES * 6 * 24;
            n %= day;
            // Put back the numbers that were left out before this frame.
            let tens = n / DROP_TEN_MINUTES;
            let rest = n % DROP_TEN_MINUTES;
            let minutes = rest.saturating_sub(2) / DROP_MINUTE;
            n += 18 * tens + 2 * minutes;
        }
        let fps = rate.count();
        let seconds = n / fps;
        Self {
            hours: (seconds / 3600 % 24) as u8,
            minutes: (seconds / 60 % 60) as u8,
            seconds: (seconds % 60) as u8,
            frames: (n % fps) as u8,
            rate,
        }
    }

    /// Which frame after midnight this is.
    pub fn frame_number(&self) -> u64 {
        let minutes = u64::from(self.hours) * 60 + u64::from(self.minutes);
        let n =
            (minutes * 60 + u64::from(self.seconds)) * self.rate.count() + u64::from(self.frames);
        if self.rate == FrameRate::Fps2997Drop {
            n.saturating_sub(2 * (minutes - minutes / 10))
        } else {
            n
        }
    }

    /// The reading `secs` of real time after midnight.
    pub fn from_seconds(secs: f64, rate: FrameRate) -> Self {
        // A frame boundary that rounding left a hair short still counts.
        let n = (secs.max(0.0) * rate.per_second() + 1e-6).floor();
        Self::from_frame_number(n as u64, rate)
    }

    pub fn to_seconds(&self) -> f64 {
        self.frame_number() as f64 / self.rate.per_second()
    }

    /// The data bytes of the eight quarter-frame messages that spell this
    /// reading, in the order they are sent.
    pub fn quarter_frames(&self) -> [u8; 8] {
        let hours = self.hours | (self.rate.code() << 5);
        let fields = [self.frames, self.seconds, self.minutes, hours];
        std::array::from_fn(|i| {
            let value = fields[i / 2];
            let nibble = if i % 2 == 0 { value & 0x0f } else { value >> 4 };
            (i as u8) << 4 | nibble
        })
    }

    fn valid(self) -> Option<Self> {
        (self.hours < 24
            && self.minutes < 60
            && self.seconds < 60
            && u64::from(self.frames) < self.rate.count())
        .then_some(self)
    }
}

/// Puts quarter-frame messages back together while time runs forward.
#[derive(Clone, Debug, Default)]
pub struct QuarterFrames {
    nibbles: [u8; 8],
    /// The piece expected next.
    next: u8,
}

impl QuarterFrames {
    /// Take one message's data byte. With the eighth piece of a set, returns
    /// the time it is now: two frames after the reading the set spells, which
    /// is when its first piece was sent.
    pub fn push(&mut self, data: u8) -> Option<Timecode> {
        let piece = (data >> 4) & 7;
        if piece != self.next {
            self.next = 0;
            if piece != 0 {
                return None;
            }
        }
        self.nibbles[usize::from(piece)] = data & 0x0f;
        self.next = (piece + 1) % 8;
        if piece != 7 {
            return None;
        }
        let field = |i: usize| self.nibbles[2 * i] | (self.nibbles[2 * i + 1] << 4);
        let hours = field(3);
        let read = Timecode {
            frames: field(0),
            seconds: field(1),
            minutes: field(2),
            hours: hours & 0x1f,
            rate: FrameRate::from_code(hours >> 5),
        }
        .valid()?;
        Some(Timecode::from_frame_number(
            read.frame_number() + 2,
            read.rate,
        ))
    }
}

/// A message that keeps two machines together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMessage {
    /// One 24th of a quarter note has passed.
    Clock,
    /// Play from the beginning.
    Start,
    /// Play from where the song is.
    Continue,
    Stop,
    /// Where the song is, in sixteenth notes from the start.
    SongPosition(u16),
    /// The data byte of an MTC quarter-frame message.
    QuarterFrame(u8),
    /// An MTC full-frame message: where the timecode has been moved to.
    FullFrame(Timecode),
}

impl SyncMessage {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(match *bytes {
            [0xf8] => Self::Clock,
            [0xfa] => Self::Start,
            [0xfb] => Self::Continue,
            [0xfc] => Self::Stop,
            [0xf1, data] if data < 0x80 => Self::QuarterFrame(data),
            [0xf2, low, high] if low < 0x80 && high < 0x80 => {
                Self::SongPosition(u16::from(high) << 7 | u16::from(low))
            }
            [0xf0, 0x7f, _, 0x01, 0x01, hours, minutes, seconds, frames, 0xf7] => Self::FullFrame(
                Timecode {
                    hours: hours & 0x1f,
                    minutes,
                    seconds,
                    frames,
                    rate: FrameRate::from_code(hours >> 5),
                }
                .valid()?,
            ),
            _ => return None,
        })
    }

    pub fn to_bytes(self) -> Vec<u8> {
        match self {
            Self::Clock => vec![0xf8],
            Self::Start => vec![0xfa],
            Self::Continue => vec![0xfb],
            Self::Stop => vec![0xfc],
            Self::QuarterFrame(data) => vec![0xf1, data & 0x7f],
            Self::SongPosition(p) => vec![0xf2, (p & 0x7f) as u8, (p >> 7 & 0x7f) as u8],
            Self::FullFrame(t) => vec![
                0xf0,
                0x7f,
                0x7f,
                0x01,
                0x01,
                t.hours | (t.rate.code() << 5),
                t.minutes,
                t.seconds,
                t.frames,
                0xf7,
            ],
        }
    }
}

/// Clock ticks the tempo is measured over: two quarter notes.
const WINDOW: usize = 48;
/// A silence this long, in seconds, starts the measurement again.
const GAP: f64 = 0.5;

/// Measures the tempo of incoming clock ticks.
#[derive(Clone, Debug, Default)]
pub struct ClockTempo {
    at: VecDeque<f64>,
}

impl ClockTempo {
    /// A tick arrived at `at` seconds. Returns the tempo in beats a minute once
    /// a quarter note of them has been heard.
    pub fn tick(&mut self, at: f64) -> Option<f64> {
        if self.at.back().is_some_and(|&last| at - last > GAP) {
            self.at.clear();
        }
        self.at.push_back(at);
        if self.at.len() > WINDOW + 1 {
            self.at.pop_front();
        }
        let ticks = self.at.len() - 1;
        let span = at - self.at[0];
        (ticks as u64 >= CLOCKS_PER_QUARTER && span > 0.0)
            .then(|| ticks as f64 * 60.0 / (CLOCKS_PER_QUARTER as f64 * span))
    }

    pub fn reset(&mut self) {
        self.at.clear();
    }
}
