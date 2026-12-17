//! Reducing audio to fewer bits without the harshness of plain rounding.
//!
//! Rounding a quiet signal to a coarse grid makes an error that follows the
//! signal, heard as distortion. Dither adds a little noise first so the error
//! is noise instead, whatever the signal. [`Dither`] works on the integer grid
//! of a bit depth and is allocation-free, and deterministic: the same audio
//! always gives the same bits.

/// What is added before rounding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DitherKind {
    /// Plain rounding.
    #[default]
    None,
    /// Triangular noise of two steps each way: the error is steady noise,
    /// unrelated to the signal, and the mean of the output is unbiased.
    Triangular,
    /// Triangular noise, with the error fed back so that it moves to high
    /// frequencies, where hearing is dullest, and out of the middle of the
    /// spectrum. Louder in total, quieter where it is heard.
    NoiseShaped,
}

/// A quantiser to `bits` bits, for stereo.
#[derive(Clone, Debug)]
pub struct Dither {
    kind: DitherKind,
    /// Steps from zero to full scale: 2^(bits-1).
    scale: f32,
    seed: [u32; 2],
    /// The last two errors of each channel, for shaping.
    error: [[f32; 2]; 2],
}

impl Dither {
    /// A quantiser to `bits` bits (8 to 24), signed, with full scale at ±1.
    pub fn new(kind: DitherKind, bits: u32) -> Self {
        let bits = bits.clamp(8, 24);
        let mut d = Self {
            kind,
            scale: (1u32 << (bits - 1)) as f32,
            seed: [0; 2],
            error: [[0.0; 2]; 2],
        };
        d.reset();
        d
    }

    /// Start the noise and the error over, as at the start of a file.
    pub fn reset(&mut self) {
        self.seed = [0x9E37_79B9, 0x85EB_CA6B];
        self.error = [[0.0; 2]; 2];
    }

    /// Steps from zero to full scale.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    #[inline]
    fn noise(&mut self, channel: usize) -> f32 {
        let next = |s: &mut u32| {
            // xorshift32.
            *s ^= *s << 13;
            *s ^= *s >> 17;
            *s ^= *s << 5;
            *s
        };
        let s = &mut self.seed[channel];
        // Each is uniform in [-0.5, 0.5); their sum is triangular over two steps.
        let a = next(s) as f32 / 4_294_967_296.0 - 0.5;
        let b = next(s) as f32 / 4_294_967_296.0 - 0.5;
        a + b
    }

    /// Quantise one sample of `channel` (0 or 1) to the integer grid, from
    /// -2^(bits-1) to 2^(bits-1) - 1. Samples past full scale clip.
    #[inline]
    pub fn quantise(&mut self, channel: usize, x: f32) -> i32 {
        let channel = channel & 1;
        let top = self.scale - 1.0;
        let x = if x.is_finite() { x } else { 0.0 } * self.scale;
        // `target` is what the output is meant to be before noise is added.
        let mut target = x;
        if self.kind == DitherKind::NoiseShaped {
            // The noise transfer function is (1 - z^-1)^2: nothing at low
            // frequencies, more at the top.
            let [e1, e2] = self.error[channel];
            target = x - 2.0 * e1 + e2;
        }
        let wanted = match self.kind {
            DitherKind::None => target,
            _ => target + self.noise(channel),
        };
        let q = wanted.round().clamp(-self.scale, top);
        if self.kind == DitherKind::NoiseShaped {
            // Everything this step added to the target, noise and rounding.
            // After clipping the error is kept within bounds, or it would grow
            // without end.
            let e = (q - target).clamp(-2.0, 2.0);
            let before = self.error[channel][0];
            self.error[channel] = [e, before];
        }
        q as i32
    }

    /// [`Dither::quantise`], as the float that is that step of the grid.
    #[inline]
    pub fn quantise_f32(&mut self, channel: usize, x: f32) -> f32 {
        self.quantise(channel, x) as f32 / self.scale
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    /// Power of `x` at frequencies in `lo..hi` Hz, by direct summation.
    fn band_power(x: &[f32], rate: f64, lo: f64, hi: f64) -> f64 {
        let n = x.len();
        let mut total = 0.0;
        let mut f = lo;
        while f < hi {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, &v) in x.iter().enumerate() {
                let p = 2.0 * PI * f * i as f64 / rate;
                re += f64::from(v) * p.cos();
                im -= f64::from(v) * p.sin();
            }
            total += (re * re + im * im) / (n * n) as f64;
            f += rate / n as f64 * 4.0;
        }
        total
    }

    fn error_of(kind: DitherKind, bits: u32, x: &[f32]) -> Vec<f32> {
        let mut d = Dither::new(kind, bits);
        x.iter()
            .map(|&v| d.quantise_f32(0, v) - v)
            .collect::<Vec<_>>()
    }

    #[test]
    fn plain_rounding_lands_on_the_grid_and_clips() {
        let mut d = Dither::new(DitherKind::None, 16);
        assert_eq!(d.quantise(0, 0.0), 0);
        assert_eq!(d.quantise(0, 0.5), 16384);
        assert_eq!(d.quantise(0, -0.5), -16384);
        assert_eq!(d.quantise(0, 1.0), 32767);
        assert_eq!(d.quantise(0, -3.0), -32768);
        assert_eq!(d.quantise(0, f32::NAN), 0);
        assert_eq!(d.quantise_f32(0, 0.25), 0.25);
    }

    #[test]
    fn dither_is_repeatable() {
        let x: Vec<f32> = (0..2000).map(|i| (i as f32 * 0.01).sin() * 0.001).collect();
        for kind in [DitherKind::Triangular, DitherKind::NoiseShaped] {
            assert_eq!(error_of(kind, 16, &x), error_of(kind, 16, &x));
        }
    }

    #[test]
    fn dither_keeps_what_is_below_a_step_where_rounding_loses_it() {
        // A tone of a quarter step, 16 bits: rounding gives silence.
        let step = 1.0 / 32768.0;
        let x: Vec<f32> = (0..48_000)
            .map(|i| 0.25 * step * (2.0 * PI * 1000.0 * f64::from(i) / 48_000.0).sin() as f32)
            .collect();
        let mut plain = Dither::new(DitherKind::None, 16);
        assert!(x.iter().all(|&v| plain.quantise(0, v) == 0));
        let mut d = Dither::new(DitherKind::Triangular, 16);
        let out: Vec<f32> = x.iter().map(|&v| d.quantise_f32(0, v)).collect();
        // The tone is in the output, through the noise: correlate with it.
        let dot: f64 = out
            .iter()
            .zip(&x)
            .map(|(&a, &b)| f64::from(a) * f64::from(b))
            .sum();
        let own: f64 = x.iter().map(|&b| f64::from(b) * f64::from(b)).sum();
        assert!((dot / own - 1.0).abs() < 0.15, "{}", dot / own);
    }

    #[test]
    fn triangular_error_is_steady_noise_of_a_third_of_a_step_squared_ish() {
        // A constant between grid steps: the error is the same noise whatever it is.
        let step = 1.0 / 32768.0;
        for offset in [0.0, 0.3, 0.5] {
            let x = vec![(100.0 + offset) * step; 50_000];
            let e = error_of(DitherKind::Triangular, 16, &x);
            let n = e.len() as f64;
            let mean = e.iter().map(|&v| f64::from(v / step)).sum::<f64>() / n;
            let power = e.iter().map(|&v| f64::from(v / step).powi(2)).sum::<f64>() / n;
            assert!(mean.abs() < 0.02, "offset {offset}: mean {mean}");
            // 1/12 for the rounding plus 1/6 for two uniform noises: a quarter.
            assert!(
                (power - 0.25).abs() < 0.02,
                "offset {offset}: power {power}"
            );
        }
        // Rounding alone is biased for the same constants.
        let x = vec![100.3 * step; 1000];
        let e = error_of(DitherKind::None, 16, &x);
        assert!((f64::from(e[0] / step) + 0.3).abs() < 0.01);
    }

    #[test]
    fn shaping_moves_the_noise_up_in_frequency() {
        let rate = 48_000.0;
        // A full-scale-ish tone, so the error is noise-like.
        let x: Vec<f32> = (0..4096)
            .map(|i| (0.3 * (2.0 * PI * 997.0 * f64::from(i) / rate).sin()) as f32)
            .collect();
        let flat = error_of(DitherKind::Triangular, 16, &x);
        let shaped = error_of(DitherKind::NoiseShaped, 16, &x);
        let low = |e: &[f32]| band_power(e, rate, 100.0, 5_000.0);
        let high = |e: &[f32]| band_power(e, rate, 16_000.0, 23_000.0);
        let db = |a: f64, b: f64| 10.0 * (a / b).log10();
        // Much quieter where hearing is keenest, louder at the top.
        assert!(
            db(low(&shaped), low(&flat)) < -10.0,
            "{}",
            db(low(&shaped), low(&flat))
        );
        assert!(
            db(high(&shaped), high(&flat)) > 5.0,
            "{}",
            db(high(&shaped), high(&flat))
        );
    }

    #[test]
    fn full_scale_stays_stable_when_shaped() {
        let mut d = Dither::new(DitherKind::NoiseShaped, 16);
        for i in 0..100_000 {
            let x = if i % 7 < 4 { 2.0 } else { -2.0 };
            let q = d.quantise(i & 1, x);
            assert!((-32768..=32767).contains(&q));
        }
        // And it comes back to exact once the input is calm.
        let tail: Vec<i32> = (0..50).map(|_| d.quantise(0, 0.0)).collect();
        assert!(tail.iter().skip(10).all(|q| q.abs() <= 4), "{tail:?}");
    }
}
