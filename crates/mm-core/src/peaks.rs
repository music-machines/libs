//! Min/max waveform summaries at several resolutions, so drawing any range at
//! any zoom reads a bounded amount of data.

/// Frames per bucket at the finest level.
pub const BASE_BUCKET: usize = 256;
/// Each level's buckets cover this many of the previous level's.
const FACTOR: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MinMax {
    pub min: f32,
    pub max: f32,
}

impl MinMax {
    const EMPTY: MinMax = MinMax {
        min: f32::INFINITY,
        max: f32::NEG_INFINITY,
    };

    fn add(self, other: MinMax) -> MinMax {
        MinMax {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    fn or_zero(self) -> MinMax {
        if self.min <= self.max {
            self
        } else {
            MinMax { min: 0.0, max: 0.0 }
        }
    }
}

/// The summary pyramid of one channel.
#[derive(Clone, Debug)]
pub struct Peaks {
    frames: usize,
    levels: Vec<Vec<MinMax>>,
}

impl Peaks {
    pub fn build(samples: &[f32]) -> Self {
        let mut builder = PeaksBuilder::default();
        builder.push(samples);
        builder.finish()
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Summarize frames `start..end` into `buckets` equal slices. Each result
    /// covers at least its own slice: edges widen to the stored bucket
    /// boundaries, so a peak is never missed. Slices outside the audio are zero.
    /// Zoomed in past [`BASE_BUCKET`] frames per slice, neighbours repeat; draw
    /// from the samples themselves for that.
    pub fn query(&self, start: usize, end: usize, buckets: usize) -> Vec<MinMax> {
        let span = end.saturating_sub(start);
        if buckets == 0 {
            return Vec::new();
        }
        let per_slice = span as f64 / buckets as f64;
        // The coarsest level whose buckets still fit inside one slice.
        let mut level = 0;
        let mut size = BASE_BUCKET;
        while level + 1 < self.levels.len() && (size * FACTOR) as f64 <= per_slice {
            level += 1;
            size *= FACTOR;
        }
        let data = &self.levels[level];
        (0..buckets)
            .map(|i| {
                let a = start.saturating_add((i as f64 * per_slice) as usize);
                let b = start.saturating_add(((i + 1) as f64 * per_slice).ceil() as usize);
                let b = b.max(a.saturating_add(1)).min(self.frames);
                if a >= b {
                    return MinMax { min: 0.0, max: 0.0 };
                }
                data[a / size..=(b - 1) / size]
                    .iter()
                    .fold(MinMax::EMPTY, |m, &x| m.add(x))
                    .or_zero()
            })
            .collect()
    }
}

/// Builds [`Peaks`] from audio that arrives in pieces, so it need not all be
/// in memory.
#[derive(Clone, Debug, Default)]
pub struct PeaksBuilder {
    base: Vec<MinMax>,
    frames: usize,
}

impl PeaksBuilder {
    /// Add the samples that follow those pushed so far.
    pub fn push(&mut self, samples: &[f32]) {
        for &s in samples {
            let one = MinMax { min: s, max: s };
            match self.base.last_mut() {
                Some(last) if !self.frames.is_multiple_of(BASE_BUCKET) => *last = last.add(one),
                _ => self.base.push(MinMax::EMPTY.add(one)),
            }
            self.frames += 1;
        }
    }

    pub fn finish(self) -> Peaks {
        let mut levels = vec![self.base];
        while levels.last().is_some_and(|l| l.len() > 1) {
            let next = levels[levels.len() - 1]
                .chunks(FACTOR)
                .map(|c| c.iter().fold(MinMax::EMPTY, |m, &b| m.add(b)))
                .collect();
            levels.push(next);
        }
        Peaks {
            frames: self.frames,
            levels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_spike_is_visible_at_every_zoom() {
        let mut s = vec![0.0; 1_000_000];
        s[777_777] = 0.9;
        s[3] = -0.7;
        let p = Peaks::build(&s);
        for buckets in [1, 7, 100, 3000] {
            let q = p.query(0, s.len(), buckets);
            assert_eq!(q.len(), buckets);
            assert_eq!(q.iter().map(|m| m.max).fold(0.0, f32::max), 0.9);
            assert_eq!(q.iter().map(|m| m.min).fold(0.0, f32::min), -0.7);
        }
    }

    #[test]
    fn a_range_far_past_the_audio_is_silence() {
        let p = Peaks::build(&vec![0.5; 1000]);
        for (start, end) in [(usize::MAX, usize::MAX), (usize::MAX - 1, usize::MAX)] {
            assert_eq!(
                p.query(start, end, 100),
                vec![MinMax { min: 0.0, max: 0.0 }; 100]
            );
        }
        assert_eq!(p.query(0, usize::MAX, 100).len(), 100);
    }

    #[test]
    fn every_slice_covers_its_own_samples() {
        let s: Vec<f32> = (0..100_000)
            .map(|i| ((i * 37) % 101) as f32 / 101.0 - 0.5)
            .collect();
        let p = Peaks::build(&s);
        let (start, end, n) = (1234, 98_765, 333);
        let step = (end - start) as f64 / n as f64;
        for (i, m) in p.query(start, end, n).iter().enumerate() {
            let a = start + (i as f64 * step) as usize;
            let b = start + ((i + 1) as f64 * step) as usize;
            for &x in &s[a..b] {
                assert!(m.min <= x && x <= m.max, "slice {i}");
            }
        }
    }

    #[test]
    fn empty_audio_and_ranges_past_the_end_are_silent() {
        let zero = MinMax { min: 0.0, max: 0.0 };
        assert_eq!(Peaks::build(&[]).query(0, 100, 2), vec![zero; 2]);
        assert_eq!(Peaks::build(&[0.5; 10]).query(500, 600, 3), vec![zero; 3]);
        assert!(Peaks::build(&[0.5; 10]).query(0, 10, 0).is_empty());
    }

    #[test]
    fn building_in_pieces_is_building_at_once() {
        let audio: Vec<f32> = (0..5_000).map(|i| (i as f32 * 0.37).sin()).collect();
        let mut builder = PeaksBuilder::default();
        for piece in audio.chunks(123) {
            builder.push(piece);
        }
        let (pieces, whole) = (builder.finish(), Peaks::build(&audio));
        assert_eq!(pieces.frames(), whole.frames());
        for buckets in [1, 7, 100] {
            assert_eq!(
                pieces.query(10, 4_990, buckets),
                whole.query(10, 4_990, buckets)
            );
        }
    }
}
