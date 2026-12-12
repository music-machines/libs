//! Stereo balance ("pan") with click-free changes.
//!
//! # The law
//!
//! A pan position `p` runs from `-1.0` (hard left) through `0.0` (centre) to
//! `1.0` (hard right). This is a *balance* law, not a mono-source panner:
//!
//! ```text
//! left gain  = 1 - max(p, 0)
//! right gain = 1 + min(p, 0)
//! ```
//!
//! The near side is never changed and the far side is turned down linearly,
//! reaching silence at the extreme. Nothing is boosted, so panning cannot clip
//! a signal that did not already clip. A stereo signal at centre passes through
//! untouched, and a signal that is already off to one side keeps its image
//! instead of being summed to mono. Positions outside `-1.0..=1.0` are clamped
//! and a NaN or infinite position is treated as centre.
//!
//! Because the law is linear in amplitude, a centred mono source panned hard
//! to one side loses 6 dB of total power rather than keeping it constant.

/// The left and right gains for pan position `pan`, using the law above.
///
/// ```
/// use mm_dsp::balance_gains;
/// assert_eq!(balance_gains(0.0), (1.0, 1.0));
/// assert_eq!(balance_gains(0.5), (0.5, 1.0));
/// assert_eq!(balance_gains(-1.0), (1.0, 0.0));
/// ```
#[inline]
pub fn balance_gains(pan: f32) -> (f32, f32) {
    let p = if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    (1.0 - p.max(0.0), 1.0 + p.min(0.0))
}

fn sides(gain: f32, pan: f32) -> (f32, f32) {
    let g = if gain.is_finite() { gain.max(0.0) } else { 0.0 };
    let (l, r) = balance_gains(pan);
    (g * l, g * r)
}

/// Applies [`balance_gains`] to a stereo signal. When the position changes,
/// each side's gain moves to its new value in a straight line over a fixed
/// time, however the audio is split into blocks, so a change never clicks.
///
/// [`Panner::set_pan`] and [`Panner::tick`] never allocate.
#[derive(Clone, Copy, Debug)]
pub struct Panner {
    current: (f32, f32),
    target: (f32, f32),
    step: (f32, f32),
    remaining: u32,
    ramp_frames: u32,
}

impl Panner {
    /// Start at `pan` with no ramp pending. A change later takes `ramp_ms`
    /// milliseconds (`0.0` makes it instant).
    pub fn new(pan: f32, sample_rate: f32, ramp_ms: f32) -> Self {
        Self::with_gain(1.0, pan, sample_rate, ramp_ms)
    }

    /// Like [`Panner::new`], with an overall linear `gain` applied on top of
    /// the balance (a channel fader). See [`Panner::set_gain_and_pan`].
    pub fn with_gain(gain: f32, pan: f32, sample_rate: f32, ramp_ms: f32) -> Self {
        let gains = sides(gain, pan);
        Self {
            current: gains,
            target: gains,
            step: (0.0, 0.0),
            remaining: 0,
            ramp_frames: (ramp_ms.max(0.0) * 0.001 * sample_rate).round() as u32,
        }
    }

    /// Move toward a new position. A ramp already under way restarts from
    /// wherever the gains are now.
    pub fn set_pan(&mut self, pan: f32) {
        self.set_gain_and_pan(1.0, pan);
    }

    /// Move toward a new overall gain and position together. The gain
    /// multiplies both sides after the balance law, so it can boost; a
    /// negative or non-finite gain is treated as silence.
    pub fn set_gain_and_pan(&mut self, gain: f32, pan: f32) {
        let target = sides(gain, pan);
        if target == self.target {
            return;
        }
        self.target = target;
        if self.ramp_frames == 0 {
            self.current = target;
            self.remaining = 0;
        } else {
            self.remaining = self.ramp_frames;
            let n = self.ramp_frames as f32;
            self.step = (
                (target.0 - self.current.0) / n,
                (target.1 - self.current.1) / n,
            );
        }
    }

    /// The gains the next sample will use.
    pub fn gains(&self) -> (f32, f32) {
        self.current
    }

    /// Whether a ramp is still under way.
    pub fn is_ramping(&self) -> bool {
        self.remaining > 0
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let out = (l * self.current.0, r * self.current.1);
        if self.remaining > 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                self.current = self.target;
            } else {
                self.current.0 += self.step.0;
                self.current.1 += self.step.1;
            }
        }
        out
    }

    /// Pan a block in place. Only the first `min(l.len(), r.len())` frames
    /// are processed.
    pub fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        for (l, r) in l.iter_mut().zip(r.iter_mut()) {
            (*l, *r) = self.tick(*l, *r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn law_turns_the_far_side_down_and_never_boosts() {
        assert_eq!(balance_gains(0.0), (1.0, 1.0));
        assert_eq!(balance_gains(1.0), (0.0, 1.0));
        assert_eq!(balance_gains(-1.0), (1.0, 0.0));
        assert_eq!(balance_gains(0.25), (0.75, 1.0));
        assert_eq!(balance_gains(-0.25), (1.0, 0.75));
        for i in -100..=100 {
            let (l, r) = balance_gains(i as f32 / 100.0);
            assert!((0.0..=1.0).contains(&l) && (0.0..=1.0).contains(&r));
            assert!(l == 1.0 || r == 1.0, "the near side is untouched");
        }
    }

    #[test]
    fn out_of_range_and_non_finite_positions_are_safe() {
        assert_eq!(balance_gains(7.0), (0.0, 1.0));
        assert_eq!(balance_gains(-7.0), (1.0, 0.0));
        assert_eq!(balance_gains(f32::NAN), (1.0, 1.0));
        assert_eq!(balance_gains(f32::INFINITY), (1.0, 1.0));
    }

    #[test]
    fn centre_is_transparent() {
        let mut p = Panner::new(0.0, 48_000.0, 10.0);
        assert_eq!(p.tick(0.3, -0.7), (0.3, -0.7));
    }

    #[test]
    fn change_ramps_linearly_over_the_ramp_time_and_lands_exactly() {
        // 10 ms at 48 kHz is 480 frames.
        let mut p = Panner::new(0.0, 48_000.0, 10.0);
        p.set_pan(1.0);
        assert!(p.is_ramping());
        let left: Vec<f32> = (0..600).map(|_| p.tick(1.0, 1.0).0).collect();
        assert_eq!(left[0], 1.0, "the first frame uses the old gain");
        assert!((left[240] - 0.5).abs() < 1e-4, "halfway: {}", left[240]);
        assert!(left.windows(2).all(|w| w[1] <= w[0]), "monotonic");
        assert_eq!(left[480], 0.0);
        assert_eq!(left[599], 0.0);
        assert!(!p.is_ramping());
    }

    #[test]
    fn ramp_continues_across_blocks_whatever_their_size() {
        let mut whole = Panner::new(0.0, 48_000.0, 10.0);
        let mut split = whole;
        whole.set_pan(-0.8);
        split.set_pan(-0.8);
        let (mut wl, mut wr) = (vec![1.0f32; 700], vec![1.0f32; 700]);
        whole.process(&mut wl, &mut wr);
        let (mut sl, mut sr) = (vec![1.0f32; 700], vec![1.0f32; 700]);
        for (cl, cr) in sl.chunks_mut(64).zip(sr.chunks_mut(64)) {
            split.process(cl, cr);
        }
        assert_eq!(wl, sl);
        assert_eq!(wr, sr);
        assert!((wr[699] - 0.2).abs() < 1e-6);
    }

    #[test]
    fn retargeting_mid_ramp_starts_from_the_current_gain() {
        let mut p = Panner::new(0.0, 48_000.0, 10.0);
        p.set_pan(1.0);
        for _ in 0..240 {
            p.tick(1.0, 1.0);
        }
        let mid = p.gains().0;
        p.set_pan(0.0);
        let next = p.tick(1.0, 1.0).0;
        assert!((next - mid).abs() < 1e-6, "no jump: {mid} -> {next}");
    }

    #[test]
    fn gain_and_pan_ramp_together_and_bad_gain_is_silence() {
        let mut p = Panner::with_gain(0.5, 0.0, 48_000.0, 10.0);
        assert_eq!(p.tick(1.0, 1.0), (0.5, 0.5));
        p.set_gain_and_pan(2.0, 0.5);
        for _ in 0..480 {
            p.tick(1.0, 1.0);
        }
        assert_eq!(p.gains(), (1.0, 2.0));
        p.set_gain_and_pan(f32::NAN, 0.0);
        for _ in 0..480 {
            p.tick(1.0, 1.0);
        }
        assert_eq!(p.gains(), (0.0, 0.0));
    }

    #[test]
    fn zero_ramp_is_instant_and_repeating_a_position_is_a_no_op() {
        let mut p = Panner::new(0.0, 48_000.0, 0.0);
        p.set_pan(0.5);
        assert_eq!(p.tick(1.0, 1.0), (0.5, 1.0));
        let mut q = Panner::new(0.5, 48_000.0, 10.0);
        q.set_pan(0.5);
        assert!(!q.is_ramping());
    }
}
