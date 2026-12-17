//! A spectrum analyser: the level of a stereo signal in [`BANDS`] bands of
//! equal width on a log frequency scale, in dB below full scale, for drawing.
//!
//! The mono mix of the last [`WINDOW`] frames is windowed (Hann) and transformed
//! every [`HOP`] frames; each band shows its loudest bin, and falls back
//! gradually instead of dropping at once. Everything is allocated in
//! [`Spectrum::new`]; [`Spectrum::process`] never allocates.

use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{RealFftPlanner, RealToComplex};

/// Number of bands.
pub const BANDS: usize = 64;
/// Frames the transform looks at.
pub const WINDOW: usize = 2048;
/// Frames between two transforms.
pub const HOP: usize = 512;
/// The lowest and highest frequency shown, in Hz.
pub const LOW_HZ: f32 = 20.0;
pub const HIGH_HZ: f32 = 20_000.0;
/// What a band with nothing in it reads, in dB.
pub const FLOOR_DB: f32 = -120.0;
/// How far a band falls between two transforms, in dB.
const FALL_DB: f32 = 1.0;

/// The edges of the bands in Hz: band `i` is from `edges[i]` to `edges[i + 1]`.
pub fn band_edges() -> [f32; BANDS + 1] {
    let ratio = (HIGH_HZ / LOW_HZ).powf(1.0 / BANDS as f32);
    std::array::from_fn(|i| LOW_HZ * ratio.powi(i as i32))
}

pub struct Spectrum {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    /// The last `WINDOW` frames of the mono mix, as a ring.
    ring: Vec<f32>,
    at: usize,
    since: usize,
    time: Vec<f32>,
    bins: Vec<Complex32>,
    scratch: Vec<Complex32>,
    /// The bins (first, one past the last) of each band.
    spans: [(usize, usize); BANDS],
    scale: f32,
    levels: [f32; BANDS],
}

impl Spectrum {
    pub fn new(sample_rate: u32) -> Self {
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(WINDOW);
        let window: Vec<f32> = (0..WINDOW)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
            .collect();
        // A sine of full scale reads 0 dB.
        let scale = 2.0 / window.iter().sum::<f32>();
        let hz_per_bin = sample_rate as f32 / WINDOW as f32;
        let edges = band_edges();
        let last = WINDOW / 2;
        let spans = std::array::from_fn(|i| {
            let first = ((edges[i] / hz_per_bin).round() as usize).min(last);
            let end = ((edges[i + 1] / hz_per_bin).round() as usize).clamp(first + 1, last + 1);
            (first, end)
        });
        Self {
            scratch: vec![Complex32::default(); fft.get_scratch_len()],
            bins: vec![Complex32::default(); WINDOW / 2 + 1],
            time: vec![0.0; WINDOW],
            fft,
            window,
            ring: vec![0.0; WINDOW],
            at: 0,
            since: 0,
            spans,
            scale,
            levels: [FLOOR_DB; BANDS],
        }
    }

    pub fn reset(&mut self) {
        self.ring.fill(0.0);
        self.levels = [FLOOR_DB; BANDS];
        self.since = 0;
    }

    /// The level of each band in dB, as of the last transform.
    pub fn levels(&self) -> &[f32; BANDS] {
        &self.levels
    }

    /// Take in frames of the two channels (of equal length).
    pub fn process(&mut self, l: &[f32], r: &[f32]) {
        for (a, b) in l.iter().zip(r) {
            self.ring[self.at] = 0.5 * (a + b);
            self.at = (self.at + 1) % WINDOW;
            self.since += 1;
            if self.since == HOP {
                self.since = 0;
                self.transform();
            }
        }
    }

    fn transform(&mut self) {
        for (i, t) in self.time.iter_mut().enumerate() {
            *t = self.ring[(self.at + i) % WINDOW] * self.window[i];
        }
        // The length is right, so this cannot fail.
        let _ = self
            .fft
            .process_with_scratch(&mut self.time, &mut self.bins, &mut self.scratch);
        for (level, &(first, end)) in self.levels.iter_mut().zip(&self.spans) {
            let peak = self.bins[first..end]
                .iter()
                .map(|c| c.norm_sqr())
                .fold(0.0f32, f32::max)
                .sqrt();
            let db = if peak.is_finite() && peak > 0.0 {
                (20.0 * (peak * self.scale).log10()).max(FLOOR_DB)
            } else {
                FLOOR_DB
            };
            *level = db.max(*level - FALL_DB);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, level: f32, n: usize, sr: f32) -> Vec<f32> {
        (0..n)
            .map(|i| level * (std::f32::consts::TAU * hz * i as f32 / sr).sin())
            .collect()
    }

    fn band_of(hz: f32) -> usize {
        band_edges().iter().rposition(|&e| e <= hz).unwrap()
    }

    #[test]
    fn a_tone_shows_in_its_band_at_its_level() {
        for sr in [44_100.0f32, 48_000.0, 96_000.0] {
            for hz in [100.0, 1_000.0, 5_000.0, 15_000.0] {
                let mut s = Spectrum::new(sr as u32);
                let x = tone(hz, 0.5, 8192, sr);
                s.process(&x, &x);
                let levels = s.levels();
                let top = (0..BANDS)
                    .max_by(|&a, &b| levels[a].total_cmp(&levels[b]))
                    .unwrap();
                // Low bands are narrower than a bin, so neighbours may tie: it is
                // the band's own frequency that must be near.
                let e = band_edges();
                let centre = (e[top] * e[top + 1]).sqrt();
                assert!(
                    centre > hz / 1.3 && centre < hz * 1.3,
                    "{hz} Hz at {sr}: band {top} at {centre}"
                );
                // 0.5 is -6 dB; the window and the position between bins cost up to 1.5 dB.
                assert!((levels[top] + 6.02).abs() < 1.6, "{hz}: {}", levels[top]);
                // Far from the tone it is quiet.
                let far = (band_of(hz) + 30) % BANDS;
                assert!(
                    levels[far] < -45.0,
                    "{hz}: band {far} reads {}",
                    levels[far]
                );
            }
        }
    }

    #[test]
    fn silence_reads_the_floor_and_a_band_falls_back_slowly() {
        let mut s = Spectrum::new(48_000);
        let x = tone(1_000.0, 0.5, 4096, 48_000.0);
        s.process(&x, &x);
        let b = band_of(1_000.0);
        let loud = s.levels()[b];
        s.process(&[0.0; HOP], &[0.0; HOP]);
        // One hop of what is mostly still the tone, then it falls by the step at most.
        assert!(s.levels()[b] <= loud && s.levels()[b] >= loud - 10.0);
        for _ in 0..200 {
            s.process(&[0.0; HOP], &[0.0; HOP]);
        }
        assert!(s.levels().iter().all(|&v| v == FLOOR_DB));
        s.process(&x, &x);
        s.reset();
        assert!(s.levels().iter().all(|&v| v == FLOOR_DB));
    }

    #[test]
    fn it_is_the_mix_of_both_channels_and_survives_bad_samples() {
        let mut s = Spectrum::new(48_000);
        let x = tone(440.0, 0.5, 4096, 48_000.0);
        let minus: Vec<f32> = x.iter().map(|v| -v).collect();
        s.process(&x, &minus);
        assert!(s.levels().iter().all(|&v| v < -100.0));
        let nan = vec![f32::NAN; 4096];
        s.process(&nan, &nan);
        assert!(s.levels().iter().all(|v| v.is_finite()));
    }

    #[test]
    fn the_bands_run_from_20_hz_to_20_khz() {
        let e = band_edges();
        assert!((e[0] - 20.0).abs() < 1e-3 && (e[BANDS] - 20_000.0).abs() < 1.0);
        assert!(e.windows(2).all(|w| w[1] > w[0]));
    }
}
