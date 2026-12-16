//! Finding where notes and hits begin in recorded audio.
//!
//! Each short window's spectrum is compared with the one a moment before, and
//! only the bins that got louder are counted (spectral flux, with the older
//! spectrum widened by a bin so vibrato does not count, after Böck and Widmer's
//! SuperFlux). Peaks of that curve which stand clear of their surroundings are
//! onsets. A window is tens of milliseconds long, so each onset is then placed
//! on the sample where the level actually jumps.

use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

use crate::{Cancelled, Progress};

/// Window length at 48 kHz and below; doubled for each doubling of the rate.
const WINDOW: usize = 1024;
/// Windows that cover each sample.
const OVERLAP: usize = 8;
/// Onsets closer together than this are one.
const APART_SECS: f64 = 0.04;
/// How far either side of an onset its surroundings are averaged over.
const AROUND_SECS: f64 = 0.1;
/// Windows between two progress reports.
const REPORT: usize = 256;

/// The start of a note or a hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Onset {
    /// Where it is, in frames from the start of the audio.
    pub frame: usize,
    /// How much of a change it is, as a part of the largest one found: 0 to 1.
    pub strength: f32,
}

/// Where the notes and hits in `channels` begin, in order. All channels must
/// be as long as each other.
pub fn onsets(
    channels: &[&[f32]],
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Onset>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if frames == 0 || sample_rate == 0 {
        return Ok(Vec::new());
    }
    let (flux, hop, size) = flux(channels, sample_rate, progress)?;
    let rate = f64::from(sample_rate);
    let windows = |secs: f64| ((secs * rate / hop as f64).round() as usize).max(1);
    let peaks = pick(&flux, windows(APART_SECS), windows(AROUND_SECS));
    let largest = peaks.iter().map(|&i| flux[i]).fold(0.0f32, f32::max);

    let mut found: Vec<Onset> = Vec::new();
    let apart = (APART_SECS * rate) as usize;
    for i in peaks {
        // Window `i` is centred on frame `i * hop`.
        let centre = i * hop;
        let from = centre.saturating_sub(size / 2);
        let to = (centre + size / 2).min(frames);
        // A sound cut off changes the spectrum too, but nothing gets louder.
        let Some(frame) = jump(channels, from, to, sample_rate) else {
            continue;
        };
        let strength = flux[i] / largest;
        match found.last_mut() {
            Some(last) if frame < last.frame + apart => {
                last.strength = last.strength.max(strength);
            }
            _ => found.push(Onset { frame, strength }),
        }
    }
    progress(1.0);
    Ok(found)
}

/// How much louder each window's spectrum got, with the hop and window sizes.
pub(crate) fn flux(
    channels: &[&[f32]],
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<(Vec<f32>, usize, usize), Cancelled> {
    let size = WINDOW << (sample_rate.div_ceil(48_000).next_power_of_two().ilog2());
    let hop = size / OVERLAP;
    let bins = size / 2 + 1;
    let frames = channels[0].len();
    let fft = FftPlanner::<f32>::new().plan_fft_forward(size);
    let window: Vec<f32> = (0..size)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos())
        .collect();
    // Full scale in one bin comes out at about 1.
    let scale = 4.0 / size as f32;
    let count = frames.div_ceil(hop) + 1;
    // How many windows back to compare with: far enough to share little.
    let lag = OVERLAP / 4;
    let mut history = vec![vec![0.0f32; bins]; lag + 1];
    let mut buffer = vec![Complex::new(0.0f32, 0.0); size];
    let mut flux = Vec::with_capacity(count);
    for k in 0..count {
        if k % REPORT == 0 && !progress(k as f32 / count as f32) {
            return Err(Cancelled);
        }
        let start = (k * hop) as i64 - (size / 2) as i64;
        let mut now = vec![0.0f32; bins];
        for channel in channels {
            for (i, (slot, w)) in buffer.iter_mut().zip(&window).enumerate() {
                let sample = usize::try_from(start + i as i64)
                    .ok()
                    .and_then(|at| channel.get(at))
                    .copied()
                    .unwrap_or(0.0);
                *slot = Complex::new(sample * w, 0.0);
            }
            fft.process(&mut buffer);
            for (m, bin) in now.iter_mut().zip(&buffer) {
                *m = m.max(bin.norm() * scale);
            }
        }
        for m in &mut now {
            *m = (1.0 + 100.0 * *m).ln();
        }
        let before = &history[k % (lag + 1)];
        let before_at = &history[(k + 1) % (lag + 1)];
        debug_assert_eq!(before.len(), before_at.len());
        let mut rise = 0.0;
        for i in 0..bins {
            let near = before_at[i.saturating_sub(1)..(i + 2).min(bins)]
                .iter()
                .fold(0.0f32, |a, &b| a.max(b));
            rise += (now[i] - near).max(0.0);
        }
        flux.push(rise / bins as f32);
        history[k % (lag + 1)] = now;
    }
    Ok((flux, hop, size))
}

/// The windows that are the largest within `apart` of themselves and stand
/// clear of the average over `around`.
fn pick(flux: &[f32], apart: usize, around: usize) -> Vec<usize> {
    let largest = flux.iter().copied().fold(0.0f32, f32::max);
    // Below this it is noise, however quiet the rest is.
    let floor = (largest * 0.08).max(0.004);
    let mut sums = Vec::with_capacity(flux.len() + 1);
    sums.push(0.0f64);
    for &f in flux {
        sums.push(sums.last().unwrap_or(&0.0) + f64::from(f));
    }
    (0..flux.len())
        .filter(|&i| {
            let f = flux[i];
            if f < floor {
                return false;
            }
            let near = i.saturating_sub(apart)..(i + apart + 1).min(flux.len());
            if flux[near.start..i].iter().any(|&o| o >= f)
                || flux[i + 1..near.end].iter().any(|&o| o > f)
            {
                return false;
            }
            let (a, b) = (i.saturating_sub(around), (i + around + 1).min(flux.len()));
            let mean = (sums[b] - sums[a]) / (b - a) as f64;
            f64::from(f) > mean * 1.3 + f64::from(floor) * 0.5
        })
        .collect()
}

/// The frame in `from..to` where the level rises most, if it rises.
fn jump(channels: &[&[f32]], from: usize, to: usize, sample_rate: u32) -> Option<usize> {
    // Levels over a millisecond, compared before and after each frame.
    let step = (sample_rate as usize / 1000).max(1);
    let frames = channels[0].len();
    let lead = from.saturating_sub(4 * step);
    let tail = (to + 2 * step).min(frames);
    let mut sums = Vec::with_capacity(tail - lead + 1);
    sums.push(0.0f64);
    for i in lead..tail {
        let energy: f64 = channels.iter().map(|c| f64::from(c[i]).powi(2)).sum();
        sums.push(sums.last().unwrap_or(&0.0) + energy);
    }
    let energy = |a: usize, b: usize| {
        let (a, b) = (a.clamp(lead, tail), b.clamp(lead, tail));
        (sums[b - lead] - sums[a - lead]).max(0.0)
    };
    let loudest = (from..to)
        .map(|i| energy(i, i + 2 * step))
        .fold(0.0f64, f64::max);
    let quiet = loudest * 1e-3 + 1e-12;
    let mut best = (from, 0.0f64);
    for i in from..to {
        let after = energy(i, i + 2 * step);
        let before = energy(i.saturating_sub(4 * step), i) / 2.0;
        let rise = (after + quiet) / (before + quiet);
        // Of equal rises the first, and nothing that leads into silence.
        if rise > best.1 * 1.001 && after > loudest * 0.05 {
            best = (i, rise);
        }
    }
    if best.1 < 1.6 {
        return None;
    }
    // The rise is seen as soon as the two milliseconds after reach the hit, so
    // walk on to its first sample that is not background.
    let level = (loudest / (2 * step) as f64).sqrt() as f32 * 0.1;
    (best.0..(best.0 + 2 * step).min(frames))
        .find(|&i| channels.iter().any(|c| c[i].abs() > level))
        .or(Some(best.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn find(audio: &[f32], rate: u32) -> Vec<Onset> {
        onsets(&[audio], rate, &mut |_| true).unwrap()
    }

    /// Deterministic white noise, -1 to 1.
    fn noise(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    fn check(found: &[Onset], expected: &[usize], within: usize) {
        let frames: Vec<usize> = found.iter().map(|o| o.frame).collect();
        assert_eq!(frames.len(), expected.len(), "found {frames:?}");
        for (f, e) in frames.iter().zip(expected) {
            assert!(
                f.abs_diff(*e) <= within,
                "found {frames:?}, not {expected:?}"
            );
        }
    }

    #[test]
    fn clicks_are_found_on_the_sample() {
        let at = [9_600, 31_111, 48_000, 70_003];
        let mut audio = vec![0.0; 96_000];
        for &a in &at {
            audio[a] = 0.9;
        }
        check(&find(&audio, RATE), &at, 48);
    }

    #[test]
    fn drum_hits_over_a_noise_floor() {
        let at = [12_000, 36_500, 60_250, 84_123];
        let mut seed = 7;
        let mut audio: Vec<f32> = (0..108_000).map(|_| noise(&mut seed) * 0.003).collect();
        for &a in &at {
            for i in 0..9_000 {
                audio[a + i] += noise(&mut seed) * 0.7 * (-(i as f32) / 1_500.0).exp();
            }
        }
        check(&find(&audio, RATE), &at, 96);
    }

    #[test]
    fn plucked_notes_of_different_pitch() {
        let at = [4_800, 28_800, 52_800, 76_800];
        let mut audio = vec![0.0; 100_000];
        for (&a, hz) in at.iter().zip([220.0, 330.0, 277.2, 440.0]) {
            for i in 0..20_000 {
                let t = i as f32 / RATE as f32;
                let env = (i as f32 / 96.0).min(1.0) * (-t * 9.0).exp();
                audio[a + i] += (std::f32::consts::TAU * hz * t).sin() * 0.6 * env;
            }
        }
        check(&find(&audio, RATE), &at, 240);
    }

    #[test]
    fn a_quiet_hit_beside_loud_ones() {
        let at = [10_000, 40_000, 70_000];
        let mut seed = 3;
        let mut audio = vec![0.0; 100_000];
        for (&a, level) in at.iter().zip([0.8, 0.2, 0.8]) {
            for i in 0..6_000 {
                audio[a + i] += noise(&mut seed) * level * (-(i as f32) / 900.0).exp();
            }
        }
        let found = find(&audio, RATE);
        check(&found, &at, 96);
        assert!(found[1].strength < found[0].strength);
    }

    #[test]
    fn silence_and_faint_noise_have_none() {
        assert!(find(&vec![0.0; 50_000], RATE).is_empty());
        assert!(find(&[], RATE).is_empty());
        let mut seed = 11;
        let hiss: Vec<f32> = (0..96_000).map(|_| noise(&mut seed) * 0.0005).collect();
        assert!(find(&hiss, RATE).is_empty());
    }

    #[test]
    fn a_held_tone_has_none_after_it_starts() {
        let audio: Vec<f32> = (0..144_000)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let fade = (t / 0.5).min(1.0);
                (std::f32::consts::TAU * 330.0 * t).sin() * 0.5 * fade * fade
            })
            .collect();
        let found = find(&audio, RATE);
        assert!(found.iter().all(|o| o.frame < 24_000), "{found:?}");
    }

    #[test]
    fn times_are_right_at_other_rates() {
        for rate in [22_050u32, 44_100, 96_000] {
            let at: Vec<usize> = [0.3, 0.8, 1.45]
                .iter()
                .map(|s| (s * f64::from(rate)) as usize)
                .collect();
            let mut audio = vec![0.0; rate as usize * 2];
            for &a in &at {
                audio[a] = 1.0;
            }
            check(&find(&audio, rate), &at, rate as usize / 1000);
        }
    }

    #[test]
    fn a_hit_in_one_channel_counts() {
        let l = vec![0.0; 48_000];
        let mut r = vec![0.0; 48_000];
        r[20_000] = 0.8;
        let found = onsets(&[&l, &r], RATE, &mut |_| true).unwrap();
        check(&found, &[20_000], 48);
    }

    #[test]
    fn it_can_be_cancelled() {
        let audio = vec![0.0; 48_000];
        assert_eq!(onsets(&[&audio], RATE, &mut |_| false), Err(Cancelled));
    }
}
