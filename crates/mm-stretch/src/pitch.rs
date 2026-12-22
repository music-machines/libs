//! Following the pitch of a single voice or instrument, dividing it into notes,
//! and retuning those notes.
//!
//! The pitch is found window by window with YIN (de Cheveigné and Kawahara,
//! 2002). Retuning uses pitch-synchronous overlap-add: each period of the sound
//! is cut out with a window two periods long and laid down again closer to or
//! further from its neighbours, which changes the pitch and leaves the formants
//! where they were. It suits one voice at a time; chords come out garbled.

use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

use crate::{Cancelled, Progress};

/// The lowest and highest notes that are followed, in hertz.
const RANGE: (f64, f64) = (55.0, 1600.0);
/// Pitch readings a second.
const RATE_OF_FRAMES: usize = 100;
/// How unlike itself a period later a window may be and still count as pitched.
const PERIODIC: f64 = 0.15;
/// Quieter than this (RMS) is silence.
const SILENT: f64 = 0.002;
/// How far, in semitones, the pitch has to leave a note to start another.
const NOTE_STEP: f32 = 0.7;
/// Frames the pitch has to stay away for that.
const NOTE_HOLD: usize = 5;
/// The fewest frames a note lasts.
const MIN_NOTE: usize = 6;
/// Frames averaged to tell drift from vibrato: about one vibrato period.
const DRIFT: usize = 17;
/// The furthest a note is moved, in semitones.
pub const MAX_PITCH_SHIFT: f32 = 24.0;

/// The pitch of a recording, a hundred times a second.
#[derive(Clone, Debug, PartialEq)]
pub struct PitchTrack {
    /// Frames of audio from one reading to the next. Reading `i` is of the
    /// audio around frame `i * hop`.
    pub hop: usize,
    /// MIDI note numbers with fractions (69 is A at 440 Hz), and `NaN` where
    /// there is no pitch.
    pub pitch: Vec<f32>,
}

/// One note of a [`PitchTrack`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PitchNote {
    /// The first reading of the note.
    pub from: usize,
    /// One past the last.
    pub to: usize,
    /// The middle of its readings, as a MIDI note number with a fraction.
    pub pitch: f32,
}

/// What to do to the readings `from..to`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Retune {
    pub from: usize,
    pub to: usize,
    /// How far the note moves.
    pub semitones: f32,
    /// How much of the slow wander about the note's centre is taken out, 0 to 1.
    pub drift: f32,
    /// How much of the fast wobble is kept: 1 as it was, 0 none, 2 twice as much.
    pub vibrato: f32,
}

/// The pitch of `channels` over time. All channels must be as long as each
/// other.
pub fn track_pitch(
    channels: &[&[f32]],
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<PitchTrack, Cancelled> {
    let hop = (sample_rate as usize / RATE_OF_FRAMES).max(1);
    let mono = mix(channels);
    if mono.is_empty() || sample_rate == 0 {
        return Ok(PitchTrack {
            hop,
            pitch: Vec::new(),
        });
    }
    let rate = f64::from(sample_rate);
    let longest = (rate / RANGE.0).ceil() as usize;
    let shortest = ((rate / RANGE.1).floor() as usize).max(2);
    // Long enough to hold a period of the lowest note.
    let window = longest;
    let size = (window + longest).next_power_of_two() * 2;
    let mut planner = FftPlanner::<f64>::new();
    let forward = planner.plan_fft_forward(size);
    let inverse = planner.plan_fft_inverse(size);
    let count = mono.len().div_ceil(hop);
    let mut pitch = Vec::with_capacity(count);
    let mut x = vec![0.0f64; window + longest];
    let mut head = vec![Complex::new(0.0, 0.0); size];
    let mut all = vec![Complex::new(0.0, 0.0); size];
    let mut d = vec![0.0f64; longest + 1];
    for k in 0..count {
        if k % 128 == 0 && !progress(k as f32 / count as f32) {
            return Err(Cancelled);
        }
        let start = (k * hop) as i64 - (x.len() / 2) as i64;
        for (i, slot) in x.iter_mut().enumerate() {
            *slot = usize::try_from(start + i as i64)
                .ok()
                .and_then(|at| mono.get(at))
                .map_or(0.0, |&s| f64::from(s));
        }
        let level = (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt();
        if level < SILENT {
            pitch.push(f32::NAN);
            continue;
        }
        // The first `window` samples against every later stretch of the same length.
        for (i, (h, a)) in head.iter_mut().zip(&mut all).enumerate() {
            *h = Complex::new(if i < window { x[i] } else { 0.0 }, 0.0);
            *a = Complex::new(x.get(i).copied().unwrap_or(0.0), 0.0);
        }
        forward.process(&mut head);
        forward.process(&mut all);
        for (a, h) in all.iter_mut().zip(&head) {
            *a *= h.conj();
        }
        inverse.process(&mut all);
        let first: f64 = x[..window].iter().map(|v| v * v).sum();
        let mut energy = first;
        // The difference function, each lag against the average of those before.
        let mut sum = 0.0;
        d[0] = 1.0;
        for lag in 1..=longest {
            energy += x[lag + window - 1].powi(2) - x[lag - 1].powi(2);
            let diff = (first + energy - 2.0 * all[lag].re / size as f64).max(0.0);
            sum += diff;
            d[lag] = if sum > 0.0 {
                diff * lag as f64 / sum
            } else {
                1.0
            };
        }
        let found = (shortest..longest)
            .find(|&lag| d[lag] < PERIODIC)
            .map(|mut lag| {
                while lag + 1 < longest && d[lag + 1] < d[lag] {
                    lag += 1;
                }
                // A parabola through the bottom places it between samples.
                let (a, b, c) = (d[lag - 1], d[lag], d[lag + 1]);
                let curve = a - 2.0 * b + c;
                let part = if curve > 0.0 {
                    (0.5 * (a - c) / curve).clamp(-0.5, 0.5)
                } else {
                    0.0
                };
                (69.0 + 12.0 * (rate / (lag as f64 + part) / 440.0).log2()) as f32
            });
        pitch.push(found.unwrap_or(f32::NAN));
    }
    progress(1.0);
    Ok(PitchTrack {
        hop,
        pitch: smoothed(&pitch),
    })
}

/// A median of five, which drops the odd reading an octave out.
fn smoothed(pitch: &[f32]) -> Vec<f32> {
    (0..pitch.len())
        .map(|i| {
            if pitch[i].is_nan() {
                return f32::NAN;
            }
            let near = &pitch[i.saturating_sub(2)..(i + 3).min(pitch.len())];
            median(near).unwrap_or(f32::NAN)
        })
        .collect()
}

/// The middle of the readings that have a pitch.
fn median(pitch: &[f32]) -> Option<f32> {
    let mut voiced: Vec<f32> = pitch.iter().copied().filter(|p| !p.is_nan()).collect();
    voiced.sort_by(f32::total_cmp);
    let n = voiced.len();
    (n > 0).then(|| (voiced[(n - 1) / 2] + voiced[n / 2]) / 2.0)
}

impl PitchTrack {
    /// The notes: stretches of pitched sound that stay near one pitch.
    pub fn notes(&self) -> Vec<PitchNote> {
        let mut notes = Vec::new();
        let mut add = |from: usize, to: usize| {
            if to >= from + MIN_NOTE {
                if let Some(pitch) = median(&self.pitch[from..to]) {
                    notes.push(PitchNote { from, to, pitch });
                }
            }
        };
        let mut from = None;
        // The running centre of the note, and readings away from it.
        let (mut sum, mut count, mut away) = (0.0f64, 0usize, 0usize);
        for (i, &p) in self.pitch.iter().enumerate() {
            if p.is_nan() {
                if let Some(at) = from.take() {
                    add(at, i);
                }
                continue;
            }
            if from.is_none() {
                from = Some(i);
                (sum, count, away) = (0.0, 0, 0);
            }
            if count >= MIN_NOTE && (p - (sum / count as f64) as f32).abs() > NOTE_STEP {
                away += 1;
                if away >= NOTE_HOLD {
                    let at = i + 1 - away;
                    if let Some(start) = from {
                        add(start, at);
                    }
                    from = Some(at);
                    let new = &self.pitch[at..=i];
                    (sum, count, away) = (new.iter().map(|&v| f64::from(v)).sum(), new.len(), 0);
                }
            } else {
                away = 0;
                sum += f64::from(p);
                count += 1;
            }
        }
        if let Some(at) = from {
            add(at, self.pitch.len());
        }
        notes
    }

    /// How far each reading moves under `edits`, in semitones. Where edits
    /// overlap the later one holds; unpitched readings do not move.
    pub fn shifts(&self, edits: &[Retune]) -> Vec<f32> {
        let mut shifts = vec![0.0f32; self.pitch.len()];
        for e in edits {
            let from = e.from.min(self.pitch.len());
            let to = e.to.min(self.pitch.len()).max(from);
            let part = &self.pitch[from..to];
            let Some(centre) = median(part) else { continue };
            let deviation: Vec<f32> = part.iter().map(|p| p - centre).collect();
            let slow = average(&average(&deviation));
            for (i, &d) in deviation.iter().enumerate() {
                if d.is_nan() {
                    continue;
                }
                let target = e.semitones
                    + slow[i] * (1.0 - e.drift.clamp(0.0, 1.0))
                    + (d - slow[i]) * e.vibrato.clamp(0.0, 2.0);
                shifts[from + i] = (target - d).clamp(-MAX_PITCH_SHIFT, MAX_PITCH_SHIFT);
            }
        }
        shifts
    }
}

/// A moving average over [`DRIFT`] readings, skipping the unpitched ones.
fn average(values: &[f32]) -> Vec<f32> {
    (0..values.len())
        .map(|i| {
            let near = &values[i.saturating_sub(DRIFT / 2)..(i + DRIFT / 2 + 1).min(values.len())];
            let (sum, n) = near
                .iter()
                .filter(|v| !v.is_nan())
                .fold((0.0f32, 0u32), |(s, n), v| (s + v, n + 1));
            sum / n.max(1) as f32
        })
        .collect()
}

fn mix(channels: &[&[f32]]) -> Vec<f32> {
    let frames = channels.first().map_or(0, |c| c.len());
    let mut mono = vec![0.0f32; frames];
    for c in channels {
        for (m, &s) in mono.iter_mut().zip(*c) {
            *m += s / channels.len() as f32;
        }
    }
    mono
}

/// `channels` with each pitched reading moved by `shifts` semitones, as long as
/// they were. Stretches that do not move come out exactly as they went in.
pub fn retune(
    channels: &[&[f32]],
    sample_rate: u32,
    track: &PitchTrack,
    shifts: &[f32],
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let mut out: Vec<Vec<f32>> = channels.iter().map(|c| c.to_vec()).collect();
    let mono = mix(channels);
    let frames = mono.len();
    let hop = track.hop.max(1);
    let rate = f64::from(sample_rate);
    let readings = track.pitch.len().min(shifts.len());
    let mut i = 0;
    while i < readings {
        if track.pitch[i].is_nan() {
            i += 1;
            continue;
        }
        let first = i;
        while i < readings && !track.pitch[i].is_nan() {
            i += 1;
        }
        if shifts[first..i].iter().all(|s| s.abs() < 1e-3) {
            continue;
        }
        if !progress(first as f32 / readings as f32) {
            return Err(Cancelled);
        }
        let from = (first * hop).saturating_sub(hop / 2);
        let to = (i * hop + hop / 2).min(frames);
        if to <= from {
            continue;
        }
        // The period and the pitch ratio at a frame of the audio.
        let reading = |at: usize| ((at + hop / 2) / hop).clamp(first, i - 1);
        let period = |at: usize| {
            let hz = 440.0 * 2f64.powf((f64::from(track.pitch[reading(at)]) - 69.0) / 12.0);
            ((rate / hz).round() as usize).max(2)
        };
        let ratio = |at: usize| 2f64.powf(f64::from(shifts[reading(at)]) / 12.0);

        let marks = marks(&mono, from, to, &period);
        if marks.is_empty() {
            continue;
        }
        // Room for the grains that hang over the ends.
        let longest = marks.iter().map(|&m| period(m)).max().unwrap_or(2);
        let base = from.saturating_sub(longest);
        let end = (to + longest).min(frames);
        let mut sums = vec![vec![0.0f32; end - base]; channels.len()];
        let mut weight = vec![0.0f32; end - base];
        let mut at = marks[0] as f64;
        let mut nearest = 0;
        while at < to as f64 {
            while nearest + 1 < marks.len()
                && (marks[nearest + 1] as f64 - at).abs() <= (marks[nearest] as f64 - at).abs()
            {
                nearest += 1;
            }
            let mark = marks[nearest];
            let half = period(mark);
            let centre = at.round() as i64;
            for k in -(half as i64) + 1..half as i64 {
                let (Ok(src), Ok(dst)) = (
                    usize::try_from(mark as i64 + k),
                    usize::try_from(centre + k),
                ) else {
                    continue;
                };
                if src >= frames || dst < base || dst >= end {
                    continue;
                }
                let w = 0.5 + 0.5 * (std::f32::consts::PI * k as f32 / half as f32).cos();
                weight[dst - base] += w;
                for (sum, c) in sums.iter_mut().zip(channels) {
                    sum[dst - base] += c[src] * w;
                }
            }
            at += half as f64 / ratio(centre.max(0) as usize);
        }
        // Into the untouched audio over five milliseconds at either end.
        let fade = (sample_rate as usize / 200).clamp(1, (to - from) / 2 + 1);
        for n in from..to {
            let edge = (n - from).min(to - 1 - n);
            let mix = ((edge as f32 + 1.0) / fade as f32).min(1.0);
            for ((o, sum), c) in out.iter_mut().zip(&sums).zip(channels) {
                let new = sum[n - base] / weight[n - base].max(0.5);
                o[n] = c[n] + (new - c[n]) * mix;
            }
        }
    }
    progress(1.0);
    Ok(out)
}

/// One point in each period of `from..to`, placed so that each period lines up
/// with the one before it.
pub(crate) fn marks(
    mono: &[f32],
    from: usize,
    to: usize,
    period: &dyn Fn(usize) -> usize,
) -> Vec<usize> {
    let first = period(from);
    // Start on the largest peak of the first period.
    let Some(mut at) = (from..(from + first).min(to)).max_by(|&a, &b| mono[a].total_cmp(&mono[b]))
    else {
        return Vec::new();
    };
    let mut marks = vec![at];
    loop {
        let p = period(at);
        let next = at + p;
        if next >= to {
            break;
        }
        let slack = (p / 5).max(1);
        let half = p / 2;
        let likeness = |candidate: usize| -> f32 {
            (0..p)
                .map(|k| {
                    let (a, b) = (at + k, candidate + k);
                    match (
                        a.checked_sub(half).and_then(|i| mono.get(i)),
                        b.checked_sub(half).and_then(|i| mono.get(i)),
                    ) {
                        (Some(&x), Some(&y)) => x * y,
                        _ => 0.0,
                    }
                })
                .sum()
        };
        let mut best = (next, likeness(next));
        for candidate in next - slack..=next + slack {
            let score = likeness(candidate);
            if score > best.1 {
                best = (candidate, score);
            }
        }
        at = best.0;
        marks.push(at);
    }
    marks
}
