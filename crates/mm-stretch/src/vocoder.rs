//! Time stretching with a phase vocoder that locks phases around spectral peaks
//! (Laroche and Dolson, 1999).
//!
//! Windows are written out an eighth of a window apart and read from the input
//! `length in / length out` as far apart. Read further or closer, a partial's
//! phase would no longer carry on from the window before. So each peak of the
//! spectrum is turned by the angle that makes it carry on from what was written,
//! and the bins around it are turned by the same angle, which keeps them in step
//! with each other. With no change in length the angle is zero and the input
//! comes back.

use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::{Cancelled, Progress};

/// Window length at 48 kHz and below; doubled for each doubling of the rate.
const WINDOW: usize = 2048;
/// Windows that cover each sample.
const OVERLAP: usize = 8;
/// Windows between two progress reports.
const REPORT: usize = 64;

type Spectrum = Vec<Complex<f32>>;

struct Transform {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
}

impl Transform {
    fn new(len: usize) -> Self {
        let mut planner = FftPlanner::new();
        Self {
            forward: planner.plan_fft_forward(len),
            inverse: planner.plan_fft_inverse(len),
            window: (0..len)
                .map(|i| {
                    let x = i as f64 / len as f64;
                    (0.5 - 0.5 * (std::f64::consts::TAU * x).cos()) as f32
                })
                .collect(),
        }
    }

    /// The spectrum of the window starting at `start`, silent outside `input`.
    fn read(&self, input: &[f32], start: i64) -> Spectrum {
        let mut buffer: Spectrum = self
            .window
            .iter()
            .enumerate()
            .map(|(i, &w)| {
                let sample = usize::try_from(start + i as i64)
                    .ok()
                    .and_then(|at| input.get(at))
                    .copied()
                    .unwrap_or(0.0);
                Complex::new(sample * w, 0.0)
            })
            .collect();
        self.forward.process(&mut buffer);
        buffer
    }
}

/// The bins that are louder than the two on each side.
fn peaks(magnitude: &[f32]) -> Vec<usize> {
    let n = magnitude.len();
    (0..n)
        .filter(|&i| {
            let m = magnitude[i];
            m > 1e-6
                && (i.saturating_sub(2)..i).all(|j| magnitude[j] < m)
                && (i + 1..n.min(i + 3)).all(|j| magnitude[j] <= m)
        })
        .collect()
}

/// Each channel over `len` frames instead of its own, at the same pitch. All
/// channels must be as long as each other.
pub fn stretch(
    channels: &[&[f32]],
    len: usize,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if frames == 0 || len == 0 {
        return Ok(channels.iter().map(|_| vec![0.0; len]).collect());
    }
    if len == frames {
        return Ok(channels.iter().map(|c| c.to_vec()).collect());
    }
    let size = WINDOW
        << (sample_rate
            .max(1)
            .div_ceil(48_000)
            .next_power_of_two()
            .ilog2());
    let hop = size / OVERLAP;
    let half = size / 2;
    let bins = half + 1;
    let transform = Transform::new(size);
    // Input frames for each output frame.
    let step = frames as f64 / len as f64;
    // Window `k` is centred on output frame `k * hop`.
    let count = (len + half).div_ceil(hop) + 1;

    let mut out: Vec<Vec<f32>> = channels.iter().map(|_| vec![0.0; len]).collect();
    let mut weight = vec![0.0f32; len];
    let mut written: Option<Vec<Spectrum>> = None;
    for k in 0..count {
        if k % REPORT == 0 && !progress(k as f32 / count as f32) {
            return Err(Cancelled);
        }
        let start = (k as f64 * hop as f64 * step).round() as i64 - half as i64;
        let mut now: Vec<Spectrum> = channels.iter().map(|c| transform.read(c, start)).collect();
        if let Some(written) = &written {
            // What the input was doing one hop before this window.
            let before: Vec<Spectrum> = channels
                .iter()
                .map(|c| transform.read(c, start - hop as i64))
                .collect();
            let magnitude: Vec<f32> = (0..bins)
                .map(|i| now.iter().map(|s| s[i].norm()).sum())
                .collect();
            let peaks = peaks(&magnitude);
            let mut from = 0;
            for (n, &peak) in peaks.iter().enumerate() {
                let to = peaks.get(n + 1).map_or(bins, |&next| (peak + next) / 2 + 1);
                // The louder channel says how far to turn all of them.
                let lead = (0..now.len())
                    .max_by(|&a, &b| now[a][peak].norm().total_cmp(&now[b][peak].norm()))
                    .unwrap_or(0);
                let turn = written[lead][peak] * before[lead][peak].conj();
                let size_of_turn = turn.norm();
                if size_of_turn > 1e-12 {
                    let turn = turn / size_of_turn;
                    for spectrum in &mut now {
                        for bin in &mut spectrum[from..to] {
                            *bin *= turn;
                        }
                    }
                }
                from = to;
            }
        }
        // Keep the upper half the mirror of the lower, so the output is real.
        for spectrum in &mut now {
            spectrum[0].im = 0.0;
            spectrum[half].im = 0.0;
            for i in 1..half {
                spectrum[size - i] = spectrum[i].conj();
            }
        }
        let first = (k * hop) as i64 - half as i64;
        for (spectrum, output) in now.iter().zip(&mut out) {
            let mut buffer = spectrum.clone();
            transform.inverse.process(&mut buffer);
            for (i, (bin, w)) in buffer.iter().zip(&transform.window).enumerate() {
                if let Some(o) = usize::try_from(first + i as i64)
                    .ok()
                    .and_then(|at| output.get_mut(at))
                {
                    *o += bin.re / size as f32 * w;
                }
            }
        }
        for (i, w) in transform.window.iter().enumerate() {
            if let Some(total) = usize::try_from(first + i as i64)
                .ok()
                .and_then(|at| weight.get_mut(at))
            {
                *total += w * w;
            }
        }
        written = Some(now);
    }
    for output in &mut out {
        for (o, &w) in output.iter_mut().zip(&weight) {
            *o /= w.max(1e-6);
        }
    }
    progress(1.0);
    Ok(out)
}
