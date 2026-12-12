/// ADSR times in seconds and sustain as a level from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AdsrParams {
    pub attack: f32,
    pub decay: f32,
    pub sustain: f32,
    pub release: f32,
}

impl AdsrParams {
    pub const fn new(attack: f32, decay: f32, sustain: f32, release: f32) -> Self {
        Self {
            attack,
            decay,
            sustain,
            release,
        }
    }
}

/// Per-sample coefficients for an [`AdsrParams`] at a sample rate. Computed
/// once, off the audio thread.
#[derive(Clone, Copy, Debug)]
pub struct EnvCoefs {
    attack_step: f32,
    decay: f32,
    sustain: f32,
    release: f32,
}

impl EnvCoefs {
    pub fn new(p: AdsrParams, sample_rate: f32) -> Self {
        // Exponential stages reach about 1% of the distance in the given time.
        let rate = |t: f32| 1.0 - (-4.6 / (t.max(0.001) * sample_rate)).exp();
        Self {
            attack_step: 1.0 / (p.attack.max(0.0005) * sample_rate),
            decay: rate(p.decay),
            sustain: p.sustain.clamp(0.0, 1.0),
            release: rate(p.release),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

/// Attack (linear), decay and release (exponential), and a sustain level.
#[derive(Clone, Copy, Debug)]
pub struct Envelope {
    stage: Stage,
    level: f32,
}

impl Default for Envelope {
    fn default() -> Self {
        Self::new()
    }
}

impl Envelope {
    pub const fn new() -> Self {
        Self {
            stage: Stage::Idle,
            level: 0.0,
        }
    }

    /// Start (or restart) the attack from the current level, so a retriggered
    /// or stolen voice does not jump.
    pub fn note_on(&mut self) {
        self.stage = Stage::Attack;
    }

    pub fn note_off(&mut self) {
        if self.stage != Stage::Idle {
            self.stage = Stage::Release;
        }
    }

    /// Stop immediately.
    pub fn kill(&mut self) {
        self.stage = Stage::Idle;
        self.level = 0.0;
    }

    pub fn is_idle(&self) -> bool {
        self.stage == Stage::Idle
    }

    pub fn is_releasing(&self) -> bool {
        self.stage == Stage::Release
    }

    pub fn level(&self) -> f32 {
        self.level
    }

    #[inline]
    pub fn tick(&mut self, c: &EnvCoefs) -> f32 {
        match self.stage {
            Stage::Idle => {}
            Stage::Attack => {
                self.level += c.attack_step;
                if self.level >= 1.0 {
                    self.level = 1.0;
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => {
                self.level += (c.sustain - self.level) * c.decay;
                if (self.level - c.sustain).abs() < 1e-4 {
                    self.level = c.sustain;
                    self.stage = Stage::Sustain;
                }
            }
            Stage::Sustain => self.level = c.sustain,
            Stage::Release => {
                self.level -= self.level * c.release;
                if self.level < 1e-4 {
                    self.kill();
                }
            }
        }
        self.level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_through_its_stages() {
        let sr = 48_000.0;
        let c = EnvCoefs::new(AdsrParams::new(0.01, 0.05, 0.5, 0.05), sr);
        let mut e = Envelope::new();
        assert_eq!(e.tick(&c), 0.0);
        e.note_on();
        let mut peak: f32 = 0.0;
        for _ in 0..(0.01 * sr) as usize + 2 {
            peak = peak.max(e.tick(&c));
        }
        assert!((peak - 1.0).abs() < 0.01, "attack reaches 1, got {peak}");
        for _ in 0..(0.5 * sr) as usize {
            e.tick(&c);
        }
        assert!((e.level() - 0.5).abs() < 1e-3);
        e.note_off();
        assert!(e.is_releasing());
        for _ in 0..(0.5 * sr) as usize {
            e.tick(&c);
        }
        assert!(e.is_idle());
    }
}
