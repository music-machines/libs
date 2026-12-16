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
    // Input frames for each output frame.
    let step = frames as f64 / len as f64;
    let read_at = |output: f64| (output * step, false);
    render(channels, len, sample_rate, &read_at, progress)
}

/// `channels` over `len` frames at the same pitch, with each of `anchors` (a
/// frame of the input and the frame of the output it is to play at) held in
/// place and the audio between them stretched or squeezed to fit. Anchors are
/// for hits: the audio right around one is copied as it is, so it stays sharp.
///
/// Anchors must rise in both input and output, and lie strictly between the
/// two ends of the audio; ones that do not are left out.
pub fn warp(
    channels: &[&[f32]],
    anchors: &[(usize, usize)],
    len: usize,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if frames == 0 || len == 0 {
        return Ok(channels.iter().map(|_| vec![0.0; len]).collect());
    }
    let map = Map::new(frames, len, anchors, window_size(sample_rate));
    if map.is_identity() {
        return Ok(channels.iter().map(|c| c.to_vec()).collect());
    }
    render(channels, len, sample_rate, &|at| map.read_at(at), progress)
}

fn window_size(sample_rate: u32) -> usize {
    WINDOW
        << (sample_rate
            .max(1)
            .div_ceil(48_000)
            .next_power_of_two()
            .ilog2())
}

/// Which input frame plays at each output frame: straight lines between knots.
struct Map {
    /// (output, input), rising in both.
    knots: Vec<(f64, f64)>,
    /// Output frames around each anchor that are copied, in order.
    copied: Vec<(f64, f64)>,
}

impl Map {
    fn new(frames: usize, len: usize, anchors: &[(usize, usize)], size: usize) -> Self {
        let mut held: Vec<(f64, f64)> = vec![(0.0, 0.0)];
        for &(input, output) in anchors {
            let last = *held.last().unwrap_or(&(0.0, 0.0));
            let (o, i) = (output as f64, input as f64);
            if o > last.0 && i > last.1 && output < len && input < frames {
                held.push((o, i));
            }
        }
        held.push((len as f64, frames as f64));
        let (half, hop) = ((size / 2) as f64, (size / OVERLAP) as f64);
        let mut knots = vec![held[0]];
        let mut copied = Vec::new();
        for w in held.windows(3) {
            let (before, (o, i), after) = (w[0], w[1], w[2]);
            // Never more than a third of the way to a neighbour, on either side.
            let room = |a: (f64, f64), b: (f64, f64)| ((b.0 - a.0).min(b.1 - a.1) / 3.0).floor();
            let pre = half.min(room(before, (o, i)));
            let post = (half + hop).min(room((o, i), after));
            knots.push((o - pre, i - pre));
            knots.push((o + post, i + post));
            copied.push((o - pre, o + post));
        }
        knots.push(*held.last().unwrap_or(&(0.0, 0.0)));
        knots.dedup();
        Self { knots, copied }
    }

    fn is_identity(&self) -> bool {
        self.knots.iter().all(|(o, i)| o == i)
    }

    /// The input frame at output frame `at`, and whether it is copied from there.
    fn read_at(&self, at: f64) -> (f64, bool) {
        let next = self.knots.partition_point(|k| k.0 <= at);
        let next = next.clamp(1, self.knots.len() - 1);
        let ((o0, i0), (o1, i1)) = (self.knots[next - 1], self.knots[next]);
        let input = i0 + (at - o0) * (i1 - i0) / (o1 - o0).max(1e-9);
        let zone = self.copied.partition_point(|z| z.1 < at);
        let copied = self.copied.get(zone).is_some_and(|z| z.0 <= at);
        (input, copied)
    }
}

/// The vocoder itself. `read_at` says which input frame belongs at an output
/// frame, and whether the window there is to be copied without turning.
fn render(
    channels: &[&[f32]],
    len: usize,
    sample_rate: u32,
    read_at: &dyn Fn(f64) -> (f64, bool),
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let size = window_size(sample_rate);
    let hop = size / OVERLAP;
    let half = size / 2;
    let bins = half + 1;
    let transform = Transform::new(size);
    // Window `k` is centred on output frame `k * hop`.
    let count = (len + half).div_ceil(hop) + 1;

    let mut out: Vec<Vec<f32>> = channels.iter().map(|_| vec![0.0; len]).collect();
    let mut weight = vec![0.0f32; len];
    let mut written: Option<Vec<Spectrum>> = None;
    for k in 0..count {
        if k % REPORT == 0 && !progress(k as f32 / count as f32) {
            return Err(Cancelled);
        }
        let (centre, copied) = read_at((k * hop) as f64);
        let start = centre.round() as i64 - half as i64;
        let mut now: Vec<Spectrum> = channels.iter().map(|c| transform.read(c, start)).collect();
        if let Some(written) = written.as_ref().filter(|_| !copied) {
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
