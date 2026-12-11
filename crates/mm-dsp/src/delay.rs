//! Stereo feedback delay.

/// The longest delay time a [`Delay`] supports, in milliseconds.
pub const MAX_DELAY_MS: f32 = 2000.0;

/// Stereo feedback delay. The buffers are allocated once, in [`Delay::new`];
/// everything after that, including [`Delay::set`], is allocation-free.
#[derive(Clone, Debug)]
pub struct Delay {
    left: Vec<f32>,
    right: Vec<f32>,
    write: usize,
    sample_rate: f32,
    delay_frames: usize,
    feedback: f32,
    mix: f32,
}

impl Delay {
    pub fn new(time_ms: f32, feedback: f32, mix: f32, sample_rate: f32) -> Self {
        let size = (MAX_DELAY_MS * 0.001 * sample_rate).ceil() as usize + 2;
        let mut d = Self {
            left: vec![0.0; size],
            right: vec![0.0; size],
            write: 0,
            sample_rate,
            delay_frames: 1,
            feedback: 0.0,
            mix: 0.0,
        };
        d.set(time_ms, feedback, mix);
        d
    }

    /// Change the settings, keeping what is in the buffer.
    pub fn set(&mut self, time_ms: f32, feedback: f32, mix: f32) {
        let max = self.left.len() - 1;
        self.delay_frames =
            ((time_ms.max(0.0) * 0.001 * self.sample_rate).round() as usize).clamp(1, max);
        self.feedback = feedback.clamp(0.0, 0.95);
        self.mix = mix.clamp(0.0, 1.0);
    }

    /// Silence the echoes.
    pub fn reset(&mut self) {
        self.left.fill(0.0);
        self.right.fill(0.0);
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let n = self.left.len();
        let read = (self.write + n - self.delay_frames) % n;
        let (dl, dr) = (self.left[read], self.right[read]);
        self.left[self.write] = l + dl * self.feedback;
        self.right[self.write] = r + dr * self.feedback;
        self.write = (self.write + 1) % n;
        (l + dl * self.mix, r + dr * self.mix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_repeats_an_impulse_after_its_time_and_decays() {
        // 10 ms at 48 kHz is 480 frames; each repeat is half as loud.
        let mut d = Delay::new(10.0, 0.5, 1.0, 48_000.0);
        let mut out = Vec::new();
        for i in 0..1500 {
            let x = if i == 0 { 1.0 } else { 0.0 };
            out.push(d.tick(x, x).0);
        }
        assert_eq!(out[0], 1.0);
        assert!((out[480] - 1.0).abs() < 1e-6);
        assert!((out[960] - 0.5).abs() < 1e-6);
        assert!((out[1440] - 0.25).abs() < 1e-6);
        assert_eq!(out[100], 0.0);
        // Dry only when mix is zero.
        d.reset();
        d.set(10.0, 0.5, 0.0);
        assert_eq!(d.tick(0.3, 0.3), (0.3, 0.3));
    }
}
