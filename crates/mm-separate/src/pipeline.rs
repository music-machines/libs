//! Chunking and overlap-add, following how Demucs applies a model (`apply.py`).

use anyhow::{bail, Result};
use mm_core::AudioClip;

use crate::{CancelToken, Cancelled, Separator, StereoChunk};

#[derive(Clone, Debug)]
pub struct Options {
    /// Fraction of each chunk shared with the next, in `0.0..1.0`. Demucs uses 0.25.
    pub overlap: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self { overlap: 0.25 }
    }
}

/// Triangular blend weights over a chunk: rising to the middle, then falling, scaled so the
/// peak is 1 (Demucs `transition_power = 1`).
pub fn chunk_weights(len: usize) -> Vec<f32> {
    let up = len / 2;
    let mut w: Vec<f32> = (1..=up).map(|i| i as f32).collect();
    w.extend((1..=len - up).rev().map(|i| i as f32));
    let max = w.iter().copied().fold(0.0, f32::max);
    w.iter_mut().for_each(|v| *v /= max);
    w
}

/// Separate `clip` into one clip per stem, in `model.info().stems` order.
///
/// `clip` must already be at the model's sample rate. `progress` is called after every chunk with a
/// value rising to `1.0`. If `cancel` is set, returns an error that downcasts to [`Cancelled`]
/// before starting the next chunk. The whole result is held in memory.
pub fn separate(
    model: &mut dyn Separator,
    clip: &AudioClip,
    options: &Options,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(f32),
) -> Result<Vec<AudioClip>> {
    let info = model.info().clone();
    if clip.sample_rate != info.sample_rate {
        bail!(
            "the model runs at {} Hz but the clip is {} Hz; resample first",
            info.sample_rate,
            clip.sample_rate
        );
    }
    if !(0.0..1.0).contains(&options.overlap) {
        bail!("overlap must be in 0.0..1.0");
    }
    let n = clip.frames();
    let stems = info.stems.len();
    if n == 0 {
        return Ok(vec![clip.clone(); stems]
            .into_iter()
            .map(empty_like)
            .collect());
    }

    let norm = info.external_normalization.then(|| Normalization::of(clip));
    let (l, r) = match &norm {
        Some(nm) => (nm.apply(&clip.l), nm.apply(&clip.r)),
        None => (clip.l.clone(), clip.r.clone()),
    };

    let seg = info.segment_frames;
    let stride = ((seg as f32 * (1.0 - options.overlap)) as usize).max(1);
    let weights = chunk_weights(seg);
    let starts: Vec<usize> = (0..n).step_by(stride).collect();

    let mut acc_l = vec![vec![0.0f32; n]; stems];
    let mut acc_r = vec![vec![0.0f32; n]; stems];
    let mut acc_w = vec![0.0f32; n];
    let mut input = StereoChunk::silent(seg);
    let mut outs: Vec<StereoChunk> = (0..stems).map(|_| StereoChunk::silent(seg)).collect();

    for (i, &start) in starts.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(Cancelled.into());
        }
        let len = seg.min(n - start);
        // A short last chunk is widened to a full one around its centre, using real audio from
        // before it and silence past the end; only its own part of the output is kept.
        let window_start = if len == seg {
            start as isize
        } else {
            start as isize + (len / 2) as isize - (seg / 2) as isize
        };
        fill(&mut input, &l, &r, window_start);
        model.separate_chunk(&input, &mut outs)?;
        let offset = (start as isize - window_start) as usize;
        for k in 0..len {
            let w = weights[k];
            acc_w[start + k] += w;
            for s in 0..stems {
                acc_l[s][start + k] += w * outs[s].l[offset + k];
                acc_r[s][start + k] += w * outs[s].r[offset + k];
            }
        }
        progress((i + 1) as f32 / starts.len() as f32);
    }

    let mut result = Vec::with_capacity(stems);
    for s in 0..stems {
        let mut sl: Vec<f32> = acc_l[s].iter().zip(&acc_w).map(|(a, w)| a / w).collect();
        let mut sr: Vec<f32> = acc_r[s].iter().zip(&acc_w).map(|(a, w)| a / w).collect();
        if let Some(nm) = &norm {
            nm.undo(&mut sl);
            nm.undo(&mut sr);
        }
        result.push(AudioClip {
            sample_rate: info.sample_rate,
            l: sl,
            r: sr,
        });
    }
    Ok(result)
}

fn empty_like(c: AudioClip) -> AudioClip {
    AudioClip {
        sample_rate: c.sample_rate,
        l: Vec::new(),
        r: Vec::new(),
    }
}

/// Copy `seg` frames starting at `start` (which may be negative or run past the end) into
/// `chunk`, using silence outside the audio.
fn fill(chunk: &mut StereoChunk, l: &[f32], r: &[f32], start: isize) {
    for (dst, src) in [(&mut chunk.l, l), (&mut chunk.r, r)] {
        for (k, d) in dst.iter_mut().enumerate() {
            let i = start + k as isize;
            *d = if i >= 0 && (i as usize) < src.len() {
                src[i as usize]
            } else {
                0.0
            };
        }
    }
}

/// Centre and scale a track by its mono mix: `(x - mean) / (1e-5 + std)`, std unbiased.
struct Normalization {
    mean: f32,
    scale: f32,
}

impl Normalization {
    fn of(clip: &AudioClip) -> Self {
        let n = clip.frames();
        let mono = |i: usize| (clip.l[i] as f64 + clip.r[i] as f64) * 0.5;
        let mean = (0..n).map(mono).sum::<f64>() / n as f64;
        let var = if n > 1 {
            (0..n).map(|i| (mono(i) - mean).powi(2)).sum::<f64>() / (n - 1) as f64
        } else {
            0.0
        };
        Self {
            mean: mean as f32,
            scale: 1e-5 + var.sqrt() as f32,
        }
    }

    fn apply(&self, x: &[f32]) -> Vec<f32> {
        x.iter().map(|v| (v - self.mean) / self.scale).collect()
    }

    fn undo(&self, x: &mut [f32]) {
        x.iter_mut().for_each(|v| *v = *v * self.scale + self.mean);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModelInfo;

    /// Splits the input into two stems: 0.25x and 0.75x. A pure per-sample map, so overlap-add must
    /// reconstruct exactly the same split no matter how chunks overlap.
    struct Split {
        info: ModelInfo,
        calls: usize,
    }

    impl Split {
        fn new(seg: usize, norm: bool) -> Self {
            Self {
                info: ModelInfo {
                    stems: vec!["a".into(), "b".into()],
                    sample_rate: 1000,
                    segment_frames: seg,
                    external_normalization: norm,
                },
                calls: 0,
            }
        }
    }

    impl Separator for Split {
        fn info(&self) -> &ModelInfo {
            &self.info
        }

        fn separate_chunk(&mut self, c: &StereoChunk, out: &mut [StereoChunk]) -> Result<()> {
            assert_eq!(c.l.len(), self.info.segment_frames);
            self.calls += 1;
            for (k, g) in [0.25f32, 0.75].into_iter().enumerate() {
                out[k].l.iter_mut().zip(&c.l).for_each(|(o, i)| *o = g * i);
                out[k].r.iter_mut().zip(&c.r).for_each(|(o, i)| *o = g * i);
            }
            Ok(())
        }
    }

    fn clip(n: usize) -> AudioClip {
        AudioClip {
            sample_rate: 1000,
            l: (0..n)
                .map(|i| ((i * 37 % 101) as f32 - 50.0) / 50.0)
                .collect(),
            r: (0..n)
                .map(|i| ((i * 53 % 97) as f32 - 48.0) / 48.0)
                .collect(),
        }
    }

    fn run(seg: usize, n: usize, overlap: f32, norm: bool) -> (Vec<AudioClip>, AudioClip, usize) {
        let mut m = Split::new(seg, norm);
        let c = clip(n);
        let out = separate(
            &mut m,
            &c,
            &Options { overlap },
            &CancelToken::new(),
            &mut |_| {},
        )
        .unwrap();
        (out, c, m.calls)
    }

    #[test]
    fn reconstructs_for_awkward_lengths_and_overlaps() {
        for &(seg, n, overlap) in &[
            (100, 1000, 0.25),
            (100, 1001, 0.25),
            (100, 99, 0.25),
            (100, 100, 0.25),
            (100, 7, 0.5),
            (64, 1234, 0.0),
            (64, 1234, 0.9),
        ] {
            let (out, c, _) = run(seg, n, overlap, false);
            assert_eq!(out.len(), 2);
            for i in 0..n {
                for (s, g) in [0.25f32, 0.75].into_iter().enumerate() {
                    assert!(
                        (out[s].l[i] - g * c.l[i]).abs() < 1e-5,
                        "{seg} {n} {overlap} l[{i}]"
                    );
                    assert!(
                        (out[s].r[i] - g * c.r[i]).abs() < 1e-5,
                        "{seg} {n} {overlap} r[{i}]"
                    );
                }
            }
        }
    }

    #[test]
    fn normalization_is_undone() {
        let (out, c, _) = run(100, 777, 0.25, true);
        let n = c.l.len();
        let mean = (0..n).map(|i| (c.l[i] + c.r[i]) as f64 * 0.5).sum::<f64>() / n as f64;
        let mean = mean as f32;
        for i in 0..n {
            // The stems scale the normalised track, then the mean is added back.
            let expect = 0.25 * (c.l[i] - mean) + mean;
            assert!((out[0].l[i] - expect).abs() < 1e-4, "{i}");
        }
    }

    #[test]
    fn chunk_count_follows_the_stride() {
        // stride = 75, so starts 0, 75, ... below 1000 -> 14 chunks.
        let (_, _, calls) = run(100, 1000, 0.25, false);
        assert_eq!(calls, 14);
    }

    #[test]
    fn weights_are_triangular_with_unit_peak() {
        let w = chunk_weights(8);
        assert_eq!(w.len(), 8);
        assert_eq!(w, vec![0.25, 0.5, 0.75, 1.0, 1.0, 0.75, 0.5, 0.25]);
    }

    #[test]
    fn progress_is_monotone_and_ends_at_one() {
        let mut m = Split::new(100, false);
        let mut seen = Vec::new();
        separate(
            &mut m,
            &clip(1000),
            &Options::default(),
            &CancelToken::new(),
            &mut |p| seen.push(p),
        )
        .unwrap();
        assert!(seen.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(*seen.last().unwrap(), 1.0);
    }

    #[test]
    fn cancel_stops_within_one_chunk() {
        let mut m = Split::new(100, false);
        let token = CancelToken::new();
        let t2 = token.clone();
        let mut chunks = 0;
        let err = separate(
            &mut m,
            &clip(1000),
            &Options::default(),
            &token,
            &mut |_| {
                chunks += 1;
                if chunks == 3 {
                    t2.cancel();
                }
            },
        )
        .unwrap_err();
        assert!(err.downcast_ref::<Cancelled>().is_some());
        assert_eq!(m.calls, 3);
    }

    #[test]
    fn rejects_wrong_sample_rate() {
        let mut m = Split::new(100, false);
        let mut c = clip(300);
        c.sample_rate = 44100;
        assert!(separate(
            &mut m,
            &c,
            &Options::default(),
            &CancelToken::new(),
            &mut |_| {}
        )
        .is_err());
    }
}
