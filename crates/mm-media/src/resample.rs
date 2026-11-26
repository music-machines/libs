//! Band-limited sample rate conversion (rubato's FFT resampler).

use anyhow::{Context, Result};
use mm_core::AudioClip;
use rubato::audioadapter::{Adapter, AdapterMut};
use rubato::audioadapter_buffers::owned::InterleavedOwned;
use rubato::{Fft, FixedSync, Resampler};

/// Convert `clip` to `target` Hz. The result has `round(frames * target / rate)`
/// frames with no leading delay, so clip positions stay put.
pub fn resample(clip: &AudioClip, target: u32) -> Result<AudioClip> {
    if target == clip.sample_rate || clip.l.is_empty() {
        return Ok(AudioClip {
            sample_rate: target,
            ..clip.clone()
        });
    }
    let frames = clip.frames();
    let wanted = (frames as f64 * target as f64 / clip.sample_rate as f64).round() as usize;

    let mut input = InterleavedOwned::<f32>::new(0.0, 2, frames);
    for (i, (&l, &r)) in clip.l.iter().zip(&clip.r).enumerate() {
        input.write_sample(0, i, &l);
        input.write_sample(1, i, &r);
    }
    let (from, to) = (clip.sample_rate as usize, target as usize);
    let mut resampler = Fft::<f32>::new(from, to, block_size(from, to), 2, FixedSync::Both)
        .with_context(|| format!("cannot resample {from} Hz to {to} Hz"))?;
    let mut output =
        InterleavedOwned::<f32>::new(0.0, 2, resampler.process_all_needed_output_len(frames));
    let (_, produced) = resampler
        .process_all_into_buffer(&input, &mut output, frames, None)
        .context("resampling failed")?;

    let channel = |c: usize| -> Vec<f32> {
        (0..wanted)
            .map(|i| {
                if i < produced {
                    output.read_sample(c, i).unwrap_or(0.0)
                } else {
                    0.0
                }
            })
            .collect()
    };
    Ok(AudioClip {
        sample_rate: target,
        l: channel(0),
        r: channel(1),
    })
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
