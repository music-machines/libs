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

use crate::resample::resample_streaming;
use crate::stream::{collect, Read, Sliding, Write, BLOCK};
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
    collect(channels, len, |read, write| {
        stretch_streaming(
            read,
            frames,
            channels.len(),
            len,
            sample_rate,
            write,
            progress,
        )
    })
}

/// [`stretch`] for audio that need not be in memory: `frames` frames of
/// `channels` channels come from `read`, and `len` frames go to `write`, both a
/// block at a time. The output is the same.
pub fn stretch_streaming(
    read: &mut Read,
    frames: usize,
    channels: usize,
    len: usize,
    sample_rate: u32,
    write: &mut Write,
    progress: &mut Progress,
) -> Result<(), Cancelled> {
    if frames == 0 || len == 0 || len == frames {
        let from = if len == frames { frames } else { 0 };
        return resample_streaming(read, from, channels, len, write, progress);
    }
    let step = frames as f64 / len as f64;
    let read_at = |output: f64| (output * step, false);
    render(
        read,
        frames,
        channels,
        len,
        window_size(sample_rate),
        &read_at,
        write,
        progress,
    )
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
    warp_along(channels, anchors, &[], len, sample_rate, progress)
}

/// [`warp`] with `bends` as well: moments that play at set times too, but are
/// no hits, so the audio around them is stretched like the rest. They are for
/// following a tempo that changes. A bend that does not rise with the anchors
/// is left out.
pub fn warp_along(
    channels: &[&[f32]],
    anchors: &[(usize, usize)],
    bends: &[(usize, usize)],
    len: usize,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let size = window_size(sample_rate);
    warp_sized(channels, anchors, bends, len, size, progress)
}

/// [`warp_along`] with windows of `size` frames.
pub(crate) fn warp_sized(
    channels: &[&[f32]],
    anchors: &[(usize, usize)],
    bends: &[(usize, usize)],
    len: usize,
    size: usize,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if frames == 0 || len == 0 {
        return Ok(channels.iter().map(|_| vec![0.0; len]).collect());
    }
    let map = Map::new(frames, len, anchors, bends, size);
    if map.is_identity() {
        return Ok(channels.iter().map(|c| c.to_vec()).collect());
    }
    collect(channels, len, |read, write| {
        render(
            read,
            frames,
            channels.len(),
            len,
            size,
            &|at| map.read_at(at),
            write,
            progress,
        )
    })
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
    fn new(
        frames: usize,
        len: usize,
        anchors: &[(usize, usize)],
        bends: &[(usize, usize)],
        size: usize,
    ) -> Self {
        // In input order, an anchor before a bend at the same place.
        let rising = |list: &[(usize, usize)], is_hit: bool| {
            let mut last = (0, 0);
            let mut kept = Vec::with_capacity(list.len());
            for &(i, o) in list {
                if i > last.0 && o > last.1 && i < frames && o < len {
                    kept.push((i, o, is_hit));
                    last = (i, o);
                }
            }
            kept
        };
        let mut all = rising(anchors, true);
        all.extend(rising(bends, false));
        all.sort_by_key(|a| (a.0, !a.2));
        let mut held: Vec<(f64, f64)> = vec![(0.0, 0.0)];
        let mut hit = vec![false];
        for (input, output, is_hit) in all {
            let last = *held.last().unwrap_or(&(0.0, 0.0));
            let (o, i) = (output as f64, input as f64);
            if o > last.0 && i > last.1 && output < len && input < frames {
                held.push((o, i));
                hit.push(is_hit);
            }
        }
        held.push((len as f64, frames as f64));
        let (half, hop) = ((size / 2) as f64, (size / OVERLAP) as f64);
        let mut knots = vec![held[0]];
        let mut copied = Vec::new();
        for (n, w) in held.windows(3).enumerate() {
            let (before, (o, i), after) = (w[0], w[1], w[2]);
            if !hit[n + 1] {
                knots.push((o, i));
                continue;
            }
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
#[allow(clippy::too_many_arguments)]
fn render(
    read: &mut Read,
    frames: usize,
    channels: usize,
    len: usize,
    size: usize,
    read_at: &dyn Fn(f64) -> (f64, bool),
    write: &mut Write,
    progress: &mut Progress,
) -> Result<(), Cancelled> {
    let hop = size / OVERLAP;
    let half = size / 2;
    let bins = half + 1;
    let transform = Transform::new(size);
    // Window `k` is centred on output frame `k * hop`.
    let count = (len + half).div_ceil(hop) + 1;

    let mut input = Sliding::new(read, frames, channels);
    // The output from `done` on, still being added to.
    let mut out: Vec<Vec<f32>> = vec![Vec::new(); channels];
    let mut weight: Vec<f32> = Vec::new();
    let mut done = 0;
    let mut emit = |out: &mut Vec<Vec<f32>>, weight: &mut Vec<f32>, n: usize| {
        for output in out.iter_mut() {
            for (o, &w) in output[..n].iter_mut().zip(weight.iter()) {
                *o /= w.max(1e-6);
            }
        }
        let slices: Vec<&[f32]> = out.iter().map(|o| &o[..n]).collect();
        let going = write(&slices);
        for output in out.iter_mut() {
            output.drain(..n);
        }
        weight.drain(..n);
        going.then_some(()).ok_or(Cancelled)
    };
    let mut written: Option<Vec<Spectrum>> = None;
    for k in 0..count {
        if k % REPORT == 0 && !progress(k as f32 / count as f32) {
            return Err(Cancelled);
        }
        let (centre, copied) = read_at((k * hop) as f64);
        let start = centre.round() as i64 - half as i64;
        let held = |at: i64| usize::try_from(at).unwrap_or(0);
        input.need(held(start - hop as i64), held(start + size as i64));
        let origin = input.start as i64;
        let mut now: Vec<Spectrum> = input
            .held
            .iter()
            .map(|c| transform.read(c, start - origin))
            .collect();
        if let Some(written) = written.as_ref().filter(|_| !copied) {
            // What the input was doing one hop before this window.
            let before: Vec<Spectrum> = input
                .held
                .iter()
                .map(|c| transform.read(c, start - origin - hop as i64))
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
        let reach = usize::try_from(first + size as i64)
            .unwrap_or(0)
            .min(len)
            .saturating_sub(done);
        if reach > weight.len() {
            weight.resize(reach, 0.0);
            out.iter_mut().for_each(|o| o.resize(reach, 0.0));
        }
        let first = first - done as i64;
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
        // What no later window reaches is finished.
        let finished = ((k + 1) * hop).saturating_sub(half).min(len);
        if finished >= done + BLOCK {
            emit(&mut out, &mut weight, finished - done)?;
            done = finished;
        }
    }
    let rest = len - done;
    weight.resize(rest, 0.0);
    out.iter_mut().for_each(|o| o.resize(rest, 0.0));
    emit(&mut out, &mut weight, rest)?;
    progress(1.0);
    Ok(())
}
