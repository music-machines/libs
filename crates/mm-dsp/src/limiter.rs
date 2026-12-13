//! A brickwall peak limiter that adds no delay.

/// Holds the louder channel at or below a ceiling: the gain drops at once when
/// a sample would pass it, and recovers over the release time. Looking ahead
/// would distort less, at the price of latency.
#[derive(Clone, Copy, Debug)]
pub struct Limiter {
    drive: f32,
    ceiling: f32,
    /// How much of the way back to unity one sample recovers.
    recover: f32,
    gain: f32,
}

impl Limiter {
    /// `input_db` raises the level going in, which is how it is made louder.
    pub fn new(input_db: f32, ceiling_db: f32, release_ms: f32, sample_rate: f32) -> Self {
        let linear = |db: f32| 10f32.powf(db / 20.0);
        Self {
            drive: linear(input_db),
            ceiling: linear(ceiling_db),
            recover: 1.0 - (-1.0 / (release_ms.max(0.1) * 0.001 * sample_rate)).exp(),
            gain: 1.0,
        }
    }

    /// Take `other`'s settings but keep the current gain reduction.
    pub fn retune(&mut self, other: &Limiter) {
        let keep = self.gain;
        *self = *other;
        self.gain = keep;
    }

    pub fn reset(&mut self) {
        self.gain = 1.0;
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (l, r) = (l * self.drive, r * self.drive);
        self.gain += (1.0 - self.gain) * self.recover;
        let peak = l.abs().max(r.abs());
        if peak * self.gain > self.ceiling {
            self.gain = self.ceiling / peak;
        }
        // Rounding must not take a sample over.
        let hold = |x: f32| (x * self.gain).clamp(-self.ceiling, self.ceiling);
        (hold(l), hold(r))
    }
}
