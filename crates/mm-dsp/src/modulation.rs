//! Chorus, flanger and phaser: effects swept by a sine LFO.
//!
//! The LFO advances one sample at a time, so the output does not depend on how
//! the caller divides the audio into blocks. [`reset`](Chorus::reset) returns it
//! to phase zero, so a render from the start is repeatable.

use std::f32::consts::{FRAC_PI_2, TAU};

/// A sine LFO with a right-channel output a quarter cycle ahead.
#[derive(Clone, Copy, Debug)]
struct Lfo {
    phase: f64,
    inc: f64,
}

impl Lfo {
    fn set(&mut self, rate_hz: f32, sample_rate: f32) {
        self.inc = f64::from(rate_hz.clamp(0.0, 20.0)) / f64::from(sample_rate);
    }

    /// Left and right values in -1 to 1.
    #[inline]
    fn tick(&mut self) -> (f32, f32) {
        let a = self.phase as f32 * TAU;
        self.phase += self.inc;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        (a.sin(), (a + FRAC_PI_2).sin())
    }
}

/// A one-pole glide, so a setting that jumps does not click.
#[derive(Clone, Copy, Debug)]
struct Glide {
    value: f32,
    target: f32,
    coef: f32,
}

impl Glide {
    fn new(sample_rate: f32) -> Self {
        Self {
            value: 0.0,
            target: 0.0,
            coef: 1.0 - (-1.0 / (0.01 * sample_rate)).exp(),
        }
    }

    #[inline]
    fn tick(&mut self) -> f32 {
        self.value += (self.target - self.value) * self.coef;
        self.value
    }
}

/// A ring buffer read at a fractional delay.
#[derive(Clone, Debug)]
struct Line {
    buf: Vec<f32>,
    write: usize,
}

impl Line {
    fn new(seconds: f32, sample_rate: f32) -> Self {
        Self {
            buf: vec![0.0; (seconds * sample_rate).ceil() as usize + 4],
            write: 0,
        }
    }

    /// The sample written `delay` frames ago (at least 1), interpolated.
    #[inline]
    fn read(&self, delay: f32) -> f32 {
        let n = self.buf.len();
        let delay = delay.clamp(1.0, (n - 2) as f32);
        let whole = delay as usize;
        let frac = delay - whole as f32;
        let a = self.buf[(self.write + n - whole) % n];
        let b = self.buf[(self.write + n - whole - 1) % n];
        a + (b - a) * frac
    }

    #[inline]
    fn push(&mut self, x: f32) {
        // Keep a decaying feedback path out of the slow denormal range.
        self.buf[self.write] = if x.abs() < 1e-20 { 0.0 } else { x };
        self.write = (self.write + 1) % self.buf.len();
    }
}

/// Stereo chorus: each channel plus a copy of itself delayed by 15 ms, the
/// delay swept up to 7 ms either way. The channels sweep a quarter cycle apart.
#[derive(Clone, Debug)]
pub struct Chorus {
    lines: [Line; 2],
    lfo: Lfo,
    depth: Glide,
    mix: Glide,
    sample_rate: f32,
}

impl Chorus {
    pub const BASE_MS: f32 = 15.0;
    pub const SWEEP_MS: f32 = 7.0;

    /// `depth` and `mix` are 0 to 1. Allocates, so build it off the audio thread.
    pub fn new(rate_hz: f32, depth: f32, mix: f32, sample_rate: f32) -> Self {
        let line = Line::new(0.03, sample_rate);
        let mut c = Self {
            lines: [line.clone(), line],
            lfo: Lfo {
                phase: 0.0,
                inc: 0.0,
            },
            depth: Glide::new(sample_rate),
            mix: Glide::new(sample_rate),
            sample_rate,
        };
        c.set(rate_hz, depth, mix);
        c.reset();
        c
    }

    pub fn set(&mut self, rate_hz: f32, depth: f32, mix: f32) {
        self.lfo.set(rate_hz, self.sample_rate);
        self.depth.target = depth.clamp(0.0, 1.0);
        self.mix.target = mix.clamp(0.0, 1.0);
    }

    pub fn reset(&mut self) {
        for line in &mut self.lines {
            line.buf.fill(0.0);
        }
        self.lfo.phase = 0.0;
        self.depth.value = self.depth.target;
        self.mix.value = self.mix.target;
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (ml, mr) = self.lfo.tick();
        let (depth, mix) = (self.depth.tick(), self.mix.tick());
        let ms = self.sample_rate * 0.001;
        let delay = |m: f32| (Self::BASE_MS + Self::SWEEP_MS * depth * m) * ms;
        let mut run = |i: usize, x: f32, m: f32| {
            self.lines[i].push(x);
            // The newest sample is one frame back after the push.
            let wet = self.lines[i].read(delay(m) + 1.0);
            x + (wet - x) * mix
        };
        (run(0, l, ml), run(1, r, mr))
    }
}

/// Stereo flanger: a very short delay swept between 0.5 ms and 5.5 ms, with
/// feedback, mixed with the dry signal. At `mix` 0.5 the comb notches are deepest.
#[derive(Clone, Debug)]
pub struct Flanger {
    lines: [Line; 2],
    lfo: Lfo,
    depth: Glide,
    feedback: Glide,
    mix: Glide,
    sample_rate: f32,
}

impl Flanger {
    /// The delay at the middle of the sweep, which is where `depth` 0 holds it.
    pub const CENTER_MS: f32 = 3.0;
    pub const SWEEP_MS: f32 = 2.5;

    /// `depth` and `mix` are 0 to 1, `feedback` 0 to 0.95. Allocates.
    pub fn new(rate_hz: f32, depth: f32, feedback: f32, mix: f32, sample_rate: f32) -> Self {
        let line = Line::new(0.008, sample_rate);
        let mut f = Self {
            lines: [line.clone(), line],
            lfo: Lfo {
                phase: 0.0,
                inc: 0.0,
            },
            depth: Glide::new(sample_rate),
            feedback: Glide::new(sample_rate),
            mix: Glide::new(sample_rate),
            sample_rate,
        };
        f.set(rate_hz, depth, feedback, mix);
        f.reset();
        f
    }

    pub fn set(&mut self, rate_hz: f32, depth: f32, feedback: f32, mix: f32) {
        self.lfo.set(rate_hz, self.sample_rate);
        self.depth.target = depth.clamp(0.0, 1.0);
        self.feedback.target = feedback.clamp(0.0, 0.95);
        self.mix.target = mix.clamp(0.0, 1.0);
    }

    pub fn reset(&mut self) {
        for line in &mut self.lines {
            line.buf.fill(0.0);
        }
        self.lfo.phase = 0.0;
        for g in [&mut self.depth, &mut self.feedback, &mut self.mix] {
            g.value = g.target;
        }
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (ml, mr) = self.lfo.tick();
        let (depth, feedback, mix) = (self.depth.tick(), self.feedback.tick(), self.mix.tick());
        let ms = self.sample_rate * 0.001;
        let delay = |m: f32| (Self::CENTER_MS + Self::SWEEP_MS * depth * m) * ms;
        let mut run = |i: usize, x: f32, m: f32| {
            // Read before writing: the newest sample in the line is one frame old.
            let wet = self.lines[i].read(delay(m));
            self.lines[i].push(x + wet * feedback);
            x + (wet - x) * mix
        };
        (run(0, l, ml), run(1, r, mr))
    }
}

/// Stereo phaser: four first-order all-pass stages whose corner sweeps up to
/// two and a half octaves either side of 800 Hz, with feedback, mixed with the
/// dry signal. At `mix` 0.5 there are two full notches.
#[derive(Clone, Debug)]
pub struct Phaser {
    /// Each channel's stage memories.
    state: [[f32; Self::STAGES]; 2],
    last: [f32; 2],
    coef: [f32; 2],
    countdown: u32,
    lfo: Lfo,
    depth: Glide,
    feedback: Glide,
    mix: Glide,
    sample_rate: f32,
}

impl Phaser {
    pub const STAGES: usize = 4;
    pub const CENTER_HZ: f32 = 800.0;
    pub const SWEEP_OCTAVES: f32 = 2.5;

    /// `depth` and `mix` are 0 to 1, `feedback` 0 to 0.95.
    pub fn new(rate_hz: f32, depth: f32, feedback: f32, mix: f32, sample_rate: f32) -> Self {
        let mut p = Self {
            state: [[0.0; Self::STAGES]; 2],
            last: [0.0; 2],
            coef: [0.0; 2],
            countdown: 0,
            lfo: Lfo {
                phase: 0.0,
                inc: 0.0,
            },
            depth: Glide::new(sample_rate),
            feedback: Glide::new(sample_rate),
            mix: Glide::new(sample_rate),
            sample_rate,
        };
        p.set(rate_hz, depth, feedback, mix);
        p.reset();
        p
    }

    pub fn set(&mut self, rate_hz: f32, depth: f32, feedback: f32, mix: f32) {
        self.lfo.set(rate_hz, self.sample_rate);
        self.depth.target = depth.clamp(0.0, 1.0);
        self.feedback.target = feedback.clamp(0.0, 0.95);
        self.mix.target = mix.clamp(0.0, 1.0);
    }

    pub fn reset(&mut self) {
        self.state = [[0.0; Self::STAGES]; 2];
        self.last = [0.0; 2];
        self.countdown = 0;
        self.lfo.phase = 0.0;
        for g in [&mut self.depth, &mut self.feedback, &mut self.mix] {
            g.value = g.target;
        }
    }

    fn coefficient(&self, lfo: f32, depth: f32) -> f32 {
        let hz = Self::CENTER_HZ * 2f32.powf(Self::SWEEP_OCTAVES * depth * lfo);
        let t = (FRAC_PI_2 * 2.0 * hz.min(self.sample_rate * 0.45) / self.sample_rate).tan();
        (t - 1.0) / (t + 1.0)
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (ml, mr) = self.lfo.tick();
        let (depth, feedback, mix) = (self.depth.tick(), self.feedback.tick(), self.mix.tick());
        // The corner moves slowly; working it out every 16 samples is plenty.
        if self.countdown == 0 {
            self.coef = [self.coefficient(ml, depth), self.coefficient(mr, depth)];
            self.countdown = 16;
        }
        self.countdown -= 1;
        let mut run = |i: usize, x: f32| {
            let c = self.coef[i];
            let mut y = x + self.last[i] * feedback;
            for z in &mut self.state[i] {
                let out = c * y + *z;
                *z = y - c * out;
                if z.abs() < 1e-20 {
                    *z = 0.0;
                }
                y = out;
            }
            self.last[i] = y;
            x + (y - x) * mix
        };
        (run(0, l), run(1, r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    const SR: f32 = 48_000.0;

    /// Steady-state gain of a sine at `hz` through `f` (left channel).
    fn gain_at(hz: f32, mut f: impl FnMut(f32) -> f32) -> f32 {
        let (mut sum, mut reference) = (0.0f64, 0.0f64);
        for i in 0..48_000 {
            let x = (i as f64 * f64::from(hz) * std::f64::consts::TAU / 48_000.0).sin() as f32;
            let y = f(x);
            if i >= 24_000 {
                sum += f64::from(y * y);
                reference += f64::from(x * x);
            }
        }
        (sum / reference).sqrt() as f32
    }

    #[test]
    fn a_still_chorus_is_the_signal_plus_a_15_ms_copy() {
        let mut c = Chorus::new(1.0, 0.0, 0.5, SR);
        let out: Vec<f32> = (0..1500)
            .map(|i| {
                let x = if i == 0 { 1.0 } else { 0.0 };
                c.tick(x, x).0
            })
            .collect();
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!((out[720] - 0.5).abs() < 1e-3, "{}", out[720]);
        let rest: f32 = out
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 0 && !(719..=721).contains(i))
            .map(|(_, v)| v.abs())
            .sum();
        assert!(rest < 1e-3, "{rest}");
    }

    #[test]
    fn the_chorus_delay_follows_its_lfo() {
        // At 1 Hz the left LFO is at its top after a quarter second and at its
        // bottom after three quarters.
        for (at, ms) in [(12_000usize, 22.0f32), (36_000, 8.0)] {
            let mut c = Chorus::new(1.0, 1.0, 1.0, SR);
            let expected = (ms * 48.0) as usize;
            let impulse = at - expected;
            let mut best = (0, 0.0f32);
            for i in 0..at + 2000 {
                let x = if i == impulse { 1.0 } else { 0.0 };
                let y = c.tick(x, x).0.abs();
                if y > best.1 {
                    best = (i, y);
                }
            }
            assert!(best.0.abs_diff(at) <= 3, "{} against {at}", best.0);
        }
    }

    #[test]
    fn the_chorus_widens_a_mono_signal() {
        let mut c = Chorus::new(2.0, 1.0, 0.5, SR);
        let mut difference = 0.0;
        for i in 0..48_000 {
            let x = (i as f32 * 0.05).sin();
            let (l, r) = c.tick(x, x);
            difference += (l - r).abs();
        }
        assert!(difference / 48_000.0 > 0.05);
    }

    #[test]
    fn a_still_flanger_is_a_comb() {
        // 3 ms: notches at odd multiples of 166.7 Hz, peaks at multiples of 333.3 Hz.
        let at = |hz: f32| {
            let mut f = Flanger::new(1.0, 0.0, 0.0, 0.5, SR);
            gain_at(hz, move |x| f.tick(x, x).0)
        };
        assert!(at(500.0 / 3.0) < 0.01);
        assert!(at(2500.0 / 3.0) < 0.01);
        assert!((at(1000.0 / 3.0) - 1.0).abs() < 0.01);
    }

    #[test]
    fn flanger_feedback_raises_the_peaks_and_stays_finite() {
        let at = |feedback: f32| {
            let mut f = Flanger::new(1.0, 0.0, feedback, 1.0, SR);
            gain_at(1000.0 / 3.0, move |x| f.tick(x, x).0)
        };
        // A comb with feedback g peaks at 1 / (1 - g).
        assert!((at(0.5) - 2.0).abs() < 0.03, "{}", at(0.5));
        assert!(at(0.95).is_finite());
    }

    #[test]
    fn a_still_phaser_has_notches_where_the_stages_add_to_half_a_turn() {
        // Each stage turns the phase by 2 atan(tan(w/2) / tan(wc/2)); four of
        // them reach 180 degrees where each has turned 45, and 540 where each
        // has turned 135.
        let t = (PI * Phaser::CENTER_HZ / SR).tan();
        let notch = |each: f32| (t * (each / 2.0).tan()).atan() * SR / PI;
        let at = |hz: f32| {
            let mut p = Phaser::new(1.0, 0.0, 0.0, 0.5, SR);
            gain_at(hz, move |x| p.tick(x, x).0)
        };
        assert!(at(notch(PI / 4.0)) < 0.02);
        assert!(at(notch(3.0 * PI / 4.0)) < 0.02);
        assert!((at(Phaser::CENTER_HZ) - 1.0).abs() < 0.02);
    }

    #[test]
    fn a_fully_wet_phaser_changes_phase_and_not_level() {
        for hz in [100.0, 800.0, 5000.0] {
            let mut p = Phaser::new(1.0, 0.0, 0.0, 1.0, SR);
            let g = gain_at(hz, move |x| p.tick(x, x).0);
            assert!((g - 1.0).abs() < 0.01, "{hz} Hz: {g}");
        }
    }

    #[test]
    fn a_swept_phaser_with_full_feedback_stays_bounded() {
        let mut p = Phaser::new(5.0, 1.0, 0.95, 0.5, SR);
        for i in 0..480_000u32 {
            let x = ((i.wrapping_mul(2_654_435_761) >> 8) as f32 / 16_777_216.0) - 0.5;
            let (l, r) = p.tick(x, x);
            assert!(l.abs() < 40.0 && r.abs() < 40.0);
        }
    }

    #[test]
    fn mix_at_zero_is_the_dry_signal() {
        let mut c = Chorus::new(3.0, 1.0, 0.0, SR);
        let mut f = Flanger::new(3.0, 1.0, 0.7, 0.0, SR);
        let mut p = Phaser::new(3.0, 1.0, 0.7, 0.0, SR);
        for i in 0..5000 {
            let x = (i as f32 * 0.03).sin();
            assert_eq!(c.tick(x, -x), (x, -x));
            assert_eq!(f.tick(x, -x), (x, -x));
            assert_eq!(p.tick(x, -x), (x, -x));
        }
    }

    #[test]
    fn reset_repeats_the_same_output() {
        let mut p = Phaser::new(3.0, 0.8, 0.5, 0.5, SR);
        let mut f = Flanger::new(3.0, 0.8, 0.5, 0.5, SR);
        let mut run = |p: &mut Phaser, f: &mut Flanger| -> Vec<(f32, f32)> {
            (0..4000)
                .map(|i| {
                    let x = (i as f32 * 0.07).sin();
                    let (l, r) = p.tick(x, x);
                    f.tick(l, r)
                })
                .collect()
        };
        let first = run(&mut p, &mut f);
        p.reset();
        f.reset();
        assert_eq!(run(&mut p, &mut f), first);
    }
}
