//! Where the voices of a sampler are reading, so another thread can keep that
//! audio in memory. The audio thread writes without locking; a disk reader
//! reads. The fields of a voice are not read together, so a reader may see a
//! mix of an old and a new note, which only costs it a wrong guess.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

#[derive(Default)]
struct Slot {
    /// The stream read plus one, or zero while the voice reads none.
    stream: AtomicUsize,
    at: AtomicU64,
    /// Source frames per output frame, as float bits.
    step: AtomicU32,
    loop_start: AtomicU64,
    crossfade: AtomicU64,
    /// Zero without a loop.
    loop_end: AtomicU64,
}

/// What one voice is reading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoiceRead {
    /// The number the instrument was given for the audio.
    pub stream: usize,
    /// The source frame it is at.
    pub at: u64,
    /// Source frames it moves by for each output frame.
    pub step: f32,
    /// The frames it goes round, if it is looping.
    pub loop_range: Option<(u64, u64)>,
    /// The frames before the loop's start that are read as well, while the
    /// voice is within as many frames of the loop's end.
    pub crossfade: u64,
}

/// One slot for each voice of an instrument.
pub struct VoiceFeed {
    slots: Box<[Slot]>,
}

impl VoiceFeed {
    pub fn new(voices: usize) -> Self {
        Self {
            slots: (0..voices).map(|_| Slot::default()).collect(),
        }
    }

    /// Say what `voice` is reading. Voices past the number given to
    /// [`VoiceFeed::new`] are ignored.
    pub fn set(&self, voice: usize, read: VoiceRead) {
        let Some(s) = self.slots.get(voice) else {
            return;
        };
        let (start, end) = read.loop_range.unwrap_or((0, 0));
        s.at.store(read.at, Relaxed);
        s.step.store(read.step.to_bits(), Relaxed);
        s.loop_start.store(start, Relaxed);
        s.loop_end.store(end, Relaxed);
        s.crossfade.store(read.crossfade, Relaxed);
        s.stream.store(read.stream + 1, Relaxed);
    }

    /// `voice` reads nothing.
    pub fn clear(&self, voice: usize) {
        if let Some(s) = self.slots.get(voice) {
            s.stream.store(0, Relaxed);
        }
    }

    /// The voices that are reading.
    pub fn reads(&self) -> impl Iterator<Item = VoiceRead> + '_ {
        self.slots.iter().filter_map(|s| {
            let stream = s.stream.load(Relaxed).checked_sub(1)?;
            let end = s.loop_end.load(Relaxed);
            Some(VoiceRead {
                stream,
                at: s.at.load(Relaxed),
                step: f32::from_bits(s.step.load(Relaxed)),
                loop_range: (end > 0).then(|| (s.loop_start.load(Relaxed), end)),
                crossfade: s.crossfade.load(Relaxed),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voices_are_reported_until_cleared() {
        let feed = VoiceFeed::new(2);
        let read = VoiceRead {
            stream: 0,
            at: 40,
            step: 1.5,
            loop_range: Some((10, 90)),
            crossfade: 8,
        };
        feed.set(1, read);
        feed.set(5, read);
        assert_eq!(feed.reads().collect::<Vec<_>>(), [read]);
        feed.clear(1);
        assert_eq!(feed.reads().count(), 0);
    }
}
