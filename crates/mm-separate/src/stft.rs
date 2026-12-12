//! A torch-compatible STFT and inverse, in plain f32 Rust.
//!
//! Matches `torch.stft(n_fft, hop, window=hann(n_fft), center=True, pad_mode="reflect",
//! normalized=...)` and `torch.istft` with the same arguments. The spectrum has `n_fft / 2 + 1`
//! bins per frame.

use std::f32::consts::PI;
use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

/// A planned transform for one `n_fft`, `hop` and window. Reuse it across calls.
pub struct Stft {
    n_fft: usize,
    hop: usize,
    window: Vec<f32>,
    normalized: bool,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
}

/// Frames of `n_fft / 2 + 1` complex bins, `frames[t][bin]`.
pub type Spectrogram = Vec<Vec<Complex32>>;

impl Stft {
    /// A periodic Hann window of length `n_fft`, like `torch.hann_window`.
    pub fn hann(n_fft: usize, hop: usize, normalized: bool) -> Self {
        let window = (0..n_fft)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / n_fft as f32).cos())
            .collect();
        let mut planner = FftPlanner::new();
        Self {
            n_fft,
            hop,
            window,
            normalized,
            forward: planner.plan_fft_forward(n_fft),
            inverse: planner.plan_fft_inverse(n_fft),
        }
    }

    pub fn n_fft(&self) -> usize {
        self.n_fft
    }

    pub fn hop(&self) -> usize {
        self.hop
    }

    /// Frames produced for `len` samples (`center = True`).
    pub fn frames_for(&self, len: usize) -> usize {
        len / self.hop + 1
    }

    /// Centered STFT: `x` is reflect-padded by `n_fft / 2` on both sides first.
    pub fn forward(&self, x: &[f32]) -> Spectrogram {
        let pad = self.n_fft / 2;
        let padded = reflect_pad(x, pad, pad);
        let bins = self.n_fft / 2 + 1;
        let scale = if self.normalized {
            1.0 / (self.n_fft as f32).sqrt()
        } else {
            1.0
        };
        let mut buf = vec![Complex32::new(0.0, 0.0); self.n_fft];
        (0..self.frames_for(x.len()))
            .map(|t| {
                let start = t * self.hop;
                for (k, b) in buf.iter_mut().enumerate() {
                    *b = Complex32::new(padded[start + k] * self.window[k], 0.0);
                }
                self.forward.process(&mut buf);
                buf[..bins].iter().map(|c| c * scale).collect()
            })
            .collect()
    }

    /// Inverse of [`forward`](Self::forward): overlap-add with window-squared normalisation,
    /// dropping the `n_fft / 2` centring pad from the start. `length` samples are returned.
    pub fn inverse(&self, spec: &Spectrogram, length: usize) -> Vec<f32> {
        let n = self.n_fft;
        let pad = n / 2;
        let total = (spec.len().max(1) - 1) * self.hop + n;
        let mut out = vec![0.0f32; total];
        let mut env = vec![0.0f32; total];
        let scale = if self.normalized {
            (n as f32).sqrt() / n as f32
        } else {
            1.0 / n as f32
        };
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        for (t, frame) in spec.iter().enumerate() {
            let bins = n / 2 + 1;
            buf[0] = Complex32::new(frame[0].re, 0.0);
            for k in 1..n / 2 {
                buf[k] = frame[k];
                buf[n - k] = frame[k].conj();
            }
            buf[n / 2] = Complex32::new(frame[bins - 1].re, 0.0);
            self.inverse.process(&mut buf);
            let start = t * self.hop;
            for k in 0..n {
                let w = self.window[k];
                out[start + k] += buf[k].re * scale * w;
                env[start + k] += w * w;
            }
        }
        (pad..pad + length)
            .map(|i| {
                if i < total && env[i] > 1e-11 {
                    out[i] / env[i]
                } else {
                    0.0
                }
            })
            .collect()
    }
}

/// Reflect-pad (edge sample not repeated), like `torch.nn.functional.pad(mode="reflect")`.
pub fn reflect_pad(x: &[f32], left: usize, right: usize) -> Vec<f32> {
    let n = x.len();
    assert!(n > 1, "need at least 2 samples to reflect");
    let reflect = |i: isize| -> f32 {
        let period = 2 * (n as isize - 1);
        let mut j = i.rem_euclid(period);
        if j >= n as isize {
            j = period - j;
        }
        x[j as usize]
    };
    (-(left as isize)..(n + right) as isize)
        .map(reflect)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (i as f32 * 0.37).sin() + 0.3 * ((i * i % 17) as f32 - 8.0) / 8.0)
            .collect()
    }

    #[test]
    fn round_trips_both_normalizations() {
        for normalized in [false, true] {
            let s = Stft::hann(256, 64, normalized);
            let x = signal(1000);
            let spec = s.forward(&x);
            assert_eq!(spec.len(), s.frames_for(1000));
            let y = s.inverse(&spec, x.len());
            let err = x
                .iter()
                .zip(&y)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0, f32::max);
            assert!(err < 1e-4, "normalized={normalized} err={err}");
        }
    }

    #[test]
    fn matches_a_direct_dft_of_one_frame() {
        let s = Stft::hann(16, 4, true);
        let x = signal(64);
        let spec = s.forward(&x);
        // Frame 3 starts at 12 in the padded signal (pad = 8), i.e. x index 4.
        let padded = reflect_pad(&x, 8, 8);
        for k in [0usize, 1, 5, 8] {
            let mut acc = Complex32::new(0.0, 0.0);
            for i in 0..16 {
                let w = 0.5 - 0.5 * (2.0 * PI * i as f32 / 16.0).cos();
                let a = -2.0 * PI * (k * i) as f32 / 16.0;
                acc += Complex32::new(a.cos(), a.sin()) * (padded[12 + i] * w);
            }
            acc /= 4.0; // 1/sqrt(16)
            assert!((acc - spec[3][k]).norm() < 1e-4, "bin {k}");
        }
    }

    #[test]
    fn reflect_pad_matches_torch() {
        assert_eq!(
            reflect_pad(&[1.0, 2.0, 3.0, 4.0], 3, 2),
            vec![4.0, 3.0, 2.0, 1.0, 2.0, 3.0, 4.0, 3.0, 2.0]
        );
    }
}
