//! The spectrogram framing HTDemucs ONNX graphs expect outside the graph.
//!
//! Follows Demucs' own `_spec` / `_ispec`: reflect-pad, a centered normalized STFT, drop the top
//! frequency bin and keep a fixed frame window. The graph takes the real and imaginary parts as two
//! `[2, 2048, T]` tensors per call and returns spectrograms to put back through [`DemucsStft::ispec`].

use rustfft::num_complex::Complex32;

use crate::stft::{reflect_pad, Spectrogram, Stft};

/// Frequency bins the graph sees (the top, Nyquist bin is dropped).
pub const BINS: usize = 2048;

pub struct DemucsStft {
    stft: Stft,
    n_fft: usize,
    hop: usize,
}

/// One channel's spectrogram as `[bin][frame]` real and imaginary planes (row-major, `BINS * frames`).
#[derive(Clone, Debug, PartialEq)]
pub struct Planes {
    pub frames: usize,
    pub re: Vec<f32>,
    pub im: Vec<f32>,
}

impl DemucsStft {
    /// `n_fft = 4096` and `hop = 1024` for HTDemucs.
    pub fn new(n_fft: usize, hop: usize) -> Self {
        assert_eq!(n_fft / 2, BINS, "the graph layout assumes n_fft / 2 bins");
        Self {
            stft: Stft::hann(n_fft, hop, true),
            n_fft,
            hop,
        }
    }

    fn pad(&self) -> usize {
        self.hop / 2 * 3
    }

    /// Frames for `samples` of audio: `ceil(samples / hop)`.
    pub fn frames(&self, samples: usize) -> usize {
        samples.div_ceil(self.hop)
    }

    /// Spectrogram for one channel of exactly the segment length.
    pub fn spec(&self, x: &[f32]) -> Planes {
        let le = self.frames(x.len());
        let pad = self.pad();
        let padded = reflect_pad(x, pad, pad + le * self.hop - x.len());
        let spec = self.stft.forward(&padded);
        let mut re = vec![0.0; BINS * le];
        let mut im = vec![0.0; BINS * le];
        for t in 0..le {
            // Keep frames 2..2 + le, and bins 0..BINS.
            let frame = &spec[2 + t];
            for k in 0..BINS {
                re[k * le + t] = frame[k].re;
                im[k * le + t] = frame[k].im;
            }
        }
        Planes {
            frames: le,
            re,
            im,
        }
    }

    /// Inverse of [`spec`](Self::spec): back to `samples` of audio.
    pub fn ispec(&self, p: &Planes, samples: usize) -> Vec<f32> {
        let le = p.frames;
        let pad = self.pad();
        let zero = Complex32::new(0.0, 0.0);
        let mut spec: Spectrogram = Vec::with_capacity(le + 4);
        let blank = vec![zero; BINS + 1];
        spec.push(blank.clone());
        spec.push(blank.clone());
        for t in 0..le {
            let mut frame = vec![zero; BINS + 1];
            for k in 0..BINS {
                frame[k] = Complex32::new(p.re[k * le + t], p.im[k * le + t]);
            }
            spec.push(frame);
        }
        spec.push(blank.clone());
        spec.push(blank);
        let total = le * self.hop + 2 * pad;
        let x = self.stft.inverse(&spec, total);
        let _ = self.n_fft;
        x[pad..pad + samples].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_then_ispec_reconstructs_the_segment() {
        let d = DemucsStft::new(4096, 1024);
        // Not a multiple of the hop, like the real 343,980-sample segment.
        let n = 20_000;
        let x: Vec<f32> = (0..n)
            .map(|i| (i as f32 * 0.05).sin() * 0.5 + (i as f32 * 0.9).sin() * 0.2)
            .collect();
        let p = d.spec(&x);
        assert_eq!(p.frames, 20);
        let y = d.ispec(&p, n);
        // Demucs crops two frames from each end of the spectrogram, so the first and last
        // couple of thousand samples are only partly covered (the model's time branch fills
        // that in). The interior must come back; only the dropped Nyquist bin costs a little.
        let edge = 3_000;
        let err = (edge..n - edge)
            .map(|i| (x[i] - y[i]).abs())
            .fold(0.0, f32::max);
        assert!(err < 2e-3, "max interior error {err}");
    }

    #[test]
    fn real_segment_geometry() {
        let d = DemucsStft::new(4096, 1024);
        assert_eq!(d.frames(343_980), 336);
    }
}
