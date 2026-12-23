//! Prism's wavetables: built here from their harmonics, so they are this
//! project's own, and band-limited once per octave so high notes don't alias.

use std::sync::{Arc, OnceLock};

/// Samples in one cycle.
const SIZE: usize = 2048;
/// Shapes a table morphs through.
const FRAMES: usize = 13;
/// Band-limited copies: level `l` keeps `1024 >> l` harmonics at most.
const LEVELS: usize = 11;

/// The names of the tables, in the order of [`table`].
pub(crate) const TABLE_NAMES: &[&str] = &["Basic", "Harmonics", "Vowels", "Pulse", "Glass", "Reed"];

pub(crate) struct Wavetable {
    /// `LEVELS × FRAMES` cycles of `SIZE` samples.
    data: Vec<f32>,
}

/// Amplitude of harmonic `n` (from 1) as a sine and a cosine part.
fn harmonic(table: usize, frame: usize, n: usize) -> (f32, f32) {
    let x = n as f32;
    let saw = 1.0 / x;
    let odd = n % 2 == 1;
    let pi = std::f32::consts::PI;
    match table {
        // Sine, triangle, saw, square, with a blend between neighbours.
        0 => {
            let shape = |s: usize| match s {
                0 => (if n == 1 { 1.0 } else { 0.0 }, 0.0),
                1 => {
                    let sign = if n % 4 == 1 { 1.0 } else { -1.0 };
                    (if odd { sign / (x * x) } else { 0.0 }, 0.0)
                }
                2 => (saw, 0.0),
                _ => (if odd { saw } else { 0.0 }, 0.0),
            };
            let at = frame as f32 * 3.0 / (FRAMES - 1) as f32;
            let low = (at as usize).min(2);
            let mix = at - low as f32;
            let (a, b) = (shape(low), shape(low + 1));
            (a.0 + (b.0 - a.0) * mix, a.1 + (b.1 - a.1) * mix)
        }
        // A saw gaining harmonics an octave at a time.
        1 => {
            let top = (frame as f32 * 10.0 / (FRAMES - 1) as f32).exp2().round() as usize;
            (if n <= top { saw } else { 0.0 }, 0.0)
        }
        // Formant peaks of five vowels on a low voice (110 Hz), a to u.
        2 => {
            const VOWELS: [[f32; 3]; 5] = [
                [730.0, 1090.0, 2440.0],
                [530.0, 1840.0, 2480.0],
                [270.0, 2290.0, 3010.0],
                [570.0, 840.0, 2410.0],
                [300.0, 870.0, 2240.0],
            ];
            let at = frame as f32 * 4.0 / (FRAMES - 1) as f32;
            let low = (at as usize).min(3);
            let mix = at - low as f32;
            let hz = 110.0 * x;
            let mut a = 0.02 * saw;
            for (i, level) in [1.0, 0.6, 0.3].into_iter().enumerate() {
                let f = VOWELS[low][i] + (VOWELS[low + 1][i] - VOWELS[low][i]) * mix;
                let d = (hz - f) / (60.0 + f * 0.05);
                a += level * (-d * d).exp();
            }
            (a, 0.0)
        }
        // A pulse from square to thin.
        3 => {
            let width = 0.5 - 0.45 * frame as f32 / (FRAMES - 1) as f32;
            let p = 2.0 * pi * x * width;
            ((1.0 - p.cos()) / x, p.sin() / x)
        }
        // A few partials far apart, spreading upwards.
        4 => {
            const PARTIALS: [usize; 7] = [1, 3, 7, 11, 17, 23, 31];
            let count = 1 + frame * (PARTIALS.len() - 1) / (FRAMES - 1);
            match PARTIALS.iter().position(|&p| p == n) {
                Some(i) if i <= count => (1.0 / (1.0 + i as f32 * 0.6), 0.0),
                _ => (0.0, 0.0),
            }
        }
        // A buzzing reed: uneven harmonics whose upper part grows.
        _ => {
            if n > 48 {
                return (0.0, 0.0);
            }
            let uneven = 0.55 + 0.45 * (x * 2.399).cos();
            let bright = (-(x - 1.0) / (2.0 + 3.0 * frame as f32)).exp();
            let phase = x * x * 0.7;
            let a = uneven * bright / x.sqrt();
            (a * phase.cos(), a * phase.sin())
        }
    }
}

impl Wavetable {
    fn build(table: usize) -> Self {
        let sine: Vec<f32> = (0..SIZE)
            .map(|i| (std::f32::consts::TAU * i as f32 / SIZE as f32).sin())
            .collect();
        let mut data = vec![0.0f32; LEVELS * FRAMES * SIZE];
        for frame in 0..FRAMES {
            let mut sum = vec![0.0f32; SIZE];
            let mut added = 0;
            // From the narrowest band up, each level adds to the one before.
            for level in (0..LEVELS).rev() {
                let top = (1024 >> level).min(SIZE / 2 - 1);
                for n in added + 1..=top {
                    let (s, c) = harmonic(table, frame, n);
                    if s == 0.0 && c == 0.0 {
                        continue;
                    }
                    for (i, v) in sum.iter_mut().enumerate() {
                        let p = (n * i) % SIZE;
                        *v += s * sine[p] + c * sine[(p + SIZE / 4) % SIZE];
                    }
                }
                added = top;
                let at = (level * FRAMES + frame) * SIZE;
                data[at..at + SIZE].copy_from_slice(&sum);
            }
            // One gain for all levels of a frame: the full one peaks at 1.
            let peak = data[frame * SIZE..(frame + 1) * SIZE]
                .iter()
                .fold(0.0f32, |m, v| m.max(v.abs()));
            if peak > 0.0 {
                for level in 0..LEVELS {
                    let at = (level * FRAMES + frame) * SIZE;
                    data[at..at + SIZE].iter_mut().for_each(|v| *v /= peak);
                }
            }
        }
        Self { data }
    }

    /// The band-limited copy to read at `dt` cycles per sample.
    pub(crate) fn level(dt: f32) -> usize {
        let room = 0.5 / dt.abs().max(1.0 / 96_000.0);
        let mut level = 0;
        while level < LEVELS - 1 && (1024 >> level) as f32 > room {
            level += 1;
        }
        level
    }

    /// The sample at `phase` (0 to 1) and `position` (0 to 1) through the frames.
    #[inline]
    pub(crate) fn read(&self, level: usize, position: f32, phase: f32) -> f32 {
        let at = position.clamp(0.0, 1.0) * (FRAMES - 1) as f32;
        let frame = (at as usize).min(FRAMES - 2);
        let mix = at - frame as f32;
        let x = phase * SIZE as f32;
        let i = x as usize;
        let t = x - i as f32;
        let (i, j) = (i & (SIZE - 1), (i + 1) & (SIZE - 1));
        let base = (level * FRAMES + frame) * SIZE;
        let a = &self.data[base..base + SIZE];
        let b = &self.data[base + SIZE..base + 2 * SIZE];
        let low = a[i] + (a[j] - a[i]) * t;
        let high = b[i] + (b[j] - b[i]) * t;
        low + (high - low) * mix
    }
}

/// Every table, built on first use. Allocates that once, so call it off the
/// audio thread.
pub(crate) fn tables() -> Arc<[Wavetable]> {
    static TABLES: OnceLock<Arc<[Wavetable]>> = OnceLock::new();
    TABLES
        .get_or_init(|| (0..TABLE_NAMES.len()).map(Wavetable::build).collect())
        .clone()
}
