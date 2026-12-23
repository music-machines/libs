//! Dynamics that see what is coming: the audio is delayed, and the gain is
//! worked out from the signal that has not come out yet.
//!
//! Everything is allocated by `new`, so `tick` is safe on the audio thread. The
//! delay is fixed for the life of a processor; its caller reports it as latency.

use std::collections::VecDeque;

/// A stereo delay of a fixed number of frames.
#[derive(Clone, Debug)]
pub struct DelayLine {
    buf: Vec<(f32, f32)>,
    at: usize,
}

impl DelayLine {
    pub fn new(frames: usize) -> Self {
        Self {
            buf: vec![(0.0, 0.0); frames],
            at: 0,
        }
    }

    /// Frames between a sample going in and coming out.
    pub fn frames(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        if self.buf.is_empty() {
            return (l, r);
        }
        let out = std::mem::replace(&mut self.buf[self.at], (l, r));
        self.at = (self.at + 1) % self.buf.len();
        out
    }

    pub fn clear(&mut self) {
        self.buf.fill((0.0, 0.0));
    }
}

/// The lowest of the last `span` values, in constant time each.
#[derive(Clone, Debug)]
struct SlidingMin {
    /// (frame, value), values rising from the front.
    queue: VecDeque<(u64, f32)>,
    span: u64,
    frame: u64,
}

impl SlidingMin {
    fn new(span: usize) -> Self {
        Self {
            queue: VecDeque::with_capacity(span + 1),
            span: span as u64,
            frame: 0,
        }
    }

    #[inline]
    fn push(&mut self, value: f32) -> f32 {
        while self.queue.back().is_some_and(|&(_, v)| v >= value) {
            self.queue.pop_back();
        }
        if self
            .queue
            .front()
            .is_some_and(|&(at, _)| at + self.span <= self.frame)
        {
            self.queue.pop_front();
        }
        self.queue.push_back((self.frame, value));
        self.frame += 1;
        self.queue.front().map_or(value, |&(_, v)| v)
    }
}

/// The mean of the last `n` values.
#[derive(Clone, Debug)]
struct Mean {
    values: Vec<f32>,
    at: usize,
    sum: f64,
}

impl Mean {
    fn new(n: usize, start: f32) -> Self {
        Self {
            values: vec![start; n.max(1)],
            at: 0,
            sum: f64::from(start) * n.max(1) as f64,
        }
    }

    #[inline]
    fn push(&mut self, value: f32) -> f32 {
        self.sum += f64::from(value) - f64::from(self.values[self.at]);
        self.values[self.at] = value;
        self.at = (self.at + 1) % self.values.len();
        (self.sum / self.values.len() as f64) as f32
    }
}

/// A brickwall limiter that looks ahead: instead of dropping its gain on the
/// sample that would pass the ceiling, as [`crate::Limiter`] does, it glides
/// down over the frames before it, which distorts much less.
#[derive(Clone, Debug)]
pub struct LookaheadLimiter {
    drive: f32,
    ceiling: f32,
    recover: f32,
    delay: DelayLine,
    lowest: SlidingMin,
    smooth: Mean,
    released: f32,
    dry: (f32, f32),
}

impl LookaheadLimiter {
    /// The delay, and the time the gain takes to come down, is `frames`.
    pub fn new(
        input_db: f32,
        ceiling_db: f32,
        release_ms: f32,
        frames: usize,
        sample_rate: f32,
    ) -> Self {
        let linear = |db: f32| 10f32.powf(db / 20.0);
        Self {
            drive: linear(input_db),
            ceiling: linear(ceiling_db),
            recover: 1.0 - (-1.0 / (release_ms.max(0.1) * 0.001 * sample_rate)).exp(),
            delay: DelayLine::new(frames),
            // The sample leaving and the `frames` behind it.
            lowest: SlidingMin::new(frames + 1),
            smooth: Mean::new(frames, 1.0),
            released: 1.0,
            dry: (0.0, 0.0),
        }
    }

    pub fn frames(&self) -> usize {
        self.delay.frames()
    }

    /// Change the settings, keeping what is in the delay and the gain. The delay
    /// stays as it was made. Real-time safe.
    pub fn set(&mut self, input_db: f32, ceiling_db: f32, release_ms: f32, sample_rate: f32) {
        let linear = |db: f32| 10f32.powf(db / 20.0);
        self.drive = linear(input_db);
        self.ceiling = linear(ceiling_db);
        self.recover = 1.0 - (-1.0 / (release_ms.max(0.1) * 0.001 * sample_rate)).exp();
    }

    /// The input as it was `frames` ago, untouched: what a bypassed limiter
    /// puts out, so that it stays as late as it was.
    pub fn dry(&self) -> (f32, f32) {
        self.dry
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let driven = (l * self.drive, r * self.drive);
        let peak = driven.0.abs().max(driven.1.abs());
        let needed = if peak > self.ceiling {
            self.ceiling / peak
        } else {
            1.0
        };
        // Every value of `released` from a sample's arrival to its leaving is
        // at most what it needs, so their mean is too.
        let lowest = self.lowest.push(needed);
        self.released = lowest.min(self.released + (1.0 - self.released) * self.recover);
        let gain = self.smooth.push(self.released);
        // Both delays are of what arrived, so that bypass is exact.
        let (dl, dr) = self.delay.tick(l, r);
        self.dry = (dl, dr);
        // Rounding must not take a sample over.
        let hold = |x: f32| (x * self.drive * gain).clamp(-self.ceiling, self.ceiling);
        (hold(dl), hold(dr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    #[test]
    fn a_delay_line_delays_by_its_length() {
        let mut d = DelayLine::new(3);
        let out: Vec<f32> = (1..=6).map(|i| d.tick(i as f32, 0.0).0).collect();
        assert_eq!(out, [0.0, 0.0, 0.0, 1.0, 2.0, 3.0]);
        assert_eq!(DelayLine::new(0).tick(0.5, -0.5), (0.5, -0.5));
    }

    #[test]
    fn nothing_passes_the_ceiling_and_the_gain_comes_down_before_the_peak() {
        let ceiling = 10f32.powf(-6.0 / 20.0);
        let mut limit = LookaheadLimiter::new(0.0, -6.0, 50.0, 240, SR);
        let input = |i: usize| match i {
            // A quiet tone with a loud spike and then a loud burst.
            1000 => 2.0,
            3000..=3500 => 1.5 * (i as f32 * 0.3).sin(),
            _ => 0.1,
        };
        let out: Vec<f32> = (0..30_000)
            .map(|i| limit.tick(input(i), -input(i)).0)
            .collect();
        assert!(out.iter().all(|v| v.abs() <= ceiling), "over the ceiling");
        // The spike comes out 240 frames late, at the ceiling.
        assert!((out[1240] - ceiling).abs() < 1e-3, "{}", out[1240]);
        // Well before it the signal is untouched, and just before it is already
        // part of the way down: no step.
        assert!((out[900] - 0.1).abs() < 1e-6);
        assert!(out[1180] < 0.09 && out[1180] > 0.03, "{}", out[1180]);
        let steps = out[1000..1239]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(steps < 0.002, "{steps}");
        // And it recovers.
        assert!((out[29_999] - 0.1).abs() < 1e-3);
    }

    #[test]
    fn it_holds_any_signal_and_drive_under_the_ceiling() {
        for frames in [1, 7, 96, 960] {
            let mut limit = LookaheadLimiter::new(18.0, -1.0, 5.0, frames, SR);
            let ceiling = 10f32.powf(-1.0 / 20.0);
            let mut seed = 1u32;
            for _ in 0..20_000 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let x = (seed >> 8) as f32 / (1 << 23) as f32 - 1.0;
                let (l, r) = limit.tick(x, x * 0.3);
                assert!(l.abs() <= ceiling && r.abs() <= ceiling);
            }
        }
    }

    #[test]
    fn quiet_audio_is_only_delayed_and_the_dry_is_the_delayed_input() {
        let mut limit = LookaheadLimiter::new(0.0, 0.0, 50.0, 10, SR);
        for i in 0..100 {
            let out = limit.tick(i as f32 * 0.001, 0.0).0;
            let want = if i < 10 { 0.0 } else { (i - 10) as f32 * 0.001 };
            assert!((out - want).abs() < 1e-7, "{i}: {out}");
            assert_eq!(limit.dry().0, want);
        }
    }
}
