//! A click track that follows the playhead through tempo changes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use mm_dsp::click_sample;
use mm_graph::{Buf, Node};

/// Where a tempo starts on the timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TempoSegment {
    /// Timeline frame where this tempo begins.
    pub start_frame: f64,
    /// Beats from the start of the timeline at `start_frame`.
    pub start_beat: f64,
    pub frames_per_beat: f64,
}

/// Turns a [`Metronome`] on and off from another thread, with no locks.
#[derive(Clone, Default)]
pub struct MetronomeHandle(Arc<AtomicBool>);

impl MetronomeHandle {
    pub fn new(on: bool) -> Self {
        Self(Arc::new(AtomicBool::new(on)))
    }

    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::Relaxed);
    }

    pub fn is_on(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Source node that clicks on every beat, accenting the first of each bar.
pub struct Metronome {
    segments: Vec<TempoSegment>,
    /// (beat, beats in a bar from that beat on), rising, the first at beat 0.
    accents: Vec<(u64, u64)>,
    sample_rate: f32,
    handle: MetronomeHandle,
}

impl Metronome {
    /// `segments` must be sorted by `start_frame`, the first starting at 0.
    pub fn new(
        segments: Vec<TempoSegment>,
        beats_per_bar: u64,
        sample_rate: f32,
        handle: MetronomeHandle,
    ) -> Self {
        Self::with_accents(segments, vec![(0, beats_per_bar)], sample_rate, handle)
    }

    /// For a song whose time signature changes. Each of `accents` is a beat
    /// that begins a bar and how many beats the bars from there have; they must
    /// rise, the first at beat 0. A change of beat length needs a segment of
    /// its own in `segments`, whose `start_beat` keeps counting.
    pub fn with_accents(
        segments: Vec<TempoSegment>,
        mut accents: Vec<(u64, u64)>,
        sample_rate: f32,
        handle: MetronomeHandle,
    ) -> Self {
        for a in &mut accents {
            a.1 = a.1.max(1);
        }
        Self {
            segments,
            accents,
            sample_rate,
            handle,
        }
    }

    fn accented(&self, beat: u64) -> bool {
        let after = self.accents.partition_point(|a| a.0 <= beat);
        match after.checked_sub(1).map(|i| self.accents[i]) {
            Some((from, per_bar)) => (beat - from).is_multiple_of(per_bar),
            None => false,
        }
    }

    fn sample_at(&self, frame: f64) -> f32 {
        let Some(s) = self.segments.iter().rev().find(|s| s.start_frame <= frame) else {
            return 0.0;
        };
        // The nudge keeps a beat that lands exactly on a frame on that frame.
        let beat = s.start_beat + (frame - s.start_frame) / s.frames_per_beat + 1e-9;
        let index = beat.floor();
        let since = (beat - index) * s.frames_per_beat;
        click_sample(since, self.accented(index as u64), self.sample_rate)
    }
}

impl Node for Metronome {
    fn process(&mut self, input: &Buf, output: &mut Buf, frames: usize) {
        self.process_at(0, input, output, frames);
    }

    fn process_at(&mut self, position: u64, _in: &Buf, out: &mut Buf, frames: usize) {
        if !self.handle.is_on() {
            out.l[..frames].fill(0.0);
            out.r[..frames].fill(0.0);
            return;
        }
        for i in 0..frames {
            let s = self.sample_at((position + i as u64) as f64);
            out.l[i] = s;
            out.r[i] = s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_follow_a_change_of_bar_length() {
        let segments = vec![TempoSegment {
            start_frame: 0.0,
            start_beat: 0.0,
            frames_per_beat: 1000.0,
        }];
        let m = Metronome::with_accents(
            segments,
            vec![(0, 4), (8, 3), (14, 5)],
            48_000.0,
            MetronomeHandle::new(true),
        );
        let downbeats: Vec<u64> = (0..25).filter(|&b| m.accented(b)).collect();
        assert_eq!(downbeats, [0, 4, 8, 11, 14, 19, 24]);
    }

    #[test]
    fn one_signature_is_as_before() {
        let m = Metronome::new(Vec::new(), 3, 48_000.0, MetronomeHandle::new(true));
        let downbeats: Vec<u64> = (0..10).filter(|&b| m.accented(b)).collect();
        assert_eq!(downbeats, [0, 3, 6, 9]);
    }
}
