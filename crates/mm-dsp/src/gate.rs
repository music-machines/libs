//! A stereo-linked noise gate.

/// Opens when the louder channel reaches the threshold, stays open for the hold
/// time after it last did, then closes down to `range_db` below unity. Attack
/// and release are time constants of the gain, in dB. Adds no delay.
#[derive(Clone, Copy, Debug)]
pub struct Gate {
    threshold: f32,
    attack: f32,
    release: f32,
    hold_frames: u32,
    range_db: f32,
    held: u32,
    /// How far the gate is closed now, in dB (0 is open).
    closed_db: f32,
    detector: f32,
    detector_fall: f32,
    sample_rate: f32,
}

impl Gate {
    pub fn new(
        threshold_db: f32,
        attack_ms: f32,
        hold_ms: f32,
        release_ms: f32,
        range_db: f32,
        sample_rate: f32,
    ) -> Self {
        let mut g = Self {
            threshold: 0.0,
            attack: 0.0,
            release: 0.0,
            hold_frames: 0,
            range_db: 0.0,
            held: 0,
            closed_db: 0.0,
            detector: 0.0,
            // Long enough that a low note does not look silent between peaks.
            detector_fall: (-1.0 / (0.01 * sample_rate)).exp(),
            sample_rate,
        };
        g.set(threshold_db, attack_ms, hold_ms, release_ms, range_db);
        g.reset();
        g
    }

    /// Change the settings, keeping how open the gate is. Real-time safe.
    pub fn set(
        &mut self,
        threshold_db: f32,
        attack_ms: f32,
        hold_ms: f32,
        release_ms: f32,
        range_db: f32,
    ) {
        let sr = self.sample_rate;
        let coef = |ms: f32| (-1.0 / (ms.max(0.01) * 0.001 * sr)).exp();
        self.threshold = 10f32.powf(threshold_db / 20.0);
        self.attack = coef(attack_ms);
        self.release = coef(release_ms);
        self.hold_frames = (hold_ms.max(0.0) * 0.001 * sr).round() as u32;
        self.range_db = range_db.max(0.0);
    }

    /// Closed, as before any audio has arrived.
    pub fn reset(&mut self) {
        self.held = 0;
        self.detector = 0.0;
        self.closed_db = self.range_db;
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let peak = l.abs().max(r.abs());
        self.detector = peak.max(self.detector * self.detector_fall);
        if self.detector >= self.threshold {
            self.held = self.hold_frames + 1;
        }
        let (target, c) = if self.held > 0 {
            self.held -= 1;
            (0.0, self.attack)
        } else {
            (self.range_db, self.release)
        };
        self.closed_db = c * self.closed_db + (1.0 - c) * target;
        let g = 10f32.powf(-self.closed_db / 20.0);
        (l * g, r * g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn run(g: &mut Gate, level: f32, frames: usize) -> f32 {
        let mut out = 0.0;
        for _ in 0..frames {
            out = g.tick(level, level).0;
        }
        out / level
    }

    #[test]
    fn quiet_is_turned_down_by_the_range_and_loud_passes() {
        let mut g = Gate::new(-30.0, 1.0, 0.0, 20.0, 40.0, SR);
        assert!((run(&mut g, 0.001, 48_000) - 0.01).abs() < 1e-4);
        assert!((run(&mut g, 0.5, 4800) - 1.0).abs() < 1e-3);
        assert!((run(&mut g, 0.001, 96_000) - 0.01).abs() < 1e-3);
    }

    #[test]
    fn hold_keeps_it_open() {
        let mut g = Gate::new(-30.0, 0.1, 500.0, 5.0, 60.0, SR);
        run(&mut g, 0.5, 4800);
        // The detector takes about 28 ms to fall under the threshold, then hold starts.
        assert!(run(&mut g, 0.001, 20_000) > 0.999);
        assert!(run(&mut g, 0.001, 30_000) < 0.01);
    }

    #[test]
    fn attack_is_gradual() {
        let mut g = Gate::new(-30.0, 10.0, 0.0, 20.0, 60.0, SR);
        // One time constant in, about 1/e of the 60 dB is left.
        let db = 20.0 * run(&mut g, 0.5, 480).log10();
        assert!((db + 60.0 / std::f32::consts::E).abs() < 1.0, "{db}");
    }

    #[test]
    fn channels_are_linked() {
        let mut g = Gate::new(-30.0, 0.1, 100.0, 20.0, 60.0, SR);
        let mut last = (0.0, 0.0);
        for _ in 0..4800 {
            last = g.tick(0.5, 0.001);
        }
        assert!((last.1 - 0.001).abs() < 1e-5);
    }
}
