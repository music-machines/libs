//! Stretching dense mixes: what rings and what hits are taken apart and each
//! is moved the way that suits it.
//!
//! In a spectrogram a held partial is a line along time and a hit is a line
//! along frequency, so a median taken along one picks out the other
//! (Fitzgerald, 2010). The held part goes through the phase vocoder with a long
//! window, which tells close partials apart, and the hits through it with a
//! short one, each copied as it is where it begins, so they stay sharp
//! (after Driedger, Müller and Ewert, 2014). The two parts add up to the input,
//! so with no change in length the input comes back.

use std::collections::VecDeque;

use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

use crate::onsets::onsets;
use crate::vocoder::warp_sized;
use crate::{Cancelled, Progress};

/// Window for telling hits from held sound, at 48 kHz and below.
const SPLIT: usize = 4096;
/// The medians are taken over this many windows along time, and bins along
/// frequency. Odd.
const SPAN: usize = 17;
/// How much stronger along frequency than along time a hit must be.
const MARGIN: f32 = 2.0;
/// The vocoder's window for the held part and for the hits.
const HELD: usize = 8192;
const HITS: usize = 512;

/// A window of each channel, and how loud its bins are together.
type Window = (Vec<Vec<Complex<f32>>>, Vec<f32>);

fn median(values: &mut [f32]) -> f32 {
    let middle = values.len() / 2;
    *values.select_nth_unstable_by(middle, f32::total_cmp).1
}

/// The part of `channels` that hits: the rest is the input less this.
fn percussive(
    channels: &[&[f32]],
    size: usize,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels[0].len();
    let hop = size / 4;
    let bins = size / 2 + 1;
    let mut planner = FftPlanner::<f32>::new();
    let (forward, inverse) = (
        planner.plan_fft_forward(size),
        planner.plan_fft_inverse(size),
    );
    let window: Vec<f32> = (0..size)
        .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / size as f64).cos()) as f32)
        .collect();
    // Window `k` starts at `k * hop - size + hop`, so every sample is in four.
    let count = (frames + size).div_ceil(hop);
    let start = |k: usize| (k * hop) as i64 - (size - hop) as i64;
    let spectra = |k: usize| -> Vec<Vec<Complex<f32>>> {
        channels
            .iter()
            .map(|c| {
                let mut buffer: Vec<Complex<f32>> = window
                    .iter()
                    .enumerate()
                    .map(|(i, &w)| {
                        let x = usize::try_from(start(k) + i as i64)
                            .ok()
                            .and_then(|at| c.get(at))
                            .copied()
                            .unwrap_or(0.0);
                        Complex::new(x * w, 0.0)
                    })
                    .collect();
                forward.process(&mut buffer);
                buffer
            })
            .collect()
    };
    let magnitude = |s: &[Vec<Complex<f32>>]| -> Vec<f32> {
        (0..bins)
            .map(|i| s.iter().map(|c| c[i].norm()).sum())
            .collect()
    };

    let mut out = vec![vec![0.0f32; frames]; channels.len()];
    let half = SPAN / 2;
    // The windows around the one being masked, and their magnitudes.
    let mut held: VecDeque<Window> = VecDeque::with_capacity(SPAN);
    let silent = vec![0.0f32; bins];
    let mut next = 0;
    let mut along = [0.0f32; SPAN];
    for k in 0..count {
        if k % 64 == 0 && !progress(k as f32 / count as f32) {
            return Err(Cancelled);
        }
        while next < count && next <= k + half {
            let s = spectra(next);
            let m = magnitude(&s);
            held.push_back((s, m));
            next += 1;
        }
        // The oldest window held is `next - held.len()`.
        while next - held.len() + half < k {
            held.pop_front();
        }
        let oldest = next - held.len();
        let now = k - oldest;
        let mask: Vec<f32> = (0..bins)
            .map(|i| {
                for (j, slot) in along.iter_mut().enumerate() {
                    let at = (k + j).checked_sub(half);
                    *slot = at
                        .and_then(|w| w.checked_sub(oldest))
                        .and_then(|w| held.get(w))
                        .map_or(silent[i], |h| h.1[i]);
                }
                let steady = median(&mut along);
                for (j, slot) in along.iter_mut().enumerate() {
                    let bin = (i + j).checked_sub(half);
                    *slot = bin.and_then(|b| held[now].1.get(b)).copied().unwrap_or(0.0);
                }
                let sudden = median(&mut along);
                // Only what is clearly more sudden than steady counts as a hit:
                // held sound taken for one comes out worse than a hit missed.
                let (s, h) = (sudden.powi(4), (MARGIN * steady).powi(4));
                if s + h > 0.0 {
                    s / (s + h)
                } else {
                    0.0
                }
            })
            .collect();
        for (spectrum, output) in held[now].0.iter().zip(&mut out) {
            let mut buffer = spectrum.clone();
            for (i, x) in buffer.iter_mut().enumerate() {
                *x *= mask[if i < bins { i } else { size - i }];
            }
            inverse.process(&mut buffer);
            for (i, (bin, w)) in buffer.iter().zip(&window).enumerate() {
                if let Some(o) = usize::try_from(start(k) + i as i64)
                    .ok()
                    .and_then(|at| output.get_mut(at))
                {
                    // Four Hann windows squared add up to one and a half.
                    *o += bin.re / size as f32 * w / 1.5;
                }
            }
        }
    }
    Ok(out)
}

/// Where a frame of the input plays, along the lines through `held`.
fn output_at(held: &[(usize, usize)], frames: usize, len: usize, at: usize) -> usize {
    let next = held.partition_point(|h| h.0 <= at);
    let (i0, o0) = next.checked_sub(1).map_or((0, 0), |i| held[i]);
    let (i1, o1) = held.get(next).copied().unwrap_or((frames, len));
    let along = (at - i0) as f64 / (i1.saturating_sub(i0)).max(1) as f64;
    (o0 as f64 + along * (o1 as f64 - o0 as f64)).round() as usize
}

/// [`crate::warp_along`] for dense mixes.
pub(crate) fn warp_complex(
    channels: &[&[f32]],
    anchors: &[(usize, usize)],
    bends: &[(usize, usize)],
    len: usize,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if frames == 0 || len == 0 {
        return Ok(channels.iter().map(|_| vec![0.0; len]).collect());
    }
    let scale = sample_rate.max(1).div_ceil(48_000).next_power_of_two() as usize;
    let hits = percussive(channels, SPLIT * scale, &mut |p| progress(p * 0.4))?;
    let rest: Vec<Vec<f32>> = channels
        .iter()
        .zip(&hits)
        .map(|(c, h)| c.iter().zip(h).map(|(x, p)| x - p).collect())
        .collect();
    let rest: Vec<&[f32]> = rest.iter().map(Vec::as_slice).collect();
    let hits: Vec<&[f32]> = hits.iter().map(Vec::as_slice).collect();

    let mut held: Vec<(usize, usize)> = anchors.iter().chain(bends).copied().collect();
    held.sort_unstable();
    held.dedup_by(|b, a| b.0 <= a.0 || b.1 <= a.1);
    held.retain(|h| h.0 > 0 && h.1 > 0 && h.0 < frames && h.1 < len);
    let mut out = warp_sized(&rest, &[], &held, len, HELD * scale, &mut |p| {
        progress(0.4 + p * 0.3)
    })?;
    // Every hit is copied where the map puts it, not only the marked ones.
    let near = sample_rate as usize / 25;
    let mut sharp = anchors.to_vec();
    for hit in onsets(&hits, sample_rate, &mut |_| progress(0.75))? {
        if hit.frame > 0 && anchors.iter().all(|a| a.0.abs_diff(hit.frame) > near) {
            sharp.push((hit.frame, output_at(&held, frames, len, hit.frame)));
        }
    }
    sharp.sort_unstable();
    let struck = warp_sized(&hits, &sharp, bends, len, HITS * scale, &mut |p| {
        progress(0.75 + p * 0.25)
    })?;
    for (o, s) in out.iter_mut().zip(struck) {
        for (x, y) in o.iter_mut().zip(s) {
            *x += y;
        }
    }
    Ok(out)
}
