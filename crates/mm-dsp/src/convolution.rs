//! Convolution with an impulse response, by uniformly partitioned FFT
//! convolution: the impulse response is cut into blocks, each block's spectrum is
//! kept, and the spectra of the last few input blocks (a frequency-domain delay
//! line) are multiplied with them and added. The cost grows with the length of
//! the impulse response in proportion, and every transform is of the same small
//! size.
//!
//! [`Convolver::new`] allocates everything; [`Convolver::process`] and
//! [`ConvolutionReverb::process`] never do, so they are safe on the audio
//! thread. The output is late by [`Convolver::latency`] frames: the length of a block.

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// The longest impulse response taken, in frames. Longer ones are cut.
pub const MAX_IR_FRAMES: usize = 1 << 20;
/// The longest delay before the reverb, in seconds.
pub const MAX_PRE_DELAY_SECS: f32 = 0.5;

/// Smallest and largest block sizes, in frames: powers of two.
const BLOCK_RANGE: (usize, usize) = (64, 4096);

/// The gain that makes white noise keep its level through `channels` of an
/// impulse response (the square root of their mean energy, inverted), so that a
/// reverb sounds as loud as it is fed whatever the recording's level was.
/// 1 for silence.
pub fn normalising_gain(channels: &[&[f32]]) -> f32 {
    let frames = channels
        .iter()
        .map(|c| c.len().min(MAX_IR_FRAMES))
        .max()
        .unwrap_or(0);
    if frames == 0 {
        return 1.0;
    }
    let energy: f64 = channels
        .iter()
        .map(|c| {
            c.iter()
                .take(MAX_IR_FRAMES)
                .map(|&x| f64::from(x) * f64::from(x))
                .sum::<f64>()
        })
        .sum::<f64>()
        / channels.len() as f64;
    if energy <= 1e-20 {
        1.0
    } else {
        (1.0 / energy.sqrt()) as f32
    }
}

/// A stereo convolver: the left input is convolved with the left impulse
/// response, the right with the right (a mono one serves both).
pub struct Convolver {
    block: usize,
    partitions: usize,
    bins: usize,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    /// `[channel][partition * bins + bin]`
    ir: [Vec<Complex32>; 2],
    /// The spectra of the last `partitions` input blocks, newest at `newest`.
    history: [Vec<Complex32>; 2],
    newest: usize,
    /// The last two blocks of input: the one before, and the one being filled.
    window: [Vec<f32>; 2],
    /// The result of the last block, played while the next is collected.
    done: [Vec<f32>; 2],
    fill: usize,
    sum: Vec<Complex32>,
    time: Vec<f32>,
    scratch_forward: Vec<Complex32>,
    scratch_inverse: Vec<Complex32>,
}

fn block_size(wanted: usize) -> usize {
    wanted
        .clamp(BLOCK_RANGE.0, BLOCK_RANGE.1)
        .next_power_of_two()
}

impl Convolver {
    /// A convolver for the impulse response `left` and `right` (the same
    /// slice for a mono one), taking blocks of about `block` frames (rounded
    /// to a power of two from 64 to 4096; the delay it makes is that many frames).
    /// `gain` scales the impulse response. Allocates, and transforms the response.
    pub fn new(block: usize, left: &[f32], right: &[f32], gain: f32) -> Self {
        let block = block_size(block);
        let bins = block + 1;
        let frames = left.len().max(right.len()).clamp(1, MAX_IR_FRAMES);
        let partitions = frames.div_ceil(block);
        let mut planner = RealFftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(2 * block);
        let inverse = planner.plan_fft_inverse(2 * block);
        let mut scratch_forward = vec![Complex32::default(); forward.get_scratch_len()];
        let mut time = vec![0.0f32; 2 * block];
        let spectra = |channel: &[f32], scratch: &mut Vec<Complex32>, time: &mut Vec<f32>| {
            let mut out = vec![Complex32::default(); partitions * bins];
            for (p, spectrum) in out.chunks_exact_mut(bins).enumerate() {
                time.fill(0.0);
                let part = channel
                    .iter()
                    .take(MAX_IR_FRAMES)
                    .skip(p * block)
                    .take(block);
                for (t, &x) in time.iter_mut().zip(part) {
                    *t = x * gain;
                }
                // The length is right, so this cannot fail.
                let _ = forward.process_with_scratch(time, spectrum, scratch);
            }
            out
        };
        let ir = [
            spectra(left, &mut scratch_forward, &mut time),
            spectra(right, &mut scratch_forward, &mut time),
        ];
        let scratch_inverse = vec![Complex32::default(); inverse.get_scratch_len()];
        Self {
            block,
            partitions,
            bins,
            forward,
            inverse,
            ir,
            history: [
                vec![Complex32::default(); partitions * bins],
                vec![Complex32::default(); partitions * bins],
            ],
            newest: 0,
            window: [vec![0.0; 2 * block], vec![0.0; 2 * block]],
            done: [vec![0.0; block], vec![0.0; block]],
            fill: 0,
            sum: vec![Complex32::default(); bins],
            time,
            scratch_forward,
            scratch_inverse,
        }
    }

    /// Frames by which the output is later than the input.
    pub fn latency(&self) -> usize {
        self.block
    }

    /// Frames of the impulse response, rounded up to whole blocks.
    pub fn frames(&self) -> usize {
        self.partitions * self.block
    }

    /// Forget what was fed in: the tail stops.
    pub fn reset(&mut self) {
        for h in &mut self.history {
            h.fill(Complex32::default());
        }
        for w in &mut self.window {
            w.fill(0.0);
        }
        for d in &mut self.done {
            d.fill(0.0);
        }
        self.fill = 0;
    }

    /// Convolve the frames of `l` and `r` (of equal length) in place. What
    /// comes out is the convolution of what went in [`Convolver::latency`]
    /// frames ago. Never allocates.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        let block = self.block;
        let mut at = 0;
        while at < l.len() {
            let n = (block - self.fill).min(l.len() - at);
            for i in 0..n {
                self.window[0][block + self.fill + i] = l[at + i];
                self.window[1][block + self.fill + i] = r[at + i];
                l[at + i] = self.done[0][self.fill + i];
                r[at + i] = self.done[1][self.fill + i];
            }
            self.fill += n;
            at += n;
            if self.fill == block {
                self.run_block();
                self.fill = 0;
            }
        }
    }

    /// A whole block has arrived: transform it, multiply, and keep the result.
    fn run_block(&mut self) {
        let (block, bins, partitions) = (self.block, self.bins, self.partitions);
        self.newest = (self.newest + 1) % partitions;
        let scale = 1.0 / (2 * block) as f32;
        for c in 0..2 {
            self.time.copy_from_slice(&self.window[c]);
            let slot = &mut self.history[c][self.newest * bins..][..bins];
            let _ =
                self.forward
                    .process_with_scratch(&mut self.time, slot, &mut self.scratch_forward);
            // The next block follows this one.
            let (old, new) = self.window[c].split_at_mut(block);
            old.copy_from_slice(new);

            self.sum.fill(Complex32::default());
            for p in 0..partitions {
                let from = (self.newest + partitions - p) % partitions;
                let spectrum = &self.history[c][from * bins..][..bins];
                let ir = &self.ir[c][p * bins..][..bins];
                for ((s, x), h) in self.sum.iter_mut().zip(spectrum).zip(ir) {
                    *s += x * h;
                }
            }
            // The transform of a real signal has none of these.
            self.sum[0].im = 0.0;
            self.sum[bins - 1].im = 0.0;
            let _ = self.inverse.process_with_scratch(
                &mut self.sum,
                &mut self.time,
                &mut self.scratch_inverse,
            );
            // Overlap-save: the second half is free of wrap-around.
            for (d, t) in self.done[c].iter_mut().zip(&self.time[block..]) {
                *d = t * scale;
            }
        }
    }
}

/// A ring of frames to delay by a number of them.
struct Ring {
    buf: Vec<f32>,
    at: usize,
}

impl Ring {
    fn new(frames: usize) -> Self {
        Self {
            buf: vec![0.0; frames.max(1)],
            at: 0,
        }
    }

    /// Put `x` in and take out what went in `delay` frames ago (`delay` below its length).
    #[inline]
    fn through(&mut self, x: f32, delay: usize) -> f32 {
        let len = self.buf.len();
        self.buf[self.at] = x;
        let out = self.buf[(self.at + len - delay.min(len - 1)) % len];
        self.at = (self.at + 1) % len;
        out
    }

    fn clear(&mut self) {
        self.buf.fill(0.0);
    }
}

/// A convolution reverb: an impulse response, a delay before it and a mix with
/// the dry signal, which is delayed to match the convolver. In all the output is
/// late by [`ConvolutionReverb::latency`] frames, which a host can compensate.
pub struct ConvolutionReverb {
    convolver: Convolver,
    sample_rate: f32,
    mix: f32,
    pre_delay: usize,
    dry: [Ring; 2],
    pre: [Ring; 2],
}

impl ConvolutionReverb {
    /// See [`Convolver::new`] for the arguments. `mix` is the level of the
    /// reverb, 0 (dry) to 1 (only reverb); `pre_delay_ms` goes up to 500.
    pub fn new(
        block: usize,
        left: &[f32],
        right: &[f32],
        gain: f32,
        mix: f32,
        pre_delay_ms: f32,
        sample_rate: f32,
    ) -> Self {
        let convolver = Convolver::new(block, left, right, gain);
        let max_pre = (MAX_PRE_DELAY_SECS * sample_rate) as usize + 1;
        let mut r = Self {
            dry: [
                Ring::new(convolver.latency() + 1),
                Ring::new(convolver.latency() + 1),
            ],
            pre: [Ring::new(max_pre), Ring::new(max_pre)],
            convolver,
            sample_rate,
            mix: 0.0,
            pre_delay: 0,
        };
        r.set(mix, pre_delay_ms);
        r
    }

    /// Change the mix and the delay before the reverb. Allocation-free.
    pub fn set(&mut self, mix: f32, pre_delay_ms: f32) {
        self.mix = mix.clamp(0.0, 1.0);
        let ms = pre_delay_ms.clamp(0.0, MAX_PRE_DELAY_SECS * 1000.0);
        self.pre_delay = (ms * 0.001 * self.sample_rate) as usize;
    }

    /// Frames by which the output is late, the dry signal included.
    pub fn latency(&self) -> usize {
        self.convolver.latency()
    }

    pub fn reset(&mut self) {
        self.convolver.reset();
        for r in self.dry.iter_mut().chain(self.pre.iter_mut()) {
            r.clear();
        }
    }

    /// Process the frames of `l` and `r` (of equal length) in place. Never allocates.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        let latency = self.convolver.latency();
        let mut dry_l = [0.0f32; 64];
        let mut dry_r = [0.0f32; 64];
        let mut at = 0;
        while at < l.len() {
            let n = (l.len() - at).min(64);
            let (cl, cr) = (&mut l[at..at + n], &mut r[at..at + n]);
            for i in 0..n {
                dry_l[i] = self.dry[0].through(cl[i], latency);
                dry_r[i] = self.dry[1].through(cr[i], latency);
                cl[i] = self.pre[0].through(cl[i], self.pre_delay);
                cr[i] = self.pre[1].through(cr[i], self.pre_delay);
            }
            self.convolver.process(cl, cr);
            for i in 0..n {
                cl[i] = dry_l[i] * (1.0 - self.mix) + cl[i] * self.mix;
                cr[i] = dry_r[i] * (1.0 - self.mix) + cr[i] * self.mix;
            }
            at += n;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise that is the same every run.
    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut s = seed | 1;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                s as f32 / 2_147_483_648.0 - 1.0
            })
            .collect()
    }

    fn direct(x: &[f32], h: &[f32]) -> Vec<f32> {
        let mut y = vec![0.0f32; x.len() + h.len() - 1];
        for (i, &a) in x.iter().enumerate() {
            for (j, &b) in h.iter().enumerate() {
                y[i + j] += a * b;
            }
        }
        y
    }

    /// Feed `x` through in chunks of the given sizes, then silence for `tail` frames.
    fn run(
        c: &mut Convolver,
        x: &[f32],
        y: &[f32],
        chunks: &[usize],
        tail: usize,
    ) -> (Vec<f32>, Vec<f32>) {
        let (mut l, mut r) = (x.to_vec(), y.to_vec());
        l.extend(std::iter::repeat_n(0.0, tail));
        r.extend(std::iter::repeat_n(0.0, tail));
        let mut at = 0;
        let mut k = 0;
        while at < l.len() {
            let n = chunks[k % chunks.len()].min(l.len() - at);
            c.process(&mut l[at..at + n], &mut r[at..at + n]);
            at += n;
            k += 1;
        }
        (l, r)
    }

    #[test]
    fn a_unit_impulse_response_delays_by_the_latency() {
        let mut c = Convolver::new(256, &[1.0], &[1.0], 1.0);
        assert_eq!(c.latency(), 256);
        let x = noise(3000, 1);
        let (l, r) = run(&mut c, &x, &x, &[100, 333, 7], 512);
        for i in 0..x.len() {
            assert!((l[i + 256] - x[i]).abs() < 1e-5, "{i}");
            assert!((r[i + 256] - x[i]).abs() < 1e-5, "{i}");
        }
        assert!(l[..256].iter().all(|v| v.abs() < 1e-6));
    }

    #[test]
    fn it_matches_direct_convolution_at_any_chunk_size() {
        let h: Vec<f32> = noise(1900, 7)
            .iter()
            .enumerate()
            .map(|(i, v)| v * (-(i as f32) / 500.0).exp())
            .collect();
        let x = noise(6000, 3);
        let want = direct(&x, &h);
        for chunks in [&[512][..], &[1], &[64, 1, 200, 333], &[97]] {
            let mut c = Convolver::new(256, &h, &h, 1.0);
            let (l, _) = run(&mut c, &x, &x, chunks, h.len() + 300);
            let worst = (0..want.len())
                .map(|i| (l[i + 256] - want[i]).abs())
                .fold(0.0f32, f32::max);
            assert!(worst < 2e-4, "chunks {chunks:?}: {worst}");
        }
    }

    #[test]
    fn taps_far_into_a_long_response_come_out_at_their_places() {
        // 3 seconds at 48 kHz, taps in the first, a middle and the last partitions.
        let mut h = vec![0.0f32; 144_000];
        h[0] = 1.0;
        h[50_000] = 0.5;
        h[143_999] = -0.25;
        let mut c = Convolver::new(512, &h, &h, 1.0);
        let mut x = vec![0.0f32; 1000];
        x[10] = 1.0;
        let (l, _) = run(&mut c, &x, &x, &[512], 144_000 + 1000);
        let latency = 512;
        let at = |i: usize| l[i + latency];
        assert!((at(10) - 1.0).abs() < 1e-4);
        assert!((at(50_010) - 0.5).abs() < 1e-4);
        assert!((at(144_009) + 0.25).abs() < 1e-4);
        // Nothing elsewhere.
        let others = (0..l.len() - latency)
            .filter(|i| ![10, 50_010, 144_009].contains(i))
            .map(|i| at(i).abs())
            .fold(0.0f32, f32::max);
        assert!(others < 1e-4, "{others}");
    }

    #[test]
    fn the_two_channels_have_their_own_responses() {
        let mut c = Convolver::new(128, &[0.0, 1.0], &[0.0, 0.0, 0.5], 1.0);
        let mut x = vec![0.0f32; 600];
        x[0] = 1.0;
        let (l, r) = run(&mut c, &x, &x, &[128], 300);
        assert!((l[128 + 1] - 1.0).abs() < 1e-5 && l[128 + 2].abs() < 1e-5);
        assert!((r[128 + 2] - 0.5).abs() < 1e-5 && r[128 + 1].abs() < 1e-5);
    }

    #[test]
    fn a_normalised_response_keeps_the_level_of_noise() {
        let h: Vec<f32> = noise(9000, 11)
            .iter()
            .enumerate()
            .map(|(i, v)| 0.05 * v * (-(i as f32) / 3000.0).exp())
            .collect();
        let gain = normalising_gain(&[&h, &h]);
        let mut c = Convolver::new(256, &h, &h, gain);
        let x = noise(48_000, 5);
        let (l, _) = run(&mut c, &x, &x, &[512], 0);
        let rms = |v: &[f32]| (v.iter().map(|a| a * a).sum::<f32>() / v.len() as f32).sqrt();
        let ratio = rms(&l[20_000..]) / rms(&x[20_000..]);
        assert!((ratio - 1.0).abs() < 0.12, "{ratio}");
        assert_eq!(normalising_gain(&[&[0.0, 0.0]]), 1.0);
        assert_eq!(normalising_gain(&[]), 1.0);
    }

    #[test]
    fn the_reverb_keeps_dry_and_wet_in_step_and_mixes_them() {
        // A response that is the input again, a little quieter, a thousand frames later.
        let mut h = vec![0.0f32; 1001];
        h[1000] = 0.5;
        let mut rev = ConvolutionReverb::new(256, &h, &h, 1.0, 0.5, 0.0, 48_000.0);
        let latency = rev.latency();
        let mut l = vec![0.0f32; 4000];
        l[100] = 1.0;
        let mut r = l.clone();
        rev.process(&mut l, &mut r);
        // The dry click, then the reverb's, half each.
        assert!(
            (l[100 + latency] - 0.5).abs() < 1e-4,
            "{}",
            l[100 + latency]
        );
        assert!(
            (l[1100 + latency] - 0.25).abs() < 1e-4,
            "{}",
            l[1100 + latency]
        );
        // A pre-delay moves only the reverb.
        let mut rev = ConvolutionReverb::new(256, &h, &h, 1.0, 1.0, 10.0, 48_000.0);
        let mut l = vec![0.0f32; 4000];
        l[100] = 1.0;
        let mut r = l.clone();
        rev.process(&mut l, &mut r);
        assert!((l[100 + 480 + 1000 + 256] - 0.5).abs() < 1e-4);
        rev.reset();
        let mut z = vec![0.0f32; 512];
        let mut zr = z.clone();
        rev.process(&mut z, &mut zr);
        assert!(z.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn silence_and_a_very_short_or_empty_response_are_fine() {
        let mut c = Convolver::new(100, &[], &[], 1.0);
        assert_eq!(c.latency(), 128);
        let (mut l, mut r) = (noise(500, 2), noise(500, 3));
        c.process(&mut l, &mut r);
        assert!(l.iter().chain(&r).all(|v| v.is_finite()));
    }
}
