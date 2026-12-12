//! Playing clips placed on a timeline, as a render graph node.
//!
//! Everything here is in sample frames. Apps convert their own time base (ticks,
//! seconds) before building a [`ClipPlayer`].

mod metronome;

pub use metronome::{Metronome, MetronomeHandle, TempoSegment};

use std::sync::Arc;

use mm_core::SampleSource;
use mm_graph::{Buf, Node};

/// The shape of a fade. Each rises from silence at 0 to unity at 1; a fade out
/// is the same shape played backwards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FadeCurve {
    /// Gain in proportion to time. Two of these overlapped sum to unity.
    #[default]
    Linear,
    /// A quarter sine: overlapped, the two keep the same power, so a crossfade
    /// between unrelated material does not dip.
    EqualPower,
    /// Flat at both ends, and sums to unity like [`FadeCurve::Linear`].
    SCurve,
    /// Quiet for longer, then quick.
    Slow,
    /// Quick at first, then gentle.
    Fast,
}

impl FadeCurve {
    /// Gain at `x`, the fraction of the fade from its silent end.
    #[inline]
    pub fn gain(self, x: f32) -> f32 {
        match self {
            Self::Linear => x,
            Self::EqualPower => (x * std::f32::consts::FRAC_PI_2).sin(),
            Self::SCurve => x * x * (3.0 - 2.0 * x),
            Self::Slow => x * x,
            Self::Fast => x * (2.0 - x),
        }
    }
}

/// The shapes of one clip's two fades.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FadeCurves {
    pub fade_in: FadeCurve,
    pub fade_out: FadeCurve,
}

/// Frames read from a source at a time (a stack buffer, so nothing allocates).
const CHUNK: usize = 256;

/// One stretch of a source placed on the timeline.
pub struct Clip {
    /// Timeline frame where the clip starts.
    pub start: u64,
    pub len: u64,
    /// Source frame that plays at `start`.
    pub offset: u64,
    /// Fade lengths at each end, in frames. Linear unless the player is built
    /// with [`ClipPlayer::with_curves`].
    pub fade_in: u64,
    pub fade_out: u64,
    pub source: Arc<dyn SampleSource>,
}

impl Clip {
    /// Fade gain for the frame `i` frames into the clip.
    #[inline]
    fn gain(&self, i: u64, curves: FadeCurves) -> f32 {
        let mut g = 1.0f32;
        if i < self.fade_in {
            g = curves.fade_in.gain(i as f32 / self.fade_in as f32);
        }
        let left = self.len - i; // frames remaining, including this one
        if left <= self.fade_out {
            g = g.min(curves.fade_out.gain(left as f32 / self.fade_out as f32));
        }
        g
    }
}

/// Plays placed clips according to the playhead. Overlapping clips sum.
pub struct ClipPlayer {
    clips: Vec<(Clip, FadeCurves)>,
}

impl ClipPlayer {
    /// Play `clips` with linear fades.
    pub fn new(clips: Vec<Clip>) -> Self {
        Self::with_curves(
            clips
                .into_iter()
                .map(|c| (c, FadeCurves::default()))
                .collect(),
        )
    }

    pub fn with_curves(clips: Vec<(Clip, FadeCurves)>) -> Self {
        Self { clips }
    }
}

impl Node for ClipPlayer {
    fn process(&mut self, input: &Buf, output: &mut Buf, frames: usize) {
        // Without a position there is nothing to play.
        self.process_at(0, input, output, frames);
    }

    fn process_at(&mut self, position: u64, _in: &Buf, out: &mut Buf, frames: usize) {
        out.l[..frames].fill(0.0);
        out.r[..frames].fill(0.0);
        let end = position + frames as u64;
        let (mut l, mut r) = ([0.0f32; CHUNK], [0.0f32; CHUNK]);
        for (c, curves) in &self.clips {
            let clip_end = c.start + c.len;
            if clip_end <= position || c.start >= end {
                continue;
            }
            let mut from = position.max(c.start);
            let to = end.min(clip_end);
            while from < to {
                let n = ((to - from) as usize).min(CHUNK);
                let first = from - c.start;
                c.source.read(c.offset + first, &mut l[..n], &mut r[..n]);
                let o = (from - position) as usize;
                for k in 0..n {
                    let g = c.gain(first + k as u64, *curves);
                    out.l[o + k] += l[k] * g;
                    out.r[o + k] += r[k] * g;
                }
                from += n as u64;
            }
        }
    }
}
