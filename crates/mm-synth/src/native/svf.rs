//! A state-variable filter whose cutoff can move every few samples without
//! blowing up (the topology-preserving form of Zavalishin).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Low,
    High,
    Band,
    Notch,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SvfCoefs {
    k: f32,
    a1: f32,
    a2: f32,
    a3: f32,
}

impl SvfCoefs {
    /// `resonance` is 0 (flat) to 1 (close to oscillating).
    pub(crate) fn new(cutoff_hz: f32, resonance: f32, sample_rate: f32) -> Self {
        let hz = cutoff_hz.clamp(10.0, sample_rate * 0.45);
        let g = (std::f32::consts::PI * hz / sample_rate).tan();
        let k = std::f32::consts::SQRT_2
            - (std::f32::consts::SQRT_2 - 0.05) * resonance.clamp(0.0, 1.0);
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        Self {
            k,
            a1,
            a2,
            a3: g * a2,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Svf {
    ic1: f32,
    ic2: f32,
}

impl Svf {
    #[inline]
    pub(crate) fn tick(&mut self, c: &SvfCoefs, mode: Mode, x: f32) -> f32 {
        let v3 = x - self.ic2;
        let v1 = c.a1 * self.ic1 + c.a2 * v3;
        let v2 = self.ic2 + c.a2 * self.ic1 + c.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        match mode {
            Mode::Low => v2,
            Mode::High => x - c.k * v1 - v2,
            // Unity at the centre whatever the resonance.
            Mode::Band => c.k * v1,
            Mode::Notch => x - c.k * v1,
        }
    }
}
