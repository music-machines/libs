//! The audio types the other crates share. No dependencies, builds anywhere.

mod feed;
mod peaks;

pub use feed::{VoiceFeed, VoiceRead};
pub use peaks::{MinMax, Peaks, PeaksBuilder, BASE_BUCKET};

/// Random access to stereo audio, read by the playback nodes on the audio thread.
///
/// Implementations may hold everything in memory, or only part of it (a stream
/// or a cache). `read` runs on the audio thread, so it must not allocate, lock
/// or block.
pub trait SampleSource: Send + Sync {
    /// Length in sample frames.
    fn frames(&self) -> u64;

    /// Fill `l` and `r` (equal lengths) with the frames starting at `start`.
    /// Anything past the end, or not available yet, must be written as silence.
    fn read(&self, start: u64, l: &mut [f32], r: &mut [f32]);
}

/// Planar stereo audio. Mono sources are duplicated to both channels, and
/// sources with more than two channels keep only the first two.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioClip {
    pub sample_rate: u32,
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl AudioClip {
    pub fn frames(&self) -> usize {
        self.l.len()
    }

    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }
}

impl SampleSource for AudioClip {
    fn frames(&self) -> u64 {
        self.l.len() as u64
    }

    fn read(&self, start: u64, l: &mut [f32], r: &mut [f32]) {
        copy_or_silence(&self.l, start, l);
        copy_or_silence(&self.r, start, r);
    }
}

fn copy_or_silence(src: &[f32], start: u64, out: &mut [f32]) {
    let from = usize::try_from(start).map_or(src.len(), |s| s.min(src.len()));
    let n = out.len().min(src.len() - from);
    out[..n].copy_from_slice(&src[from..from + n]);
    out[n..].fill(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reading_past_the_end_gives_silence() {
        let clip = AudioClip {
            sample_rate: 48_000,
            l: vec![1.0, 2.0, 3.0],
            r: vec![4.0, 5.0, 6.0],
        };
        let (mut l, mut r) = ([9.0; 4], [9.0; 4]);
        clip.read(2, &mut l, &mut r);
        assert_eq!((l, r), ([3.0, 0.0, 0.0, 0.0], [6.0, 0.0, 0.0, 0.0]));
        clip.read(u64::MAX, &mut l, &mut r);
        assert_eq!((l, r), ([0.0; 4], [0.0; 4]));
    }
}
