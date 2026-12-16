//! Saturation and distortion: a waveshaper with drive, output level and mix.

/// How a [`Distortion`] shapes the signal. Every curve is odd and stays within
/// -1 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DistortionKind {
    /// `tanh`: tape-like saturation.
    #[default]
    Soft,
    /// Clips flat at full scale.
    Hard,
    /// Folds back down past full scale.
    Fold,
}

/// A stereo waveshaper. It has no memory beyond a short glide on its levels,
/// adds no delay and does not oversample, so hard settings alias.
#[derive(Clone, Copy, Debug)]
pub struct Distortion {
    kind: DistortionKind,
    drive: f32,
    output: f32,
    mix: f32,
    target: [f32; 3],
    coef: f32,
}

impl Distortion {
    /// `drive_db` goes in front of the curve and `output_db` after it, on the
    /// shaped signal only. `mix` is 0 (dry) to 1.
    pub fn new(
        kind: DistortionKind,
        drive_db: f32,
        output_db: f32,
        mix: f32,
        sample_rate: f32,
    ) -> Self {
        let mut d = Self {
            kind,
            drive: 0.0,
            output: 0.0,
            mix: 0.0,
            target: [0.0; 3],
            coef: 1.0 - (-1.0 / (0.005 * sample_rate)).exp(),
        };
        d.set(kind, drive_db, output_db, mix);
        d.reset();
        d
    }

    pub fn set(&mut self, kind: DistortionKind, drive_db: f32, output_db: f32, mix: f32) {
        let gain = |db: f32| 10f32.powf(db / 20.0);
        self.kind = kind;
        self.target = [gain(drive_db), gain(output_db), mix.clamp(0.0, 1.0)];
    }

    pub fn reset(&mut self) {
        [self.drive, self.output, self.mix] = self.target;
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        self.drive += (self.target[0] - self.drive) * self.coef;
        self.output += (self.target[1] - self.output) * self.coef;
        self.mix += (self.target[2] - self.mix) * self.coef;
        let shape = |x: f32| match self.kind {
            DistortionKind::Soft => x.tanh(),
            DistortionKind::Hard => x.clamp(-1.0, 1.0),
            // A triangle wave that is the identity between -1 and 1.
            DistortionKind::Fold => 1.0 - ((x + 1.0).rem_euclid(4.0) - 2.0).abs(),
        };
        let run = |x: f32| x + (shape(x * self.drive) * self.output - x) * self.mix;
        (run(l), run(r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DistortionKind::*;

    fn one(kind: DistortionKind, drive_db: f32, x: f32) -> f32 {
        Distortion::new(kind, drive_db, 0.0, 1.0, 48_000.0)
            .tick(x, x)
            .0
    }

    #[test]
    fn each_curve_has_its_shape() {
        assert!((one(Soft, 0.0, 0.5) - 0.5f32.tanh()).abs() < 1e-6);
        assert!((one(Hard, 0.0, 0.5) - 0.5).abs() < 1e-6);
        assert_eq!(one(Hard, 0.0, 3.0), 1.0);
        assert!((one(Fold, 0.0, 0.5) - 0.5).abs() < 1e-6);
        assert!((one(Fold, 0.0, 1.25) - 0.75).abs() < 1e-6);
        assert!((one(Fold, 0.0, -1.25) + 0.75).abs() < 1e-6);
        assert!((one(Fold, 0.0, 3.0) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn drive_is_in_decibels() {
        // +20 dB is ten times the level.
        assert!((one(Hard, 20.0, 0.05) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn saturation_adds_odd_harmonics_only() {
        let mut d = Distortion::new(Soft, 18.0, 0.0, 1.0, 48_000.0);
        let n = 48_000;
        let out: Vec<f32> = (0..n)
            .map(|i| {
                let x = 0.5 * (i as f64 * 100.0 * std::f64::consts::TAU / 48_000.0).sin() as f32;
                d.tick(x, x).0
            })
            .collect();
        let level = |hz: f64| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, y) in out.iter().enumerate() {
                let a = i as f64 * hz * std::f64::consts::TAU / 48_000.0;
                re += f64::from(*y) * a.cos();
                im += f64::from(*y) * a.sin();
            }
            2.0 * (re * re + im * im).sqrt() / n as f64
        };
        assert!(level(300.0) > 0.1);
        assert!(level(200.0) < 1e-3);
        assert!(level(400.0) < 1e-3);
    }

    #[test]
    fn output_and_mix_scale_the_result() {
        let mut d = Distortion::new(Hard, 40.0, -6.0, 1.0, 48_000.0);
        assert!((d.tick(1.0, 1.0).0 - 10f32.powf(-6.0 / 20.0)).abs() < 1e-5);
        let mut dry = Distortion::new(Hard, 40.0, -6.0, 0.0, 48_000.0);
        assert_eq!(dry.tick(0.3, -0.3), (0.3, -0.3));
    }

    #[test]
    fn a_changed_setting_glides() {
        let mut d = Distortion::new(Hard, 0.0, 0.0, 1.0, 48_000.0);
        d.set(Hard, 0.0, -24.0, 1.0);
        assert!(d.tick(0.5, 0.5).0 > 0.49);
        for _ in 0..48_000 {
            d.tick(0.5, 0.5);
        }
        assert!((d.tick(0.5, 0.5).0 - 0.5 * 10f32.powf(-24.0 / 20.0)).abs() < 1e-4);
    }
}
