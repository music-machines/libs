//! Finding which beats begin a bar, and so how many beats the bars have.
//!
//! Each beat gets an accent: how much low energy it starts with (a kick or a
//! bass note), how loud it starts, and how much the harmony under it differs
//! from the beat before (chords tend to change on a bar line). The bars are
//! then the chain of bar lengths whose accent patterns fit those best, found by
//! dynamic programming over (beats to the bar, place in the bar), so a song
//! may change its meter. Changing costs, and unusual lengths cost a little, so
//! a few odd accents do not make odd bars.

use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

use crate::{Cancelled, Progress};

/// Window for the harmony and the low end, at 48 kHz and below.
const WINDOW: usize = 4096;
/// How long after a beat its attack is listened to.
const ATTACK_SECS: f64 = 0.1;
/// Energy below this counts as low.
const LOW_HZ: f64 = 150.0;
/// The range harmony is heard in.
const CHROMA_HZ: (f64, f64) = (100.0, 2000.0);
/// The beats to a bar that are looked for, each with what a beat of it costs
/// for being less usual than four.
const METERS: [(usize, f64); 6] = [
    (4, 0.0),
    (3, 0.04),
    (2, 0.12),
    (6, 0.1),
    (5, 0.18),
    (7, 0.22),
];
/// What changing the number of beats to a bar costs.
const CHANGE: f64 = 5.0;
/// Fewer beats than this say nothing about bars.
const MIN_BEATS: usize = 8;
/// How much more accented than the rest the downbeats must be, in standard
/// deviations of one feature, before they are believed.
const CLEAR: f64 = 0.9;

/// For each of `beats` (frames into the audio, rising), whether it begins a
/// bar. All false where the beats are accented too evenly to say.
pub fn downbeats(
    channels: &[&[f32]],
    sample_rate: u32,
    beats: &[usize],
    progress: &mut Progress,
) -> Result<Vec<bool>, Cancelled> {
    let n = beats.len();
    let frames = channels.first().map_or(0, |c| c.len());
    if n < MIN_BEATS || frames == 0 || sample_rate == 0 {
        return Ok(vec![false; n]);
    }
    let accent = accents(channels, sample_rate, beats, progress)?;
    let mean = accent.iter().sum::<f64>() / n as f64;
    let spread = (accent.iter().map(|a| (a - mean).powi(2)).sum::<f64>() / n as f64).sqrt();
    let unit: Vec<f64> = accent
        .iter()
        .map(|a| (a - mean) / spread.max(1e-9))
        .collect();
    let found = fit(&unit);
    progress(1.0);
    let clear = stands_out(&accent, &found);
    Ok(if clear { found } else { vec![false; n] })
}

/// Whether the downbeats really are accented: by enough on the whole, and in
/// most bars, not only where one loud beat carries the average.
fn stands_out(accent: &[f64], found: &[bool]) -> bool {
    let starts: Vec<usize> = (0..found.len()).filter(|&i| found[i]).collect();
    let (mut margin, mut bars, mut over) = (0.0, 0usize, 0usize);
    for (k, &start) in starts.iter().enumerate() {
        let end = starts.get(k + 1).copied().unwrap_or(accent.len());
        if end - start < 2 {
            continue;
        }
        let rest = accent[start + 1..end].iter().sum::<f64>() / (end - start - 1) as f64;
        margin += accent[start] - rest;
        over += usize::from(accent[start] - rest > CLEAR / 2.0);
        bars += 1;
    }
    bars > 0 && margin / bars as f64 > CLEAR && over * 4 >= bars * 3
}

/// How strongly each beat is accented.
fn accents(
    channels: &[&[f32]],
    sample_rate: u32,
    beats: &[usize],
    progress: &mut Progress,
) -> Result<Vec<f64>, Cancelled> {
    let frames = channels[0].len();
    let rate = f64::from(sample_rate);
    let size = WINDOW << (sample_rate.div_ceil(48_000).next_power_of_two().ilog2());
    let fft = FftPlanner::<f32>::new().plan_fft_forward(size);
    let window: Vec<f32> = (0..size)
        .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / size as f64).cos()) as f32)
        .collect();
    let mono: Vec<f32> = (0..frames)
        .map(|i| channels.iter().map(|c| c[i]).sum::<f32>() / channels.len() as f32)
        .collect();
    let mut gaps: Vec<usize> = beats
        .windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .collect();
    gaps.sort_unstable();
    let usual = gaps[gaps.len() / 2];
    let attack = (ATTACK_SECS * rate) as usize;

    let n = beats.len();
    let (mut low, mut loud) = (vec![0.0f64; n], vec![0.0f64; n]);
    let mut chroma = vec![[0.0f64; 12]; n];
    let mut buffer = vec![Complex::new(0.0f32, 0.0); size];
    for (i, &at) in beats.iter().enumerate() {
        if !progress(i as f32 / n as f32) {
            return Err(Cancelled);
        }
        let at = at.min(frames);
        let end = beats.get(i + 1).map_or(at + usual, |&b| b).min(frames);
        let part = &mono[at..(at + attack).min(frames)];
        loud[i] = (part.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>()
            / part.len().max(1) as f64)
            .sqrt();
        // The low end of the attack: a one-pole low-pass, twice.
        let k = 1.0 - (-std::f64::consts::TAU * LOW_HZ / rate).exp();
        let (mut a, mut b, mut sum) = (0.0f64, 0.0f64, 0.0f64);
        for &x in part {
            a += k * (f64::from(x) - a);
            b += k * (a - b);
            sum += b * b;
        }
        low[i] = (sum / part.len().max(1) as f64).sqrt();

        // Harmony: the middle of the beat on, past the noise of its attack.
        let mut from = at + (attack / 2).min(end.saturating_sub(at) / 4);
        loop {
            for (j, (slot, w)) in buffer.iter_mut().zip(&window).enumerate() {
                let x = if from + j < end { mono[from + j] } else { 0.0 };
                *slot = Complex::new(x * w, 0.0);
            }
            fft.process(&mut buffer);
            for (bin, value) in buffer.iter().enumerate().take(size / 2).skip(1) {
                let hz = bin as f64 * rate / size as f64;
                if hz < CHROMA_HZ.0 || hz > CHROMA_HZ.1 {
                    continue;
                }
                let note = (69.0 + 12.0 * (hz / 440.0).log2()).round() as i64;
                chroma[i][note.rem_euclid(12) as usize] += f64::from(value.norm()).powi(2);
            }
            from += size / 2;
            if from + size / 2 >= end {
                break;
            }
        }
        let norm = chroma[i].iter().map(|c| c * c).sum::<f64>().sqrt();
        if norm > 1e-9 {
            chroma[i].iter_mut().for_each(|c| *c /= norm);
        }
    }
    let change: Vec<f64> = (0..n)
        .map(|i| match i {
            0 => f64::NAN,
            _ => {
                1.0 - (0..12)
                    .map(|k| chroma[i][k] * chroma[i - 1][k])
                    .sum::<f64>()
            }
        })
        .collect();
    // Standard scores, with a floor under the spread so that beats that are all
    // alike do not have their noise blown up into accents.
    let score = |values: &[f64], floor: f64, at_least: f64| -> Vec<f64> {
        let known: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
        let mean = known.iter().sum::<f64>() / known.len().max(1) as f64;
        let spread = (known.iter().map(|v| (v - mean).powi(2)).sum::<f64>()
            / known.len().max(1) as f64)
            .sqrt()
            .max(floor * mean.abs())
            .max(at_least)
            .max(1e-6);
        values
            .iter()
            .map(|v| {
                if v.is_finite() {
                    (v - mean) / spread
                } else {
                    0.0
                }
            })
            .collect()
    };
    // A low end that is slight beside the whole of a hit varies by chance.
    let level = loud.iter().sum::<f64>() / n as f64;
    let low = score(&low, 0.25, 0.25 * level);
    let loud = score(&loud, 0.2, 0.0);
    // Harmony that hardly moves says nothing.
    let moves = change
        .iter()
        .copied()
        .filter(|c| c.is_finite())
        .fold(0.0, f64::max);
    let change = if moves > 0.05 {
        score(&change, 0.5, 0.05)
    } else {
        vec![0.0; n]
    };
    Ok((0..n)
        .map(|i| low[i] + 0.7 * loud[i] + 1.3 * change[i])
        .collect())
}

/// What the accents of a bar of `len` beats look like, with no mean and unit
/// spread, so that each fits by how well it correlates.
fn shape(len: usize) -> Vec<f64> {
    let mut shape = vec![0.0; len];
    shape[0] = 1.0;
    // The second strong beat of four, six and the odd meters.
    let middle = match len {
        4 => Some(2),
        5 => Some(3),
        6 => Some(3),
        7 => Some(4),
        _ => None,
    };
    if let Some(m) = middle {
        shape[m] = 0.4;
    }
    let mean = shape.iter().sum::<f64>() / len as f64;
    let spread = (shape.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / len as f64).sqrt();
    shape.iter().map(|s| (s - mean) / spread).collect()
}

/// The downbeats of the best chain of bars through `accent`.
fn fit(accent: &[f64]) -> Vec<bool> {
    // A state is a meter and a place in its bar.
    let states: Vec<(usize, usize)> = METERS
        .iter()
        .enumerate()
        .flat_map(|(m, &(len, _))| (0..len).map(move |at| (m, at)))
        .collect();
    let shapes: Vec<Vec<f64>> = METERS.iter().map(|&(len, _)| shape(len)).collect();
    let index = |m: usize, at: usize| METERS[..m].iter().map(|&(len, _)| len).sum::<usize>() + at;
    let emit = |i: usize, (m, at): (usize, usize)| {
        -0.5 * (accent[i] - shapes[m][at]).powi(2) - METERS[m].1
    };
    let mut score: Vec<f64> = states.iter().map(|&s| emit(0, s)).collect();
    let mut back: Vec<Vec<usize>> = Vec::with_capacity(accent.len());
    for i in 1..accent.len() {
        let mut next = vec![f64::MIN; states.len()];
        let mut from = vec![0; states.len()];
        for (s, &(m, at)) in states.iter().enumerate() {
            if at > 0 {
                from[s] = index(m, at - 1);
                next[s] = score[from[s]];
            } else {
                for (other, &(len, _)) in METERS.iter().enumerate() {
                    let end = index(other, len - 1);
                    let cost = if other == m { 0.0 } else { CHANGE };
                    if score[end] - cost > next[s] {
                        next[s] = score[end] - cost;
                        from[s] = end;
                    }
                }
            }
            next[s] += emit(i, (m, at));
        }
        score = next;
        back.push(from);
    }
    let mut at = (0..states.len())
        .max_by(|&a, &b| score[a].total_cmp(&score[b]))
        .unwrap_or(0);
    let mut found = vec![false; accent.len()];
    for i in (0..accent.len()).rev() {
        found[i] = states[at].1 == 0;
        if i > 0 {
            at = back[i - 1][at];
        }
    }
    found
}
