//! Loudness measurement after ITU-R BS.1770-4 and EBU R128: momentary (400 ms),
//! short-term (3 s) and gated integrated loudness in LUFS, and true peak.
//!
//! [`Loudness::new`] allocates (the gating histogram); everything after that,
//! including [`Loudness::process`], does not, so a meter can run on the audio
//! thread. Silence reads as [`f32::NEG_INFINITY`].

use std::f64::consts::PI;

/// Length of one step of the measurement, 100 ms: every window is a whole number of them.
const STEP_MS: u32 = 100;
/// Steps in the momentary window (400 ms).
const MOMENTARY_STEPS: usize = 4;
/// Steps in the short-term window (3 s).
const SHORT_STEPS: usize = 30;
/// Blocks quieter than this never count towards the integrated loudness.
const ABSOLUTE_GATE: f64 = -70.0;
/// Blocks this far under the loudness of those above the absolute gate are left out too.
const RELATIVE_GATE: f64 = -10.0;
/// The histogram holds block loudnesses from the absolute gate up in this resolution (LU).
const BIN_LU: f64 = 0.01;
/// Up to +30 LUFS; louder blocks count in the last bin.
const BINS: usize = ((30.0 - ABSOLUTE_GATE) / BIN_LU) as usize;
/// BS.1770's offset, which makes a 997 Hz sine of -23 dBFS in both channels read -23 LUFS.
const OFFSET: f64 = -0.691;

/// Samples taken in between the input's, for the true peak.
const OVERSAMPLE: usize = 4;
/// Input samples each interpolated one looks at.
const TAPS_PER_PHASE: usize = 12;

#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    #[inline]
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The two filters of K-weighting for `rate`: a high shelf, then a high-pass.
fn k_weighting(rate: f64) -> [Biquad; 2] {
    // The head-related shelf.
    let (f0, gain_db, q) = (
        1_681.974_450_955_533,
        3.999_843_853_973_347,
        0.707_175_236_955_419_6,
    );
    let k = (PI * f0 / rate).tan();
    let vh = 10f64.powf(gain_db / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad {
        b: [
            (vh + vb * k / q + k * k) / a0,
            2.0 * (k * k - vh) / a0,
            (vh - vb * k / q + k * k) / a0,
        ],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    // The revised low-frequency B curve.
    let (f0, q) = (38.135_470_876_024_44, 0.500_327_037_323_877_3);
    let k = (PI * f0 / rate).tan();
    let a0 = 1.0 + k / q + k * k;
    let high_pass = Biquad {
        b: [1.0, -2.0, 1.0],
        a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
        z: [0.0; 2],
    };
    [shelf, high_pass]
}

/// Interpolates by [`OVERSAMPLE`] with a windowed sinc, to find peaks that fall between samples.
#[derive(Clone, Debug)]
struct PeakFinder {
    /// `phases[p][k]` weighs the input sample `k` before the newest.
    phases: [[f32; TAPS_PER_PHASE]; OVERSAMPLE],
    history: [f32; TAPS_PER_PHASE],
    at: usize,
}

impl PeakFinder {
    fn new() -> Self {
        let len = OVERSAMPLE * TAPS_PER_PHASE;
        let centre = (len / 2) as f64;
        let mut phases = [[0.0; TAPS_PER_PHASE]; OVERSAMPLE];
        for j in 0..len {
            let t = (j as f64 - centre) / OVERSAMPLE as f64;
            let sinc = if t == 0.0 {
                1.0
            } else {
                (PI * t).sin() / (PI * t)
            };
            // Blackman-Harris, across the whole filter.
            let w = (j as f64 + 0.5) / len as f64 * 2.0 * PI;
            let window =
                0.35875 - 0.48829 * w.cos() + 0.14128 * (2.0 * w).cos() - 0.01168 * (3.0 * w).cos();
            phases[j % OVERSAMPLE][j / OVERSAMPLE] = (sinc * window) as f32;
        }
        Self {
            phases,
            history: [0.0; TAPS_PER_PHASE],
            at: 0,
        }
    }

    fn reset(&mut self) {
        self.history = [0.0; TAPS_PER_PHASE];
        self.at = 0;
    }

    /// The largest magnitude among the input sample and those interpolated after it.
    #[inline]
    fn push(&mut self, x: f32) -> f32 {
        self.at = (self.at + 1) % TAPS_PER_PHASE;
        self.history[self.at] = x;
        let mut peak = x.abs();
        for phase in &self.phases {
            let mut y = 0.0;
            for (k, w) in phase.iter().enumerate() {
                y += w * self.history[(self.at + TAPS_PER_PHASE - k) % TAPS_PER_PHASE];
            }
            peak = peak.max(y.abs());
        }
        peak
    }
}

/// What a whole recording measures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measurement {
    /// Gated, in LUFS.
    pub integrated: f32,
    /// The loudest momentary (400 ms) reading, in LUFS.
    pub momentary_max: f32,
    /// The loudest short-term (3 s) reading, in LUFS.
    pub short_term_max: f32,
    /// The highest sample value, after interpolating between samples, linear.
    pub true_peak: f32,
}

impl Measurement {
    /// [`Measurement::true_peak`] in dBTP.
    pub fn true_peak_db(&self) -> f32 {
        to_db(self.true_peak)
    }
}

/// A stereo loudness meter.
#[derive(Clone, Debug)]
pub struct Loudness {
    step_frames: usize,
    filters: [[Biquad; 2]; 2],
    peaks: [PeakFinder; 2],
    /// Weighted squares of the step being collected.
    sum: f64,
    in_step: usize,
    /// Mean energy of the last [`SHORT_STEPS`] steps, as a ring.
    steps: [f64; SHORT_STEPS],
    done: usize,
    /// Per bin: how many gating blocks, and their energy added.
    bins: Box<[(u32, f64)]>,
    /// [`Loudness::integrated`], worked out when a block is added to the histogram.
    integrated: f32,
    true_peak: f32,
    momentary_max: f64,
    short_term_max: f64,
}

impl Loudness {
    /// A meter for audio at `sample_rate`. Allocates.
    pub fn new(sample_rate: u32) -> Self {
        let rate = f64::from(sample_rate.max(8_000));
        let weighting = k_weighting(rate);
        Self {
            step_frames: ((rate * f64::from(STEP_MS) / 1000.0).round() as usize).max(1),
            filters: [weighting, weighting],
            peaks: [PeakFinder::new(), PeakFinder::new()],
            sum: 0.0,
            in_step: 0,
            steps: [0.0; SHORT_STEPS],
            done: 0,
            bins: vec![(0, 0.0); BINS].into_boxed_slice(),
            integrated: f32::NEG_INFINITY,
            true_peak: 0.0,
            momentary_max: 0.0,
            short_term_max: 0.0,
        }
    }

    /// Forget everything measured.
    pub fn reset(&mut self) {
        for f in self.filters.iter_mut().flatten() {
            f.z = [0.0; 2];
        }
        for p in &mut self.peaks {
            p.reset();
        }
        self.sum = 0.0;
        self.in_step = 0;
        self.steps = [0.0; SHORT_STEPS];
        self.done = 0;
        self.bins.fill((0, 0.0));
        self.integrated = f32::NEG_INFINITY;
        self.true_peak = 0.0;
        self.momentary_max = 0.0;
        self.short_term_max = 0.0;
    }

    /// Measure the next frames of `l` and `r` (of equal length). Never allocates.
    pub fn process(&mut self, l: &[f32], r: &[f32]) {
        for (&l, &r) in l.iter().zip(r) {
            for (c, x) in [l, r].into_iter().enumerate() {
                // Non-finite samples would poison every later reading.
                let x = if x.is_finite() { x } else { 0.0 };
                self.true_peak = self.true_peak.max(self.peaks[c].push(x));
                let mut y = f64::from(x);
                for f in &mut self.filters[c] {
                    y = f.tick(y);
                }
                self.sum += y * y;
            }
            self.in_step += 1;
            if self.in_step == self.step_frames {
                self.finish_step();
            }
        }
    }

    fn finish_step(&mut self) {
        self.steps[self.done % SHORT_STEPS] = self.sum / self.step_frames as f64;
        self.sum = 0.0;
        self.in_step = 0;
        self.done += 1;
        if self.done >= MOMENTARY_STEPS {
            let e = self.window(MOMENTARY_STEPS);
            self.momentary_max = self.momentary_max.max(e);
            // Each 400 ms block, 75% overlapping the last, is one to gate.
            let loud = energy_to_lufs(e);
            if loud > ABSOLUTE_GATE {
                let bin = (((loud - ABSOLUTE_GATE) / BIN_LU) as usize).min(BINS - 1);
                self.bins[bin].0 += 1;
                self.bins[bin].1 += e;
                self.integrated = self.gated();
            }
        }
        if self.done >= SHORT_STEPS {
            self.short_term_max = self.short_term_max.max(self.window(SHORT_STEPS));
        }
    }

    /// Mean energy of the last `n` steps (fewer, before there are that many).
    fn window(&self, n: usize) -> f64 {
        let n = n.min(self.done);
        if n == 0 {
            return 0.0;
        }
        let sum: f64 = (0..n)
            .map(|i| self.steps[(self.done - 1 - i) % SHORT_STEPS])
            .sum();
        sum / n as f64
    }

    /// The last 400 ms, in LUFS.
    pub fn momentary(&self) -> f32 {
        energy_to_lufs(self.window(MOMENTARY_STEPS)) as f32
    }

    /// The last 3 s, in LUFS.
    pub fn short_term(&self) -> f32 {
        energy_to_lufs(self.window(SHORT_STEPS)) as f32
    }

    /// Everything since the start or [`Loudness::reset`], gated, in LUFS. Reads
    /// negative infinity until there is a block louder than the gates.
    pub fn integrated(&self) -> f32 {
        self.integrated
    }

    fn gated(&self) -> f32 {
        let (mut count, mut energy) = (0u64, 0.0f64);
        for &(n, e) in self.bins.iter() {
            count += u64::from(n);
            energy += e;
        }
        if count == 0 {
            return f32::NEG_INFINITY;
        }
        let relative = energy_to_lufs(energy / count as f64) + RELATIVE_GATE;
        // The first bin whose blocks are all above the relative gate.
        let from = (((relative - ABSOLUTE_GATE) / BIN_LU).ceil().max(0.0) as usize).min(BINS);
        let (mut count, mut energy) = (0u64, 0.0f64);
        for &(n, e) in &self.bins[from..] {
            count += u64::from(n);
            energy += e;
        }
        if count == 0 {
            return f32::NEG_INFINITY;
        }
        energy_to_lufs(energy / count as f64) as f32
    }

    /// The highest sample seen, after interpolating between samples; linear.
    pub fn true_peak(&self) -> f32 {
        self.true_peak
    }

    /// [`Loudness::true_peak`] in dBTP.
    pub fn true_peak_db(&self) -> f32 {
        to_db(self.true_peak)
    }

    /// Everything measured so far.
    pub fn measurement(&self) -> Measurement {
        Measurement {
            integrated: self.integrated(),
            momentary_max: energy_to_lufs(self.momentary_max) as f32,
            short_term_max: energy_to_lufs(self.short_term_max) as f32,
            true_peak: self.true_peak,
        }
    }

    /// Measure whole recordings in one go.
    pub fn measure(l: &[f32], r: &[f32], sample_rate: u32) -> Measurement {
        let mut m = Self::new(sample_rate);
        m.process(l, r);
        m.measurement()
    }
}

fn energy_to_lufs(energy: f64) -> f64 {
    if energy <= 0.0 {
        f64::NEG_INFINITY
    } else {
        OFFSET + 10.0 * energy.log10()
    }
}

fn to_db(linear: f32) -> f32 {
    if linear <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * linear.log10()
    }
}

/// The gain in dB that takes audio measured at `measured` LUFS and `true_peak`
/// (linear) to `target` LUFS, held back so that the true peak stays at or under
/// `ceiling_db` dBTP when a ceiling is given. `None` if there was nothing to
/// measure (silence).
pub fn normalising_gain_db(
    measured: f32,
    true_peak: f32,
    target: f32,
    ceiling_db: Option<f32>,
) -> Option<f32> {
    if !measured.is_finite() {
        return None;
    }
    let mut gain = target - measured;
    if let Some(ceiling) = ceiling_db {
        let peak = to_db(true_peak);
        if peak.is_finite() {
            gain = gain.min(ceiling - peak);
        }
    }
    Some(gain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, db: f64, secs: f64, rate: u32, phase: f64) -> Vec<f32> {
        let a = 10f64.powf(db / 20.0);
        (0..(secs * f64::from(rate)) as usize)
            .map(|i| (a * (2.0 * PI * freq * i as f64 / f64::from(rate) + phase).sin()) as f32)
            .collect()
    }

    #[test]
    fn a_sine_of_minus_23_dbfs_reads_minus_23_lufs_at_any_rate() {
        for rate in [44_100, 48_000, 96_000] {
            let x = sine(997.0, -23.0, 12.0, rate, 0.0);
            let m = Loudness::measure(&x, &x, rate);
            assert!((m.integrated + 23.0).abs() < 0.05, "{rate}: {m:?}");
            assert!((m.momentary_max + 23.0).abs() < 0.05, "{rate}: {m:?}");
            assert!((m.short_term_max + 23.0).abs() < 0.05, "{rate}: {m:?}");
        }
    }

    #[test]
    fn one_channel_alone_is_3_db_quieter() {
        let x = sine(997.0, -23.0, 8.0, 48_000, 0.0);
        let silent = vec![0.0; x.len()];
        let m = Loudness::measure(&x, &silent, 48_000);
        assert!((m.integrated + 26.01).abs() < 0.05, "{m:?}");
    }

    #[test]
    fn quiet_passages_are_gated_out_of_the_integrated_loudness() {
        let mut x = sine(997.0, -23.0, 10.0, 48_000, 0.0);
        // -33 dB under the first half: below the relative gate.
        x.extend(sine(997.0, -56.0, 10.0, 48_000, 0.0));
        x.extend(vec![0.0; 48_000 * 5]);
        let m = Loudness::measure(&x, &x, 48_000);
        // Blocks that straddle the change are partly loud and count, so a little over.
        assert!((m.integrated + 23.0).abs() < 0.1, "{m:?}");
    }

    #[test]
    fn the_relative_gate_follows_the_louder_part() {
        // Half at -23, half at -30 (7 dB under, inside the gate): the mean energy.
        let mut x = sine(997.0, -23.0, 10.0, 48_000, 0.0);
        x.extend(sine(997.0, -30.0, 10.0, 48_000, 0.0));
        let m = Loudness::measure(&x, &x, 48_000);
        let expected = 10.0 * ((10f64.powf(-2.3) + 10f64.powf(-3.0)) / 2.0).log10();
        assert!(
            (f64::from(m.integrated) - expected).abs() < 0.1,
            "{m:?} {expected}"
        );
    }

    #[test]
    fn momentary_and_short_term_follow_the_signal() {
        let mut meter = Loudness::new(48_000);
        let loud = sine(997.0, -20.0, 4.0, 48_000, 0.0);
        meter.process(&loud, &loud);
        assert!((meter.momentary() + 20.0).abs() < 0.05);
        assert!((meter.short_term() + 20.0).abs() < 0.05);
        let silence = vec![0.0; 48_000];
        meter.process(&silence, &silence);
        // After a second of silence the 400 ms window is empty; the 3 s one is not.
        assert!(meter.momentary() < -60.0);
        let st = meter.short_term();
        let expected = -20.0 + 10.0 * (20.0f32 / 30.0).log10();
        assert!((st - expected).abs() < 0.3, "{st} {expected}");
        meter.reset();
        assert_eq!(meter.integrated(), f32::NEG_INFINITY);
        assert_eq!(meter.true_peak(), 0.0);
    }

    #[test]
    fn silence_reads_as_negative_infinity() {
        let z = vec![0.0; 48_000 * 2];
        let m = Loudness::measure(&z, &z, 48_000);
        assert_eq!(m.integrated, f32::NEG_INFINITY);
        assert_eq!(m.true_peak_db(), f32::NEG_INFINITY);
    }

    #[test]
    fn true_peak_finds_peaks_between_samples() {
        // A quarter of the sample rate, 45 degrees in: every sample is 0.707 of the peak.
        let x = sine(12_000.0, 0.0, 1.0, 48_000, PI / 4.0);
        let sample_peak = x.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!((sample_peak - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.001);
        let m = Loudness::measure(&x, &x, 48_000);
        assert!((m.true_peak_db()).abs() < 0.2, "{}", m.true_peak_db());
        // And a plain sine, whose peak is on or near a sample.
        let y = sine(997.0, -6.0, 1.0, 48_000, 0.0);
        let m = Loudness::measure(&y, &y, 48_000);
        assert!(
            (m.true_peak_db() + 6.02).abs() < 0.1,
            "{}",
            m.true_peak_db()
        );
    }

    #[test]
    fn non_finite_samples_do_not_poison_the_meter() {
        let mut x = sine(997.0, -23.0, 6.0, 48_000, 0.0);
        x[1000] = f32::NAN;
        x[2000] = f32::INFINITY;
        let m = Loudness::measure(&x, &x, 48_000);
        assert!((m.integrated + 23.0).abs() < 0.1, "{m:?}");
        assert!(m.true_peak.is_finite());
    }

    #[test]
    fn normalising_gain_respects_the_ceiling() {
        // 6 dB up would put a -3 dBTP peak at +3.
        let tp = 10f32.powf(-3.0 / 20.0);
        let g = normalising_gain_db(-20.0, tp, -14.0, Some(-1.0)).unwrap();
        assert!((g - 2.0).abs() < 0.01, "{g}");
        let g = normalising_gain_db(-20.0, tp, -14.0, None).unwrap();
        assert!((g - 6.0).abs() < 0.01);
        assert_eq!(
            normalising_gain_db(f32::NEG_INFINITY, 0.0, -14.0, None),
            None
        );
    }
}
