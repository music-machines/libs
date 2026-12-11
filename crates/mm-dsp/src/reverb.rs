//! Stereo reverb.

const COMB_TUNING: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASS_TUNING: [usize; 4] = [556, 441, 341, 225];
/// Right channel delay lines are this much longer than the left's, widening the image.
const STEREO_SPREAD: usize = 23;

#[derive(Clone, Debug)]
struct Comb {
    buf: Vec<f32>,
    pos: usize,
    store: f32,
}

impl Comb {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            pos: 0,
            store: 0.0,
        }
    }

    #[inline]
    fn tick(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let out = self.buf[self.pos];
        self.store = out * (1.0 - damp) + self.store * damp;
        self.buf[self.pos] = x + self.store * feedback;
        self.pos += 1;
        if self.pos == self.buf.len() {
            self.pos = 0;
        }
        out
    }
}

#[derive(Clone, Debug)]
struct Allpass {
    buf: Vec<f32>,
    pos: usize,
}

impl Allpass {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len.max(1)],
            pos: 0,
        }
    }

    #[inline]
    fn tick(&mut self, x: f32) -> f32 {
        let delayed = self.buf[self.pos];
        self.buf[self.pos] = x + delayed * 0.5;
        self.pos += 1;
        if self.pos == self.buf.len() {
            self.pos = 0;
        }
        delayed - x
    }
}

/// Stereo reverb in the Schroeder/Moorer style: eight damped comb filters in
/// parallel, then four allpass filters in series, per channel. All buffers are
/// allocated in [`Reverb::new`]; [`Reverb::set`] and [`Reverb::tick`] never allocate.
#[derive(Clone, Debug)]
pub struct Reverb {
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
    feedback: f32,
    damp: f32,
    mix: f32,
}

impl Reverb {
    /// `room` and `damping` and `mix` are all 0 to 1.
    pub fn new(room: f32, damping: f32, mix: f32, sample_rate: f32) -> Self {
        let scale = sample_rate / 44_100.0;
        let size = |n: usize, extra: usize| ((n + extra) as f32 * scale).round() as usize;
        let side = |extra: usize| {
            (
                COMB_TUNING
                    .iter()
                    .map(|&n| Comb::new(size(n, extra)))
                    .collect(),
                ALLPASS_TUNING
                    .iter()
                    .map(|&n| Allpass::new(size(n, extra)))
                    .collect(),
            )
        };
        let (cl, al) = side(0);
        let (cr, ar) = side(STEREO_SPREAD);
        let mut r = Self {
            combs: [cl, cr],
            allpasses: [al, ar],
            feedback: 0.0,
            damp: 0.0,
            mix: 0.0,
        };
        r.set(room, damping, mix);
        r
    }

    /// Change the settings, keeping what is in the buffers.
    pub fn set(&mut self, room: f32, damping: f32, mix: f32) {
        self.feedback = 0.7 + 0.28 * room.clamp(0.0, 1.0);
        self.damp = 0.4 * damping.clamp(0.0, 1.0);
        self.mix = mix.clamp(0.0, 1.0);
    }

    /// Silence the tail.
    pub fn reset(&mut self) {
        for c in self.combs.iter_mut().flatten() {
            c.buf.fill(0.0);
            c.store = 0.0;
        }
        for a in self.allpasses.iter_mut().flatten() {
            a.buf.fill(0.0);
        }
    }

    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        let input = (l + r) * 0.015;
        let mut wet = [0.0f32; 2];
        for (ch, out) in wet.iter_mut().enumerate() {
            let mut sum = 0.0;
            for c in &mut self.combs[ch] {
                sum += c.tick(input, self.feedback, self.damp);
            }
            for a in &mut self.allpasses[ch] {
                sum = a.tick(sum);
            }
            *out = sum;
        }
        let dry = 1.0 - self.mix;
        // The wet path is quiet by construction (the 0.015 input scale), so
        // bring it back to roughly unity before mixing.
        let gain = self.mix * 3.0;
        (l * dry + wet[0] * gain, r * dry + wet[1] * gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverb_rings_after_an_impulse_and_longer_in_a_bigger_room() {
        let tail = |room: f32| {
            let mut r = Reverb::new(room, 0.2, 1.0, 48_000.0);
            let mut energy = 0.0f32;
            for i in 0..96_000 {
                let x = if i == 0 { 1.0 } else { 0.0 };
                let (l, rr) = r.tick(x, x);
                assert!(l.is_finite() && rr.is_finite());
                if i > 48_000 {
                    energy += l * l;
                }
            }
            energy
        };
        let small = tail(0.2);
        let big = tail(0.9);
        assert!(
            small > 0.0 && big > small * 10.0,
            "small {small}, big {big}"
        );
        // With no mix the signal passes through; reset silences the tail.
        let mut d = Reverb::new(0.9, 0.2, 0.0, 48_000.0);
        assert_eq!(d.tick(0.3, 0.2), (0.3, 0.2));
        let mut w = Reverb::new(0.9, 0.2, 1.0, 48_000.0);
        w.tick(1.0, 1.0);
        w.reset();
        assert_eq!(w.tick(0.0, 0.0), (0.0, 0.0));
    }
}
