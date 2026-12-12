//! Resampling to any length, by windowed-sinc interpolation.

use crate::{Cancelled, Progress};

/// Zero crossings of the sinc on each side of a sample.
const ZEROS: usize = 24;
/// Table entries between two zero crossings.
const STEPS: usize = 512;
const KAISER_BETA: f64 = 9.0;
/// Output frames between two progress reports.
const REPORT: usize = 1 << 14;

/// The modified Bessel function of the first kind, order zero.
fn bessel(x: f64) -> f64 {
    let (mut term, mut sum) = (1.0, 1.0);
    for k in 1..40 {
        term *= (x / (2.0 * f64::from(k))).powi(2);
        sum += term;
    }
    sum
}

/// One side of a Kaiser-windowed sinc.
fn table() -> Vec<f64> {
    (0..=ZEROS * STEPS + 1)
        .map(|i| {
            let x = i as f64 / STEPS as f64;
            let inside = 1.0 - (x / ZEROS as f64).powi(2);
            if inside <= 0.0 {
                return 0.0;
            }
            let sinc = if i == 0 {
                1.0
            } else {
                (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
            };
            sinc * bessel(KAISER_BETA * inside.sqrt()) / bessel(KAISER_BETA)
        })
        .collect()
}

/// Each channel over `len` frames instead of its own: the same audio played
/// faster or slower. What would alias when shortening is filtered away.
pub fn resample(
    channels: &[&[f32]],
    len: usize,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if frames == 0 || len == frames {
        return Ok(channels.iter().map(|c| c.to_vec()).collect());
    }
    let table = table();
    // Input frames for each output frame.
    let step = frames as f64 / len.max(1) as f64;
    // Where the filter cuts, as a part of the input's Nyquist frequency.
    let cutoff = (1.0 / step).min(1.0) * 0.97;
    let reach = ZEROS as f64 / cutoff;
    let mut out: Vec<Vec<f32>> = channels.iter().map(|_| Vec::with_capacity(len)).collect();
    let mut weights = Vec::new();
    for n in 0..len {
        if n % REPORT == 0 && !progress(n as f32 / len as f32) {
            return Err(Cancelled);
        }
        let at = n as f64 * step;
        let first = (at - reach).ceil().max(0.0) as usize;
        let last = ((at + reach).floor() as usize).min(frames - 1);
        weights.clear();
        weights.extend((first..=last).map(|i| {
            let x = (at - i as f64).abs() * cutoff * STEPS as f64;
            let j = (x as usize).min(ZEROS * STEPS);
            (table[j] + (table[j + 1] - table[j]) * (x - j as f64)) * cutoff
        }));
        for (input, output) in channels.iter().zip(&mut out) {
            let sum: f64 = input[first..=last]
                .iter()
                .zip(&weights)
                .map(|(&s, &w)| f64::from(s) * w)
                .sum();
            output.push(sum as f32);
        }
    }
    progress(1.0);
    Ok(out)
}
