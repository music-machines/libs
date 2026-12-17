//! A three-band compressor: the signal is split at two frequencies with
//! Linkwitz-Riley crossovers, each band is compressed on its own, and the bands
//! are added again. With nothing compressed the output has the input's level at
//! every frequency (only its phase is turned, as by any crossover).

use crate::{Biquad, Compressor, FilterKind};

/// Bands in a [`Multiband`].
pub const MULTIBAND_BANDS: usize = 3;

/// The compressor of one band.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BandSettings {
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

impl Default for BandSettings {
    /// Does nothing.
    fn default() -> Self {
        Self {
            threshold_db: 0.0,
            ratio: 1.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            makeup_db: 0.0,
        }
    }
}

const BUTTERWORTH_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Splits one channel at a frequency: two Butterworth filters in a row each
/// way make a 24 dB per octave Linkwitz-Riley crossover, whose halves add to
/// a flat response.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Crossover {
    low: [Biquad; 2],
    high: [Biquad; 2],
}

impl Crossover {
    pub(crate) fn new(freq: f32, sample_rate: f32) -> Self {
        let lp = Biquad::new(FilterKind::LowPass, freq, BUTTERWORTH_Q, 0.0, sample_rate);
        let hp = Biquad::new(FilterKind::HighPass, freq, BUTTERWORTH_Q, 0.0, sample_rate);
        Self {
            low: [lp; 2],
            high: [hp; 2],
        }
    }

    pub(crate) fn retune(&mut self, other: &Crossover) {
        for (a, b) in self.low.iter_mut().zip(&other.low) {
            a.retune(b);
        }
        for (a, b) in self.high.iter_mut().zip(&other.high) {
            a.retune(b);
        }
    }

    pub(crate) fn reset(&mut self) {
        for f in self.low.iter_mut().chain(self.high.iter_mut()) {
            f.reset();
        }
    }

    #[inline]
    pub(crate) fn split(&mut self, x: f32) -> (f32, f32) {
        let low = self.low[0].tick(x);
        let high = self.high[0].tick(x);
        (self.low[1].tick(low), self.high[1].tick(high))
    }
}

/// The two crossovers of a channel, and the one that keeps the lowest band in
/// phase with the others.
#[derive(Clone, Copy, Debug)]
struct Splitter {
    first: Crossover,
    second: Crossover,
    /// The lowest band also passes the second crossover, whose two halves
    /// are then added, so that every band has been through both.
    align: Crossover,
}

impl Splitter {
    fn new(low_hz: f32, high_hz: f32, sample_rate: f32) -> Self {
        Self {
            first: Crossover::new(low_hz, sample_rate),
            second: Crossover::new(high_hz, sample_rate),
            align: Crossover::new(high_hz, sample_rate),
        }
    }

    fn retune(&mut self, other: &Splitter) {
        self.first.retune(&other.first);
        self.second.retune(&other.second);
        self.align.retune(&other.align);
    }

    fn reset(&mut self) {
        self.first.reset();
        self.second.reset();
        self.align.reset();
    }

    #[inline]
    fn split(&mut self, x: f32) -> [f32; MULTIBAND_BANDS] {
        let (low, rest) = self.first.split(x);
        let (mid, high) = self.second.split(rest);
        let (a, b) = self.align.split(low);
        [a + b, mid, high]
    }
}

/// A stereo multiband compressor; the two channels of a band are compressed
/// together, so the stereo image holds. Allocation-free, and adds no delay.
#[derive(Clone, Debug)]
pub struct Multiband {
    sample_rate: f32,
    splitters: [Splitter; 2],
    bands: [Compressor; MULTIBAND_BANDS],
}

fn compressor(b: &BandSettings, sample_rate: f32) -> Compressor {
    Compressor::new(
        b.threshold_db,
        b.ratio,
        b.attack_ms,
        b.release_ms,
        b.makeup_db,
        sample_rate,
    )
}

/// Keeps the crossovers below Nyquist and in order.
fn crossovers(low_hz: f32, high_hz: f32, sample_rate: f32) -> (f32, f32) {
    let top = sample_rate * 0.45;
    let low = low_hz.clamp(20.0, top * 0.5);
    (low, high_hz.clamp(low * 1.2, top))
}

impl Multiband {
    pub fn new(
        low_hz: f32,
        high_hz: f32,
        bands: &[BandSettings; MULTIBAND_BANDS],
        sample_rate: f32,
    ) -> Self {
        let (low, high) = crossovers(low_hz, high_hz, sample_rate);
        let s = Splitter::new(low, high, sample_rate);
        Self {
            sample_rate,
            splitters: [s; 2],
            bands: std::array::from_fn(|i| compressor(&bands[i], sample_rate)),
        }
    }

    /// Change the settings, keeping the filters' memory and the gain
    /// reductions, so that nothing jumps. Allocation-free.
    pub fn set(&mut self, low_hz: f32, high_hz: f32, bands: &[BandSettings; MULTIBAND_BANDS]) {
        let (low, high) = crossovers(low_hz, high_hz, self.sample_rate);
        let s = Splitter::new(low, high, self.sample_rate);
        for sp in &mut self.splitters {
            sp.retune(&s);
        }
        for (c, b) in self.bands.iter_mut().zip(bands) {
            c.retune(&compressor(b, self.sample_rate));
        }
    }

    pub fn reset(&mut self) {
        for s in &mut self.splitters {
            s.reset();
        }
        for c in &mut self.bands {
            c.reset();
        }
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let bl = self.splitters[0].split(l);
        let br = self.splitters[1].split(r);
        let (mut out_l, mut out_r) = (0.0, 0.0);
        for ((c, l), r) in self.bands.iter_mut().zip(bl).zip(br) {
            let (l, r) = c.tick(l, r);
            out_l += l;
            out_r += r;
        }
        (out_l, out_r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Sine;

    const SR: f32 = 48_000.0;

    /// RMS in dB of the left channel over the second half of `secs` seconds of
    /// `tones` (frequency, level in dB), after the effect.
    fn level_db(m: &mut Multiband, freq: f32, db: f32, secs: f32) -> f32 {
        let mut osc = Sine::new(freq, SR);
        let a = 10f32.powf(db / 20.0);
        let n = (secs * SR) as usize;
        let mut sum = 0.0f64;
        for i in 0..n {
            let x = osc.tick() * a;
            let (y, _) = m.tick(x, x);
            if i >= n / 2 {
                sum += f64::from(y) * f64::from(y);
            }
        }
        (10.0 * (sum / (n / 2) as f64 * 2.0).log10()) as f32
    }

    #[test]
    fn with_nothing_compressed_every_frequency_keeps_its_level() {
        for f in [
            30.0, 100.0, 250.0, 400.0, 1_000.0, 2_000.0, 5_000.0, 12_000.0,
        ] {
            let mut m = Multiband::new(250.0, 2_500.0, &[BandSettings::default(); 3], SR);
            let out = level_db(&mut m, f, -12.0, 1.0);
            assert!((out + 12.0).abs() < 0.15, "{f} Hz: {out}");
        }
    }

    #[test]
    fn bands_are_compressed_on_their_own() {
        let squash = BandSettings {
            threshold_db: -40.0,
            ratio: 10.0,
            attack_ms: 1.0,
            release_ms: 50.0,
            makeup_db: 0.0,
        };
        // Only the lowest band is compressed.
        let bands = [squash, BandSettings::default(), BandSettings::default()];
        let mut m = Multiband::new(250.0, 2_500.0, &bands, SR);
        let low = level_db(&mut m, 80.0, -10.0, 1.0);
        let mut m = Multiband::new(250.0, 2_500.0, &bands, SR);
        let high = level_db(&mut m, 6_000.0, -10.0, 1.0);
        // 30 dB over, 10:1: it comes down 27 dB; the highs do not move.
        assert!(low < -10.0 - 20.0, "low {low}");
        assert!((high + 10.0).abs() < 0.2, "high {high}");
        // A loud bass does not pull the highs down, as one compressor would.
        let mut osc_lo = Sine::new(80.0, SR);
        let mut osc_hi = Sine::new(6_000.0, SR);
        let mut m = Multiband::new(250.0, 2_500.0, &bands, SR);
        let mut sum = 0.0f64;
        let (mut hp, mut want) = (
            Biquad::new(FilterKind::HighPass, 4_000.0, 0.7, 0.0, SR),
            0.0f64,
        );
        for i in 0..48_000 {
            let x = osc_lo.tick() * 0.5 + osc_hi.tick() * 0.1;
            let (y, _) = m.tick(x, x);
            if i >= 24_000 {
                let h = hp.tick(y);
                sum += f64::from(h * h);
                want += f64::from((0.1f32 * 0.707).powi(2));
            } else {
                hp.tick(y);
            }
        }
        let ratio = (sum / want).sqrt();
        assert!((ratio - 1.0).abs() < 0.15, "{ratio}");
    }

    #[test]
    fn changing_settings_while_running_stays_finite_and_smooth() {
        let mut m = Multiband::new(200.0, 3_000.0, &[BandSettings::default(); 3], SR);
        let mut osc = Sine::new(500.0, SR);
        let mut last = 0.0f32;
        let mut biggest_jump = 0.0f32;
        for i in 0..96_000 {
            if i % 4_800 == 0 {
                let t = (i / 4_800) as f32;
                let b = BandSettings {
                    threshold_db: -20.0 - t,
                    ratio: 2.0 + t * 0.3,
                    ..BandSettings::default()
                };
                m.set(150.0 + t * 20.0, 2_000.0 + t * 100.0, &[b; 3]);
            }
            let (y, _) = m.tick(osc.tick() * 0.5, 0.0);
            assert!(y.is_finite() && y.abs() < 2.0);
            biggest_jump = biggest_jump.max((y - last).abs());
            last = y;
        }
        assert!(biggest_jump < 0.2, "{biggest_jump}");
    }
}
