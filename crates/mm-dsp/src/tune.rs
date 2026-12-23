//! Live pitch correction of one voice or instrument.
//!
//! The pitch is found every few milliseconds as the lag at which the signal best
//! matches itself: first on a downsampled copy, then around that lag at the full
//! rate. The audio goes through a short delay line that is read slower or faster
//! by the correction, and whenever the reading point has drifted half a period
//! from where it belongs it jumps back by one whole period, where the waveform
//! looks the same, with a short crossfade. So the pitch moves and the length of
//! what is heard does not. Chords and noisy sounds have no one period and are
//! left as they are.
//!
//! The delay is fixed ([`PitchCorrector::latency`]) and everything is allocated
//! by [`PitchCorrector::new`], so `tick` is safe on the audio thread.

/// The lowest and highest pitch that is followed, in Hz.
pub const MIN_HZ: f32 = 70.0;
pub const MAX_HZ: f32 = 1_100.0;

/// Every pitch class: bit 0 is C, bit 11 is B.
pub const ALL_NOTES: u16 = 0x0fff;

/// What the correction aims for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    /// The pitch classes pitches are pulled to (bit 0 is C). With none, nothing moves.
    pub notes: u16,
    /// Pitch classes that are left as they are: a pitch whose nearest semitone
    /// is one of these is not corrected.
    pub bypass: u16,
    /// How long the correction takes to arrive, in ms: 0 snaps at once.
    pub speed_ms: f32,
    /// Where A sits, in cents from 440 Hz.
    pub reference_cents: f32,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            notes: ALL_NOTES,
            bypass: 0,
            speed_ms: 50.0,
            reference_cents: 0.0,
        }
    }
}

impl Tuning {
    /// How far to move a pitch of `midi` semitones (69 is A), or 0 to leave it.
    pub fn correction(&self, midi: f32) -> f32 {
        let midi = midi - self.reference_cents / 100.0;
        let class = |note: i32| note.rem_euclid(12);
        let nearest = midi.round() as i32;
        if self.bypass & (1 << class(nearest)) != 0 {
            return 0.0;
        }
        (nearest - 6..=nearest + 6)
            .filter(|&n| self.notes & (1 << class(n)) != 0)
            .map(|n| n as f32 - midi)
            .min_by(|a, b| a.abs().total_cmp(&b.abs()))
            .unwrap_or(0.0)
    }
}

/// Finds the period of a signal from its recent past.
struct Detector {
    /// Input frames to each downsampled one.
    step: usize,
    /// The last of the input, mixed to mono, as a ring.
    full: Vec<f32>,
    /// The downsampled copy, as a ring.
    low: Vec<f32>,
    written: usize,
    sum: f32,
    in_sum: usize,
    low_written: usize,
    /// Scratch: the two histories in order, and the difference at each lag.
    full_line: Vec<f32>,
    low_line: Vec<f32>,
    difference: Vec<f32>,
    min_lag: usize,
    max_lag: usize,
    window: usize,
}

impl Detector {
    fn new(sample_rate: f32) -> Self {
        let step = ((sample_rate / 12_000.0).round() as usize).max(1);
        let low_rate = sample_rate / step as f32;
        let min_lag = ((low_rate / MAX_HZ).floor() as usize).max(2);
        let max_lag = (low_rate / MIN_HZ).ceil() as usize + 1;
        let window = max_lag * 2;
        let low_len = window + max_lag + 1;
        let full_len = (low_len + 2) * step;
        Self {
            step,
            full: vec![0.0; full_len],
            low: vec![0.0; low_len],
            written: 0,
            sum: 0.0,
            in_sum: 0,
            low_written: 0,
            full_line: vec![0.0; full_len],
            low_line: vec![0.0; low_len],
            difference: vec![0.0; max_lag + 1],
            min_lag,
            max_lag,
            window,
        }
    }

    #[inline]
    fn push(&mut self, x: f32) {
        let x = if x.is_finite() { x } else { 0.0 };
        let at = self.written % self.full.len();
        self.full[at] = x;
        self.written += 1;
        self.sum += x;
        self.in_sum += 1;
        if self.in_sum == self.step {
            let at = self.low_written % self.low.len();
            self.low[at] = self.sum / self.step as f32;
            self.low_written += 1;
            self.sum = 0.0;
            self.in_sum = 0;
        }
    }

    /// The period in input frames, if the signal has a clear one.
    fn period(&mut self) -> Option<f32> {
        let n = self.low.len();
        let start = self.low_written % n;
        self.low_line[..n - start].copy_from_slice(&self.low[start..]);
        self.low_line[n - start..].copy_from_slice(&self.low[..start]);
        let window = self.window;
        let recent = &self.low_line[n - window..];
        let energy: f32 = recent.iter().map(|v| v * v).sum::<f32>() / window as f32;
        // About -54 dB.
        if energy < 4e-6 {
            return None;
        }
        // Each lag's difference over the mean of those before it, which is near
        // zero at a period and near one elsewhere.
        let mut total = 0.0;
        self.difference[0] = 1.0;
        for lag in 1..=self.max_lag {
            let then = &self.low_line[n - window - lag..n - lag];
            let d: f32 = recent
                .iter()
                .zip(then)
                .map(|(a, b)| (a - b) * (a - b))
                .sum();
            total += d;
            self.difference[lag] = if total > 0.0 {
                d * lag as f32 / total
            } else {
                1.0
            };
        }
        // The first dip that is clearly a match, so that a multiple of the
        // period is not taken for it.
        let mut lag = (self.min_lag..self.max_lag).find(|&l| self.difference[l] < 0.15)?;
        while lag + 1 < self.max_lag && self.difference[lag + 1] < self.difference[lag] {
            lag += 1;
        }
        Some(self.refine(lag * self.step))
    }

    /// The best lag near `around` at the full rate, between whole frames.
    fn refine(&mut self, around: usize) -> f32 {
        let n = self.full.len();
        let start = self.written % n;
        self.full_line[..n - start].copy_from_slice(&self.full[start..]);
        self.full_line[n - start..].copy_from_slice(&self.full[..start]);
        let window = self.window * self.step;
        let at = |lag: usize| -> f32 {
            let recent = &self.full_line[n - window..];
            let then = &self.full_line[n - window - lag..n - lag];
            recent
                .iter()
                .zip(then)
                .map(|(a, b)| (a - b) * (a - b))
                .sum()
        };
        let reach = self.step + 1;
        let mut best = around;
        let mut best_d = f32::MAX;
        for lag in around.saturating_sub(reach).max(2)..=around + reach {
            let d = at(lag);
            if d < best_d {
                (best, best_d) = (lag, d);
            }
        }
        // The bottom of the parabola through the three around it.
        let (a, c) = (at(best - 1), at(best + 1));
        let curve = a - 2.0 * best_d + c;
        let offset = if curve > 0.0 {
            (0.5 * (a - c) / curve).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        best as f32 + offset
    }
}

/// Frames between two looks at the pitch, in seconds.
const HOP_SECS: f32 = 0.005;
/// Room kept between the reading and writing points, in seconds.
const MARGIN_SECS: f32 = 0.001;
/// The longest crossfade at a jump, in seconds.
const FADE_SECS: f32 = 0.004;

/// Corrects the pitch of a stereo signal holding one voice.
pub struct PitchCorrector {
    sample_rate: f32,
    tuning: Tuning,
    detector: Detector,
    ring: Vec<(f32, f32)>,
    written: u64,
    /// The delay, in frames, that is reported and that a bypass keeps.
    nominal: usize,
    /// How far behind the write point the reading is, in frames.
    lag: f64,
    /// The reading being faded out after a jump, and how far the fade is.
    old_lag: f64,
    fade: f32,
    fade_step: f32,
    hop: usize,
    since: usize,
    /// The period in use, in frames.
    period: f32,
    voiced: bool,
    /// The correction aimed for and the one applied, in semitones.
    wanted: f32,
    shift: f32,
    detected: Option<f32>,
    dry: (f32, f32),
}

impl PitchCorrector {
    pub fn new(tuning: Tuning, sample_rate: f32) -> Self {
        let nominal = Self::latency_at(sample_rate);
        let ring = vec![(0.0, 0.0); nominal * 4 + 16];
        Self {
            sample_rate,
            tuning,
            detector: Detector::new(sample_rate),
            ring,
            written: 0,
            nominal,
            lag: nominal as f64,
            old_lag: 0.0,
            fade: 1.0,
            fade_step: 0.0,
            hop: ((HOP_SECS * sample_rate) as usize).max(1),
            since: 0,
            period: sample_rate * 0.005,
            voiced: false,
            wanted: 0.0,
            shift: 0.0,
            detected: None,
            dry: (0.0, 0.0),
        }
    }

    /// Frames a corrector delays by at `sample_rate`: half the longest period
    /// it follows, and a little.
    pub fn latency_at(sample_rate: f32) -> usize {
        (sample_rate * (0.5 / MIN_HZ + MARGIN_SECS)).round() as usize
    }

    pub fn latency(&self) -> usize {
        self.nominal
    }

    /// Real-time safe.
    pub fn set(&mut self, tuning: Tuning) {
        self.tuning = tuning;
    }

    /// The input as it was [`Self::latency`] frames ago, untouched.
    pub fn dry(&self) -> (f32, f32) {
        self.dry
    }

    /// The pitch last found, in Hz; `None` while there is no clear one.
    pub fn detected_hz(&self) -> Option<f32> {
        self.detected
    }

    /// The correction being applied now, in semitones.
    pub fn shift(&self) -> f32 {
        self.shift
    }

    fn analyse(&mut self) {
        let found = self.detector.period().filter(|p| {
            let hz = self.sample_rate / p;
            (MIN_HZ * 0.98..=MAX_HZ * 1.02).contains(&hz)
        });
        self.voiced = found.is_some();
        self.detected = found.map(|p| self.sample_rate / p);
        match found {
            Some(period) => {
                self.period = period;
                let hz = self.sample_rate / period;
                self.wanted = self.tuning.correction(69.0 + 12.0 * (hz / 440.0).log2());
            }
            None => self.wanted = 0.0,
        }
        let time = self.tuning.speed_ms.max(0.0) * 0.001;
        let part = if time > 0.0 {
            1.0 - (-(self.hop as f32) / (time * self.sample_rate)).exp()
        } else {
            1.0
        };
        self.shift += (self.wanted - self.shift) * part;
    }

    /// The ring `lag` frames behind the last frame written, between samples.
    #[inline]
    fn read(&self, lag: f64) -> (f32, f32) {
        let n = self.ring.len() as u64;
        let at = (self.written - 1) as f64 - lag + n as f64;
        let whole = at.floor();
        let t = (at - whole) as f32;
        let i = whole as u64;
        let s = |k: u64| self.ring[((i + k + n - 1) % n) as usize];
        let (a, b, c, d) = (s(0), s(1), s(2), s(3));
        // Cubic Hermite through the four around it.
        let mix = |a: f32, b: f32, c: f32, d: f32| {
            let c1 = 0.5 * (c - a);
            let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
            let c3 = 0.5 * (d - a) + 1.5 * (b - c);
            ((c3 * t + c2) * t + c1) * t + b
        };
        (mix(a.0, b.0, c.0, d.0), mix(a.1, b.1, c.1, d.1))
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let n = self.ring.len() as u64;
        self.ring[(self.written % n) as usize] = (l, r);
        self.written += 1;
        self.detector.push(0.5 * (l + r));
        self.since += 1;
        if self.since >= self.hop {
            self.since = 0;
            self.analyse();
        }
        self.dry = self.ring[((self.written + n - 1 - self.nominal as u64) % n) as usize];

        let mut ratio = f64::from(2f32.powf(self.shift / 12.0));
        // With nothing to correct, drift back to the reported delay unheard.
        if self.wanted == 0.0 && self.shift.abs() < 0.001 {
            let off = self.lag - self.nominal as f64;
            ratio = 1.0 + (off * 0.001).clamp(-0.002, 0.002);
        }
        let step = 1.0 - ratio;
        self.lag += step;
        self.old_lag += step;
        // A period must fit twice around the nominal delay.
        let period = f64::from(self.period).min(2.0 * (self.nominal as f64 - 2.0));
        let off = self.lag - self.nominal as f64;
        if self.fade >= 1.0 && off.abs() > period * 0.5 + 1.0 {
            self.old_lag = self.lag;
            self.lag -= period * off.signum();
            self.fade = 0.0;
            let frames = (period as f32 * 0.5).min(FADE_SECS * self.sample_rate);
            self.fade_step = 1.0 / frames.max(1.0);
        }
        let longest = (self.ring.len() - 4) as f64;
        let now = self.read(self.lag.clamp(2.0, longest));
        if self.fade >= 1.0 {
            return now;
        }
        let before = self.read(self.old_lag.clamp(2.0, longest));
        self.fade = (self.fade + self.fade_step).min(1.0);
        let mix = |a: f32, b: f32| a + (b - a) * self.fade;
        (mix(before.0, now.0), mix(before.1, now.1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    /// A tone with a few harmonics, as a voice has.
    fn voice(hz: f32, n: usize, sr: f32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let p = std::f32::consts::TAU * hz * i as f32 / sr;
                0.3 * (p.sin() + 0.5 * (2.0 * p).sin() + 0.25 * (3.0 * p).sin())
            })
            .collect()
    }

    fn run(c: &mut PitchCorrector, x: &[f32]) -> Vec<f32> {
        x.iter().map(|&v| c.tick(v, v).0).collect()
    }

    /// The frequency of what is heard, from its upward zero crossings.
    fn heard_hz(x: &[f32], sr: f32) -> f32 {
        let ups: Vec<f32> = (1..x.len())
            .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
            .map(|i| i as f32 - x[i] / (x[i] - x[i - 1]))
            .collect();
        (ups.len() - 1) as f32 / (ups[ups.len() - 1] - ups[0]) * sr
    }

    fn cents(a: f32, b: f32) -> f32 {
        1200.0 * (a / b).log2()
    }

    fn snap() -> Tuning {
        Tuning {
            speed_ms: 0.0,
            ..Tuning::default()
        }
    }

    #[test]
    fn the_correction_is_to_the_nearest_allowed_note() {
        let t = snap();
        assert!((t.correction(69.3) + 0.3).abs() < 1e-5);
        assert!((t.correction(68.6) - 0.4).abs() < 1e-5);
        // C major has no G sharp: G sharp and a bit goes up to A.
        let major = Tuning {
            notes: 0b1010_1011_0101,
            ..t
        };
        assert!((major.correction(68.2) - 0.8).abs() < 1e-5);
        // A bypassed note is left as it is; its neighbours are not.
        let bypass = Tuning {
            bypass: 1 << 9,
            ..t
        };
        assert_eq!(bypass.correction(69.3), 0.0);
        assert!(bypass.correction(70.3) != 0.0);
        assert_eq!(Tuning { notes: 0, ..t }.correction(69.3), 0.0);
        let sharp = Tuning {
            reference_cents: 30.0,
            ..t
        };
        assert!(sharp.correction(69.3).abs() < 1e-5);
    }

    #[test]
    fn the_pitch_is_found_across_the_range_and_rates() {
        for sr in [44_100.0, 48_000.0, 96_000.0] {
            for hz in [75.0, 110.0, 220.0, 437.0, 880.0] {
                let mut c = PitchCorrector::new(snap(), sr);
                run(&mut c, &voice(hz, sr as usize / 4, sr));
                let found = c.detected_hz().expect("voiced");
                assert!(cents(found, hz).abs() < 8.0, "{hz} at {sr}: {found}");
            }
        }
    }

    #[test]
    fn a_flat_or_sharp_voice_comes_out_on_the_note() {
        for (sung, want) in [
            (110.0 * 2f32.powf(0.35 / 12.0), 110.0),
            (220.0 * 2f32.powf(-0.4 / 12.0), 220.0),
            (440.0 * 2f32.powf(0.45 / 12.0), 440.0),
            (880.0 * 2f32.powf(-0.3 / 12.0), 880.0),
        ] {
            let mut c = PitchCorrector::new(snap(), SR);
            let out = run(&mut c, &voice(sung, 96_000, SR));
            let got = heard_hz(&out[48_000..], SR);
            assert!(cents(got, want).abs() < 6.0, "{sung} -> {got}, want {want}");
            // No clicks at the jumps: no step bigger than the wave's own.
            let steepest = |x: &[f32]| {
                x.windows(2)
                    .map(|w| (w[1] - w[0]).abs())
                    .fold(0.0, f32::max)
            };
            let dry = steepest(&voice(want, 48_000, SR));
            assert!(steepest(&out[48_000..]) < dry * 1.3, "{sung}");
        }
    }

    #[test]
    fn a_slow_speed_takes_its_time() {
        let sung = 220.0 * 2f32.powf(0.4 / 12.0);
        let mut c = PitchCorrector::new(
            Tuning {
                speed_ms: 500.0,
                ..Tuning::default()
            },
            SR,
        );
        let out = run(&mut c, &voice(sung, 48_000 * 4, SR));
        assert!(cents(heard_hz(&out[2_400..12_000], SR), 220.0) > 20.0);
        assert!(cents(heard_hz(&out[144_000..], SR), 220.0).abs() < 6.0);
    }

    #[test]
    fn bypassed_and_unpitched_sound_is_only_delayed() {
        let sung = 220.0 * 2f32.powf(0.4 / 12.0);
        let mut c = PitchCorrector::new(
            Tuning {
                bypass: 1 << 9,
                ..snap()
            },
            SR,
        );
        let x = voice(sung, 24_000, SR);
        let out = run(&mut c, &x);
        let d = c.latency();
        assert!(out[d..].iter().zip(&x).all(|(a, b)| (a - b).abs() < 1e-5));
        // Noise has no period to correct.
        let mut c = PitchCorrector::new(snap(), SR);
        let mut seed = 7u32;
        let noise: Vec<f32> = (0..24_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
            })
            .collect();
        let out = run(&mut c, &noise);
        let same = out[d..]
            .iter()
            .zip(&noise)
            .filter(|(a, b)| (*a - *b).abs() < 0.01)
            .count();
        assert!(same * 10 > (noise.len() - d) * 9, "{same}");
        assert_eq!(c.detected_hz(), None);
    }

    #[test]
    fn it_survives_silence_and_bad_samples() {
        let mut c = PitchCorrector::new(snap(), SR);
        assert!(run(&mut c, &[0.0; 4_800]).iter().all(|&v| v == 0.0));
        run(&mut c, &[f32::NAN; 4_800]);
        let out = run(&mut c, &voice(220.0, 48_000, SR));
        assert!(out[24_000..].iter().all(|v| v.is_finite()));
    }
}
