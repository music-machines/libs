//! A de-esser: turns down the part of the signal above a frequency when it
//! gets loud, which is where the "s" and "t" of a voice are, and leaves the rest
//! alone. The split is a Linkwitz-Riley crossover, so below the threshold the
//! output has the input's level at every frequency (its phase is turned, as by
//! any crossover).

use crate::multiband::Crossover;
#[cfg(test)]
use crate::{Biquad, FilterKind};

/// Splits the signal at `freq_hz`, and compresses the part above it, which
/// the detector listens to as well. Stereo-linked, so a voice stays in place.
/// Adds no delay.
#[derive(Clone, Copy, Debug)]
pub struct DeEsser {
    sample_rate: f32,
    threshold_db: f32,
    slope: f32,
    range_db: f32,
    split: [Crossover; 2],
    attack: f32,
    release: f32,
    /// The peak level of the highs, which falls away over a couple of milliseconds.
    peak: f32,
    peak_fall: f32,
    /// How far the highs are turned down now, in dB.
    reduction_db: f32,
}

impl DeEsser {
    pub fn new(
        freq_hz: f32,
        threshold_db: f32,
        ratio: f32,
        range_db: f32,
        sample_rate: f32,
    ) -> Self {
        let coef = |ms: f32| (-1.0 / (ms * 0.001 * sample_rate)).exp();
        let mut d = Self {
            sample_rate,
            threshold_db,
            slope: 0.0,
            range_db,
            split: [Crossover::new(6_000.0, sample_rate); 2],
            // Quick enough to catch an "s", slow enough not to buzz.
            attack: coef(0.4),
            release: coef(40.0),
            peak: 0.0,
            peak_fall: coef(2.0),
            reduction_db: 0.0,
        };
        d.set(freq_hz, threshold_db, ratio, range_db);
        d
    }

    /// Change the settings, keeping the filters' memory and how far it is
    /// turned down. Allocation-free.
    pub fn set(&mut self, freq_hz: f32, threshold_db: f32, ratio: f32, range_db: f32) {
        let f = freq_hz.clamp(500.0, self.sample_rate * 0.45);
        let new = Crossover::new(f, self.sample_rate);
        for c in &mut self.split {
            c.retune(&new);
        }
        self.threshold_db = threshold_db;
        self.slope = 1.0 - 1.0 / ratio.max(1.0);
        self.range_db = range_db.max(0.0);
    }

    pub fn reset(&mut self) {
        for c in &mut self.split {
            c.reset();
        }
        self.reduction_db = 0.0;
        self.peak = 0.0;
    }

    /// How far the highs are turned down at the moment, in dB.
    pub fn reduction_db(&self) -> f32 {
        self.reduction_db
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (low_l, hl) = self.split[0].split(l);
        let (low_r, hr) = self.split[1].split(r);
        self.peak = hl.abs().max(hr.abs()).max(self.peak * self.peak_fall);
        let level_db = 20.0 * (self.peak + 1e-9).log10();
        let target = ((level_db - self.threshold_db).max(0.0) * self.slope).min(self.range_db);
        let c = if target > self.reduction_db {
            self.attack
        } else {
            self.release
        };
        self.reduction_db = c * self.reduction_db + (1.0 - c) * target;
        let g = 10f32.powf(-self.reduction_db / 20.0);
        (low_l + hl * g, low_r + hr * g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Sine;

    const SR: f32 = 48_000.0;

    /// The level in dB of each of two tones in the output, mixed at `lo_db` and `hi_db`.
    fn run(d: &mut DeEsser, lo_db: f32, hi_db: f32) -> (f32, f32) {
        let (mut lo, mut hi) = (Sine::new(200.0, SR), Sine::new(12_000.0, SR));
        let (a, b) = (10f32.powf(lo_db / 20.0), 10f32.powf(hi_db / 20.0));
        let n = 48_000;
        let (mut p_lo, mut p_hi) = (0.0f64, 0.0f64);
        // Split the output back into the two tones to measure each.
        let mut split_lo = Biquad::new(FilterKind::LowPass, 1_000.0, 0.7, 0.0, SR);
        let mut split_hi = Biquad::new(FilterKind::HighPass, 4_000.0, 0.7, 0.0, SR);
        for i in 0..n {
            let x = lo.tick() * a + hi.tick() * b;
            let (y, _) = d.tick(x, x);
            let (yl, yh) = (split_lo.tick(y), split_hi.tick(y));
            if i >= n / 2 {
                p_lo += f64::from(yl * yl);
                p_hi += f64::from(yh * yh);
            }
        }
        let db = |p: f64| 10.0 * (p / (n / 2) as f64 * 2.0).log10() as f32;
        (db(p_lo) as f32, db(p_hi) as f32)
    }

    #[test]
    fn it_turns_down_the_highs_by_the_ratio_and_leaves_the_voice() {
        let mut d = DeEsser::new(5_000.0, -30.0, 4.0, 24.0, SR);
        let (lo, hi) = run(&mut d, -20.0, -10.0);
        // About 20 dB over the threshold at 4:1: about 15 dB down, less what the crossover lets through.
        assert!((lo + 20.0).abs() < 0.5, "voice {lo}");
        assert!((hi + 10.0 + 14.0).abs() < 2.0, "highs {hi}");
    }

    #[test]
    fn it_never_turns_down_by_more_than_the_range() {
        let mut d = DeEsser::new(5_000.0, -50.0, 20.0, 6.0, SR);
        let (_, hi) = run(&mut d, -60.0, -10.0);
        assert!((hi + 10.0 + 6.0).abs() < 1.0, "{hi}");
        assert!(d.reduction_db() <= 6.0 + 1e-3);
    }

    #[test]
    fn below_the_threshold_it_does_nothing() {
        let mut d = DeEsser::new(5_000.0, -20.0, 4.0, 24.0, SR);
        let (lo, hi) = run(&mut d, -20.0, -35.0);
        assert!((lo + 20.0).abs() < 0.2, "{lo}");
        assert!((hi + 35.0).abs() < 0.3, "{hi}");
    }

    #[test]
    fn changing_settings_keeps_it_stable() {
        let mut d = DeEsser::new(5_000.0, -30.0, 4.0, 12.0, SR);
        let mut osc = Sine::new(7_000.0, SR);
        for i in 0..96_000 {
            if i % 1_000 == 0 {
                d.set(3_000.0 + (i / 1_000) as f32 * 50.0, -40.0, 6.0, 18.0);
            }
            let (y, _) = d.tick(osc.tick() * 0.5, 0.0);
            assert!(y.is_finite() && y.abs() <= 0.6);
        }
    }
}
