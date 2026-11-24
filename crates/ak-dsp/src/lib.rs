//! Allocation-free DSP primitives. Everything here is safe to call on the audio thread.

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
