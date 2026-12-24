//! Allocation-free DSP primitives. Everything here is safe to call on the audio thread.
//!
//! - [`Sine`], an oscillator
//! - [`Biquad`], with low-pass, high-pass, peak and shelf filters
//! - [`Compressor`], a stereo-linked feed-forward compressor
//! - [`ChannelEq`], six filter bands in a row
//! - [`Limiter`], a brickwall peak limiter without latency
//! - [`Amp`] and [`Pedal`], amplifier, cabinet and effect pedal models
//! - [`PitchCorrector`], live pitch correction of one voice
//! - [`LookaheadLimiter`], one that looks ahead, and the [`DelayLine`] it does it with
//! - [`Delay`], a stereo feedback delay, up to [`MAX_DELAY_MS`]
//! - [`Reverb`], a stereo reverb (Schroeder/Moorer style)
//! - [`Panner`] and [`balance_gains`], a stereo balance with click-free changes
//! - [`Chorus`], [`Flanger`] and [`Phaser`], stereo modulation effects
//! - [`Distortion`], saturation, clipping and fold-back
//! - [`Convolver`] and [`ConvolutionReverb`], partitioned FFT convolution with a reported delay
//! - [`Multiband`], a three-band compressor, and [`DeEsser`]
//! - [`Gate`], a stereo-linked noise gate
//! - [`Loudness`], momentary, short-term and integrated LUFS and true peak (BS.1770, R128)
//! - [`Dither`], rounding to fewer bits with no dither, triangular or noise-shaped noise
//! - [`Spectrum`], the level of a signal in 64 log-spaced bands, for drawing
//! - [`click_sample`], the metronome click
//!
//! Types that own buffers ([`Delay`], [`Reverb`], [`Chorus`], [`Flanger`], [`Convolver`]) allocate once in `new`, so
//! build them off the audio thread. Everything after that, including changing
//! settings, is allocation-free. The crate builds for `wasm32-unknown-unknown`.

mod amp;
mod click;
mod convolution;
mod deesser;
mod delay;
mod distortion;
mod dither;
mod eq;
mod gate;
mod limiter;
mod lookahead;
mod loudness;
mod mastering;
mod modulation;
mod multiband;
mod pan;
mod reverb;
mod spectrum;
mod tune;

pub use amp::{Amp, AmpModel, AmpSettings, CabModel, Pedal, PedalKind, PedalSettings};
pub use click::{click_sample, CLICK_SECS};
pub use convolution::{
    normalising_gain as ir_normalising_gain, ConvolutionReverb, Convolver, MAX_IR_FRAMES,
    MAX_PRE_DELAY_SECS,
};
pub use deesser::DeEsser;
pub use delay::{Delay, MAX_DELAY_MS};
pub use distortion::{Distortion, DistortionKind};
pub use dither::{Dither, DitherKind};
pub use eq::{ChannelEq, EqBand, EQ_BANDS, EQ_KINDS};
pub use gate::Gate;
pub use limiter::Limiter;
pub use lookahead::{DelayLine, LookaheadLimiter};
pub use loudness::{normalising_gain_db, Loudness, Measurement};
pub use mastering::{
    analyse, fit_equalisers, propose, tone_centres, tone_change, CompressorSettings,
    LimiterSettings, MasteringTarget, Profile, Proposal, ToneChange, ToneTarget, TONE_BANDS,
};
pub use modulation::{Chorus, Flanger, Phaser};
pub use multiband::{BandSettings, Multiband, MULTIBAND_BANDS};
pub use pan::{balance_gains, Panner};
pub use reverb::Reverb;
pub use spectrum::{band_edges, Spectrum, BANDS as SPECTRUM_BANDS, FLOOR_DB as SPECTRUM_FLOOR_DB};
pub use tune::{PitchCorrector, Tuning, ALL_NOTES, MAX_HZ as TUNE_MAX_HZ, MIN_HZ as TUNE_MIN_HZ};

/// Phase-accumulating sine oscillator.
pub struct Sine {
    phase: f32,
    inc: f32,
}

impl Sine {
    pub fn new(freq: f32, sample_rate: f32) -> Self {
        Self {
            phase: 0.0,
            inc: freq / sample_rate,
        }
    }

    pub fn set_freq(&mut self, freq: f32, sample_rate: f32) {
        self.inc = freq / sample_rate;
    }

    #[inline]
    pub fn tick(&mut self) -> f32 {
        let out = (self.phase * std::f32::consts::TAU).sin();
        self.phase += self.inc;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        out
    }
}

/// Which response a [`Biquad`] has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilterKind {
    LowPass,
    HighPass,
    /// Bell: boosts or cuts `gain_db` around the centre frequency.
    Peak,
    LowShelf,
    HighShelf,
    /// Takes out a narrow band around the centre frequency; `q` sets how narrow.
    Notch,
}

/// Second-order IIR filter (RBJ cookbook), transposed direct form II.
/// Coefficients are computed off the audio thread; `process` never allocates.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    pub fn new(kind: FilterKind, freq: f32, q: f32, gain_db: f32, sample_rate: f32) -> Self {
        let freq = freq.clamp(10.0, sample_rate * 0.49);
        let q = q.max(0.05);
        let a = 10f32.powf(gain_db / 40.0);
        let w = std::f32::consts::TAU * freq / sample_rate;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            FilterKind::LowPass => (
                (1.0 - cos) / 2.0,
                1.0 - cos,
                (1.0 - cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::HighPass => (
                (1.0 + cos) / 2.0,
                -(1.0 + cos),
                (1.0 + cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::Peak => (
                1.0 + alpha * a,
                -2.0 * cos,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => {
                let t = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos + t),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                    a * ((a + 1.0) - (a - 1.0) * cos - t),
                    (a + 1.0) + (a - 1.0) * cos + t,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                    (a + 1.0) + (a - 1.0) * cos - t,
                )
            }
            FilterKind::HighShelf => {
                let t = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos + t),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                    a * ((a + 1.0) + (a - 1.0) * cos - t),
                    (a + 1.0) - (a - 1.0) * cos + t,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos),
                    (a + 1.0) - (a - 1.0) * cos - t,
                )
            }
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// Take `other`'s coefficients but keep this filter's memory, so changing a
    /// parameter while audio runs does not click. Real-time safe.
    pub fn retune(&mut self, other: &Biquad) {
        self.b0 = other.b0;
        self.b1 = other.b1;
        self.b2 = other.b2;
        self.a1 = other.a1;
        self.a2 = other.a2;
    }

    /// The gain in dB this filter gives a sine at `freq_hz`.
    pub fn response_db(&self, freq_hz: f32, sample_rate: f32) -> f32 {
        let w = f64::from(std::f32::consts::TAU * freq_hz / sample_rate);
        // |c0 + c1 z^-1 + c2 z^-2|^2 on the unit circle.
        let power = |c0: f32, c1: f32, c2: f32| {
            let (c0, c1, c2) = (f64::from(c0), f64::from(c1), f64::from(c2));
            let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
            let im = c1 * w.sin() + c2 * (2.0 * w).sin();
            re * re + im * im
        };
        let ratio = power(self.b0, self.b1, self.b2) / power(1.0, self.a1, self.a2);
        (10.0 * ratio.max(1e-12).log10()) as f32
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline]
    pub fn tick(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Stereo-linked feed-forward compressor. Gain reduction is computed in dB
/// from the louder channel and smoothed with separate attack and release.
#[derive(Clone, Copy, Debug)]
pub struct Compressor {
    threshold_db: f32,
    slope: f32,
    makeup_db: f32,
    attack: f32,
    release: f32,
    reduction_db: f32,
}

impl Compressor {
    pub fn new(
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
        makeup_db: f32,
        sample_rate: f32,
    ) -> Self {
        let coef = |ms: f32| (-1.0 / (ms.max(0.01) * 0.001 * sample_rate)).exp();
        Self {
            threshold_db,
            slope: 1.0 - 1.0 / ratio.max(1.0),
            makeup_db,
            attack: coef(attack_ms),
            release: coef(release_ms),
            reduction_db: 0.0,
        }
    }

    /// Take `other`'s settings but keep the current gain reduction (no jump).
    pub fn retune(&mut self, other: &Compressor) {
        let keep = self.reduction_db;
        *self = *other;
        self.reduction_db = keep;
    }

    pub fn reset(&mut self) {
        self.reduction_db = 0.0;
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        self.tick_keyed(l, r, l, r)
    }

    /// Like [`Self::tick`], but the gain reduction follows the level of a
    /// sidechain signal, `key_l` and `key_r`, instead of the input's own.
    #[inline]
    pub fn tick_keyed(&mut self, l: f32, r: f32, key_l: f32, key_r: f32) -> (f32, f32) {
        let level_db = 20.0 * (key_l.abs().max(key_r.abs()) + 1e-9).log10();
        let target = (level_db - self.threshold_db).max(0.0) * self.slope;
        let c = if target > self.reduction_db {
            self.attack
        } else {
            self.release
        };
        self.reduction_db = c * self.reduction_db + (1.0 - c) * target;
        let g = 10f32.powf((self.makeup_db - self.reduction_db) / 20.0);
        (l * g, r * g)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_keyed_compressor_follows_its_key_only() {
        let mut c = super::Compressor::new(-30.0, 10.0, 0.1, 5.0, 0.0, 48_000.0);
        let mut quiet_key = 0.0;
        for _ in 0..4800 {
            quiet_key = c.tick_keyed(0.9, 0.9, 0.0, 0.0).0;
        }
        assert!((quiet_key - 0.9).abs() < 1e-4);
        let mut loud_key = 0.0;
        for _ in 0..4800 {
            loud_key = c.tick_keyed(0.1, 0.1, 1.0, 1.0).0;
        }
        assert!(loud_key < 0.01, "{loud_key}");
    }

    use super::*;

    #[test]
    fn a_notch_removes_its_frequency_and_leaves_the_rest() {
        let sr = 48_000.0;
        let filter = Biquad::new(FilterKind::Notch, 1000.0, 5.0, 0.0, sr);
        assert!(filter.response_db(1000.0, sr) < -60.0);
        assert!(filter.response_db(100.0, sr).abs() < 0.1);
        assert!(filter.response_db(10_000.0, sr).abs() < 0.1);
        // Narrower with a higher q.
        let wide = Biquad::new(FilterKind::Notch, 1000.0, 1.0, 0.0, sr);
        assert!(wide.response_db(1200.0, sr) < filter.response_db(1200.0, sr));
    }

    #[test]
    fn sine_stays_in_range_and_wraps() {
        let mut s = Sine::new(440.0, 48_000.0);
        for _ in 0..100_000 {
            let v = s.tick();
            assert!((-1.0..=1.0).contains(&v));
        }
    }

    #[test]
    fn sine_period_matches_frequency() {
        // 1 kHz at 48 kHz repeats every 48 samples.
        let mut s = Sine::new(1000.0, 48_000.0);
        let first: Vec<f32> = (0..48).map(|_| s.tick()).collect();
        let second: Vec<f32> = (0..48).map(|_| s.tick()).collect();
        for (a, b) in first.iter().zip(&second) {
            assert!((a - b).abs() < 1e-3);
        }
    }

    fn rms_after(mut f: Biquad, freq: f32) -> f32 {
        let sr = 48_000.0;
        let mut osc = Sine::new(freq, sr);
        let mut sum = 0.0;
        for i in 0..48_000 {
            let y = f.tick(osc.tick());
            if i >= 24_000 {
                sum += y * y;
            }
        }
        (sum / 24_000.0).sqrt() * std::f32::consts::SQRT_2
    }

    #[test]
    fn lowpass_passes_low_and_cuts_high() {
        let mk = || Biquad::new(FilterKind::LowPass, 1000.0, 0.707, 0.0, 48_000.0);
        assert!((rms_after(mk(), 100.0) - 1.0).abs() < 0.02);
        assert!(rms_after(mk(), 8000.0) < 0.05);
    }

    #[test]
    fn highpass_cuts_low() {
        let mk = || Biquad::new(FilterKind::HighPass, 1000.0, 0.707, 0.0, 48_000.0);
        assert!(rms_after(mk(), 100.0) < 0.05);
        assert!((rms_after(mk(), 8000.0) - 1.0).abs() < 0.02);
    }

    #[test]
    fn peak_gain_applies_at_centre_only() {
        let mk = || Biquad::new(FilterKind::Peak, 1000.0, 1.0, 6.0, 48_000.0);
        let boost = 10f32.powf(6.0 / 20.0);
        assert!((rms_after(mk(), 1000.0) - boost).abs() < 0.03);
        assert!((rms_after(mk(), 100.0) - 1.0).abs() < 0.05);
    }

    #[test]
    fn shelves_apply_their_gain_far_from_the_corner() {
        let boost = 10f32.powf(6.0 / 20.0);
        let lo = Biquad::new(FilterKind::LowShelf, 1000.0, 0.707, 6.0, 48_000.0);
        assert!((rms_after(lo, 50.0) - boost).abs() < 0.05);
        let hi = Biquad::new(FilterKind::HighShelf, 1000.0, 0.707, 6.0, 48_000.0);
        assert!((rms_after(hi, 12_000.0) - boost).abs() < 0.05);
    }

    #[test]
    fn compressor_reduces_above_threshold_only() {
        // 0 dBFS steady level, -20 dB threshold, 4:1 -> 15 dB of reduction.
        let mut c = Compressor::new(-20.0, 4.0, 1.0, 50.0, 0.0, 48_000.0);
        let mut out = 0.0;
        for _ in 0..48_000 {
            out = c.tick(1.0, 1.0).0;
        }
        assert!((out - 10f32.powf(-15.0 / 20.0)).abs() < 0.005, "got {out}");
        // A quiet signal (-40 dB) passes untouched, and makeup adds gain.
        let mut q = Compressor::new(-20.0, 4.0, 1.0, 50.0, 6.0, 48_000.0);
        let y = q.tick(0.01, 0.01).0;
        assert!((y / 0.01 - 10f32.powf(6.0 / 20.0)).abs() < 1e-3);
    }

    #[test]
    fn compressor_attack_is_gradual() {
        let mut c = Compressor::new(-20.0, 8.0, 20.0, 100.0, 0.0, 48_000.0);
        let first = c.tick(1.0, 1.0).0;
        assert!(first > 0.9, "attack lets the first sample through: {first}");
    }
}

// Compiles the README's Rust example as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
