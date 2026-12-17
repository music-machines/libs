//! Measuring a mix and shaping it on its way out: loudness, and the gain that normalises it.

use mm_core::SampleSource;
use std::sync::Mutex;

use mm_dsp::{Dither, DitherKind, Loudness, Measurement};

use crate::{Cancelled, Progress};

/// Frames read between one report and the next.
const BLOCK: usize = 16 * 1024;

/// The loudness and true peak of the whole of `source`, reporting how far it has got.
/// If `progress` says to stop, this is [`Cancelled`].
pub fn measure_loudness(
    source: &dyn SampleSource,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Measurement, Cancelled> {
    let mut meter = Loudness::new(sample_rate);
    let frames = source.frames();
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    let mut at = 0;
    while at < frames {
        if !progress((at as f64 / frames as f64) as f32) {
            return Err(Cancelled);
        }
        let n = (frames - at).min(BLOCK as u64) as usize;
        source.read(at, &mut l[..n], &mut r[..n]);
        meter.process(&l[..n], &r[..n]);
        at += n as u64;
    }
    progress(1.0);
    Ok(meter.measurement())
}

/// `source` turned up or down by a gain, clipping nothing itself: whatever
/// writes it out decides what to do past full scale.
pub struct Gain<'a> {
    source: &'a dyn SampleSource,
    factor: f32,
}

impl<'a> Gain<'a> {
    pub fn new(source: &'a dyn SampleSource, gain_db: f32) -> Self {
        Self {
            source,
            factor: 10f32.powf(gain_db / 20.0),
        }
    }
}

impl SampleSource for Gain<'_> {
    fn frames(&self) -> u64 {
        self.source.frames()
    }

    fn read(&self, start: u64, l: &mut [f32], r: &mut [f32]) {
        self.source.read(start, l, r);
        for x in l.iter_mut().chain(r.iter_mut()) {
            *x *= self.factor;
        }
    }
}

/// `source` rounded to a bit depth, each sample a whole step of it (as a float
/// with full scale at 1), with dither: what an encoder then writes at that depth
/// loses nothing more. Meant to be read from start to end, as an encoder does; a
/// read from elsewhere starts the noise over there, so the result is the same
/// only for a source read in order.
pub struct Quantised<'a> {
    source: &'a dyn SampleSource,
    state: Mutex<(u64, Dither)>,
}

impl<'a> Quantised<'a> {
    pub fn new(source: &'a dyn SampleSource, kind: DitherKind, bits: u32) -> Self {
        Self {
            source,
            state: Mutex::new((0, Dither::new(kind, bits))),
        }
    }
}

impl SampleSource for Quantised<'_> {
    fn frames(&self) -> u64 {
        self.source.frames()
    }

    fn read(&self, start: u64, l: &mut [f32], r: &mut [f32]) {
        self.source.read(start, l, r);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (next, dither) = &mut *state;
        if start != *next {
            dither.reset();
        }
        for (l, r) in l.iter_mut().zip(r.iter_mut()) {
            *l = dither.quantise_f32(0, *l);
            *r = dither.quantise_f32(1, *r);
        }
        *next = start + l.len() as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::AudioClip;

    fn tone(db: f32) -> AudioClip {
        let a = 10f32.powf(db / 20.0);
        let x: Vec<f32> = (0..48_000 * 6)
            .map(|i| a * (std::f32::consts::TAU * 997.0 * i as f32 / 48_000.0).sin())
            .collect();
        AudioClip {
            sample_rate: 48_000,
            l: x.clone(),
            r: x,
        }
    }

    #[test]
    fn measuring_a_source_then_applying_the_gain_reaches_the_target() {
        let clip = tone(-30.0);
        let m = measure_loudness(&clip, 48_000, &mut |_| true).unwrap();
        assert!((m.integrated + 30.0).abs() < 0.1, "{m:?}");
        let gain = mm_dsp::normalising_gain_db(m.integrated, m.true_peak, -16.0, Some(-1.0));
        let louder = Gain::new(&clip, gain.unwrap());
        let m = measure_loudness(&louder, 48_000, &mut |_| true).unwrap();
        assert!((m.integrated + 16.0).abs() < 0.1, "{m:?}");
    }

    #[test]
    fn measuring_can_be_cancelled() {
        let clip = tone(-30.0);
        assert!(measure_loudness(&clip, 48_000, &mut |p| p < 0.5).is_err());
    }

    #[test]
    fn a_quantised_source_is_on_the_grid_and_repeatable() {
        let clip = tone(-20.0);
        let read = |kind| {
            let q = Quantised::new(&clip, kind, 16);
            let (mut l, mut r) = (vec![0.0; 5000], vec![0.0; 5000]);
            q.read(0, &mut l, &mut r);
            (l, r)
        };
        for kind in [
            DitherKind::None,
            DitherKind::Triangular,
            DitherKind::NoiseShaped,
        ] {
            let (l, r) = read(kind);
            assert!(
                l.iter().chain(&r).all(|x| (x * 32768.0).fract() == 0.0),
                "{kind:?}"
            );
            assert_eq!(read(kind), (l, r), "{kind:?}");
        }
        // Two blocks in order are the same as one.
        let q = Quantised::new(&clip, DitherKind::Triangular, 16);
        let (mut a, mut b) = (vec![0.0; 100], vec![0.0; 100]);
        let (mut c, mut d) = (vec![0.0; 100], vec![0.0; 100]);
        q.read(0, &mut a, &mut b);
        q.read(100, &mut c, &mut d);
        let whole = Quantised::new(&clip, DitherKind::Triangular, 16);
        let (mut l, mut r) = (vec![0.0; 200], vec![0.0; 200]);
        whole.read(0, &mut l, &mut r);
        assert_eq!([a, c].concat(), l);
    }
}
