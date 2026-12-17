//! Band-limited sample rate conversion (rubato's FFT resampler).

use anyhow::{Context, Result};
use mm_core::AudioClip;
use rubato::audioadapter::{Adapter, AdapterMut};
use rubato::audioadapter_buffers::owned::InterleavedOwned;
use rubato::{Fft, FixedSync, Indexing, Resampler};

use crate::{Cancelled, Progress};

/// Convert `clip` to `target` Hz. The result has `round(frames * target / rate)`
/// frames with no leading delay, so clip positions stay put.
pub fn resample(clip: &AudioClip, target: u32) -> Result<AudioClip> {
    resample_with(clip, target, &mut |_| true)
}

/// Like [`resample`], telling `progress` how far it has got after each block,
/// and stopping with [`Cancelled`] if it says to.
pub fn resample_with(clip: &AudioClip, target: u32, progress: &mut Progress) -> Result<AudioClip> {
    if target == clip.sample_rate || clip.l.is_empty() {
        return Ok(AudioClip {
            sample_rate: target,
            ..clip.clone()
        });
    }
    let frames = clip.frames();
    let mut out = AudioClip {
        sample_rate: target,
        l: Vec::new(),
        r: Vec::new(),
    };
    let mut collect = |l: &[f32], r: &[f32]| {
        out.l.extend_from_slice(l);
        out.r.extend_from_slice(r);
        Ok(())
    };
    let mut converter = Converter::new(clip.sample_rate, target)?;
    let block = converter.block();
    let mut at = 0;
    for (l, r) in clip.l.chunks(block).zip(clip.r.chunks(block)) {
        converter.push(l, r, &mut collect)?;
        at += l.len();
        if at < frames && !progress(at as f32 / frames as f32) {
            return Err(Cancelled.into());
        }
    }
    converter.finish(&mut collect)?;
    if !progress(1.0) {
        return Err(Cancelled.into());
    }
    Ok(out)
}

/// Takes converted audio as it is ready, one stereo run at a time.
pub(crate) type Out<'a> = dyn FnMut(&[f32], &[f32]) -> Result<()> + 'a;

/// [`resample`] for audio that arrives in pieces: push it in any lengths, then
/// finish. The output is the same whatever the pieces, and memory does not
/// grow with the length.
pub(crate) struct Converter {
    /// `None` when the rate stays as it is.
    fft: Option<Fft<f32>>,
    ratio: f64,
    input: InterleavedOwned<f32>,
    output: InterleavedOwned<f32>,
    /// Frames waiting in `input`.
    held: usize,
    /// Frames pushed so far.
    taken: u64,
    /// Frames the resampler has made, its leading delay included.
    made: u64,
    /// Frames handed on.
    given: u64,
    l: Vec<f32>,
    r: Vec<f32>,
}

impl Converter {
    pub(crate) fn new(from: u32, to: u32) -> Result<Self> {
        let fft = if from == to {
            None
        } else {
            let (from, to) = (from as usize, to as usize);
            Some(
                Fft::<f32>::new(from, to, block_size(from, to), 2, FixedSync::Both)
                    .with_context(|| format!("cannot resample {from} Hz to {to} Hz"))?,
            )
        };
        let (block, most) = fft
            .as_ref()
            .map_or((0, 0), |f| (f.input_frames_next(), f.output_frames_max()));
        Ok(Self {
            ratio: fft.as_ref().map_or(1.0, |f| f.resample_ratio()),
            fft,
            input: InterleavedOwned::new(0.0, 2, block),
            output: InterleavedOwned::new(0.0, 2, most),
            held: 0,
            taken: 0,
            made: 0,
            given: 0,
            l: Vec::new(),
            r: Vec::new(),
        })
    }

    fn block(&self) -> usize {
        self.fft
            .as_ref()
            .map_or(16 * 1024, |f| f.input_frames_next())
    }

    pub(crate) fn push(&mut self, l: &[f32], r: &[f32], out: &mut Out) -> Result<()> {
        self.taken += l.len() as u64;
        if self.fft.is_none() {
            return out(l, r);
        }
        let block = self.block();
        for (&l, &r) in l.iter().zip(r) {
            // A full block waits for one more frame: the last block, full or
            // not, is processed as the end of the input.
            if self.held == block {
                self.step(None, u64::MAX, out)?;
            }
            self.input.write_sample(0, self.held, &l);
            self.input.write_sample(1, self.held, &r);
            self.held += 1;
        }
        Ok(())
    }

    fn step(&mut self, partial: Option<usize>, limit: u64, out: &mut Out) -> Result<()> {
        let fft = self.fft.as_mut().expect("only called when converting");
        let delay = fft.output_delay() as u64;
        let at = Indexing {
            input_offset: 0,
            output_offset: 0,
            active_channels_mask: None,
            partial_len: partial,
        };
        let (_, made) = fft
            .process_into_buffer(&self.input, &mut self.output, Some(&at))
            .context("resampling failed")?;
        self.held = 0;
        let skip = delay.saturating_sub(self.made).min(made as u64) as usize;
        self.made += made as u64;
        let n = ((made - skip) as u64).min(limit.saturating_sub(self.given)) as usize;
        self.l.clear();
        self.r.clear();
        for i in skip..skip + n {
            self.l.push(self.output.read_sample(0, i).unwrap_or(0.0));
            self.r.push(self.output.read_sample(1, i).unwrap_or(0.0));
        }
        self.given += n as u64;
        out(&self.l, &self.r)
    }

    /// Hand on the rest: the result has `round(frames * to / from)` frames.
    pub(crate) fn finish(mut self, out: &mut Out) -> Result<()> {
        let Some(fft) = &self.fft else { return Ok(()) };
        if self.taken == 0 {
            return Ok(());
        }
        let delay = fft.output_delay() as u64;
        let wanted = (self.taken as f64 * self.ratio).round() as u64;
        let produced = (self.ratio * self.taken as f64).ceil() as u64;
        let limit = wanted.min(produced);
        self.step(Some(self.held), limit, out)?;
        // Then silence until the delayed tail is out.
        while self.made < produced + delay {
            self.step(Some(0), limit, out)?;
        }
        let pad = vec![0.0; wanted.saturating_sub(self.given) as usize];
        out(&pad, &pad)
    }
}

/// A block of about 1024 input frames that rubato will use as an even-sized FFT.
/// With an odd size it centres its filter half an input sample away from the
/// delay it then trims, which shifts the whole result (rubato 5.1).
fn block_size(from: usize, to: usize) -> usize {
    let (mut a, mut b) = (from, to);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    // The smallest input block that maps to a whole number of output frames.
    let smallest = from / a.max(1);
    smallest * 1024usize.div_ceil(smallest.max(1)).next_multiple_of(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, freq: f32, secs: f32) -> AudioClip {
        let l: Vec<f32> = (0..(rate as f32 * secs) as usize)
            .map(|i| (i as f32 / rate as f32 * freq * std::f32::consts::TAU).sin() * 0.5)
            .collect();
        AudioClip {
            sample_rate: rate,
            r: l.iter().map(|v| -v).collect(),
            l,
        }
    }

    /// RMS ignoring the edges, where any finite filter rings.
    fn rms(x: &[f32]) -> f32 {
        let mid = &x[x.len() / 10..x.len() * 9 / 10];
        (mid.iter().map(|v| v * v).sum::<f32>() / mid.len() as f32).sqrt()
    }

    #[test]
    fn matches_the_ideal_tone_with_no_delay() {
        for (from, to) in [
            (22_050, 48_000),
            (44_100, 48_000),
            (48_000, 44_100),
            (96_000, 44_100),
            (48_000, 96_000),
            (8_000, 48_000),
        ] {
            let out = resample(&tone(from, 1000.0, 1.0), to).unwrap();
            let ideal = tone(to, 1000.0, 1.0);
            assert_eq!(out.frames(), to as usize);
            let error: Vec<f32> = out.l.iter().zip(&ideal.l).map(|(a, b)| a - b).collect();
            assert!(rms(&error) < 0.002, "{from} -> {to}: {}", rms(&error));
            assert!((rms(&out.r) - rms(&ideal.r)).abs() < 0.002);
        }
    }

    #[test]
    fn removes_content_above_the_new_nyquist_instead_of_aliasing_it() {
        let out = resample(&tone(48_000, 15_000.0, 1.0), 22_050).unwrap();
        assert!(rms(&out.l) < 0.005, "got {}", rms(&out.l));
    }

    #[test]
    fn progress_climbs_to_the_end_and_cancelling_stops_it() {
        let clip = tone(48_000, 440.0, 2.0);
        let mut seen = Vec::new();
        let out = resample_with(&clip, 44_100, &mut |f| {
            seen.push(f);
            true
        })
        .unwrap();
        assert_eq!(out, resample(&clip, 44_100).unwrap());
        assert!(seen.len() > 10 && seen.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(seen.last(), Some(&1.0));
        let mut calls = 0;
        let error = resample_with(&clip, 44_100, &mut |_| {
            calls += 1;
            calls < 3
        })
        .unwrap_err();
        assert!(error.is::<Cancelled>() && calls == 3, "{error}");
    }

    #[test]
    fn the_pieces_it_arrives_in_make_no_difference() {
        let clip = tone(44_100, 440.0, 0.7);
        let whole = resample(&clip, 48_000).unwrap();
        for piece in [1, 977, 1152, 40_000] {
            let (mut l, mut r) = (Vec::new(), Vec::new());
            let mut collect = |a: &[f32], b: &[f32]| {
                l.extend_from_slice(a);
                r.extend_from_slice(b);
                Ok(())
            };
            let mut c = Converter::new(44_100, 48_000).unwrap();
            for (a, b) in clip.l.chunks(piece).zip(clip.r.chunks(piece)) {
                c.push(a, b, &mut collect).unwrap();
            }
            c.finish(&mut collect).unwrap();
            assert!(l == whole.l && r == whole.r, "pieces of {piece}");
        }
    }

    #[test]
    fn same_rate_is_identity_and_tiny_clips_work() {
        let clip = tone(48_000, 440.0, 0.01);
        assert_eq!(resample(&clip, 48_000).unwrap(), clip);
        let tiny = AudioClip {
            sample_rate: 48_000,
            l: vec![0.1; 3],
            r: vec![0.1; 3],
        };
        assert_eq!(resample(&tiny, 96_000).unwrap().frames(), 6);
    }
}
