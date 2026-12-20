//! Finding where the beats fall in a performance whose tempo may drift.
//!
//! Dynamic programming over the onset curve (Ellis, 2007) picks the chain of
//! moments that are both strong and about a beat apart. What "about a beat" is
//! comes from the autocorrelation of the few seconds around each moment, so a
//! performance that speeds up or slows down is followed. Beats that land by an
//! onset are then placed on its sample.

use crate::onsets::{flux, onsets, Onset};
use crate::tempo::tempo;
use crate::{Cancelled, Progress};

/// Seconds in each stretch whose tempo goes into the overall one.
const STRETCH_SECS: f64 = 8.0;
/// Seconds either side over which the local period is judged.
const AROUND_SECS: f64 = 4.0;
/// Seconds between those judgements.
const EVERY_SECS: f64 = 1.0;
/// How far the local period may be from the overall one.
const DRIFT: f64 = 1.35;
/// What an interval unlike the local period costs.
const TIGHTNESS: f64 = 100.0;
/// The fewest onsets a tempo is guessed from the gaps of.
const MIN_HITS: usize = 8;
/// An onset this close to a beat is the beat.
const SNAP_SECS: f64 = 0.07;

/// The frames of the beats in `channels`, in order, from the first one that is
/// heard to the last. Empty if nothing in them repeats like a beat. All
/// channels must be as long as each other.
pub fn beats(
    channels: &[&[f32]],
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<usize>, Cancelled> {
    let steady = overall_bpm(channels, sample_rate, &mut |p| progress(p * 0.3))?;
    let (curve, hop, _) = flux(channels, sample_rate, &mut |p| progress(0.3 + p * 0.3))?;
    let hits = onsets(channels, sample_rate, &mut |p| progress(0.6 + p * 0.3))?;
    let Some(overall) = steady.or_else(|| usual_gap_bpm(&hits, sample_rate)) else {
        return Ok(Vec::new());
    };
    let rate = f64::from(sample_rate) / hop as f64;
    let n = curve.len();
    let mean = curve.iter().map(|&x| f64::from(x)).sum::<f64>() / n as f64;
    let spread = (curve
        .iter()
        .map(|&x| (f64::from(x) - mean).powi(2))
        .sum::<f64>()
        / n as f64)
        .sqrt()
        .max(1e-9);
    let strength: Vec<f64> = curve.iter().map(|&x| f64::from(x) / spread).collect();
    let periods = local_periods(&strength, rate, rate * 60.0 / overall);

    // The best score of a chain of beats ending at each window, and the beat
    // before it.
    let mut score = vec![0.0f64; n];
    let mut before = vec![None; n];
    for t in 0..n {
        if t % 4096 == 0 && !progress(0.9 + 0.09 * t as f32 / n as f32) {
            return Err(Cancelled);
        }
        let period = periods[t];
        let (near, far) = ((period * 0.5) as usize, (period * 2.0).ceil() as usize);
        let best = (t.saturating_sub(far)..(t + 1).saturating_sub(near.max(1)))
            .map(|p| {
                let off = ((t - p) as f64 / period).ln();
                (score[p] - TIGHTNESS * off * off, p)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0));
        score[t] = strength[t];
        if let Some((s, p)) = best.filter(|b| b.0 > 0.0) {
            score[t] += s;
            before[t] = Some(p);
        }
    }
    // Back from the best of the last beat's worth of windows.
    let tail = n.saturating_sub(periods.last().copied().unwrap_or(1.0).ceil() as usize);
    let Some(mut at) = (tail..n).max_by(|&a, &b| score[a].total_cmp(&score[b])) else {
        return Ok(Vec::new());
    };
    let mut windows = vec![at];
    while let Some(p) = before[at] {
        at = p;
        windows.push(at);
    }
    windows.reverse();

    let reach = (SNAP_SECS * f64::from(sample_rate)) as usize;
    let mut found: Vec<(usize, bool)> = Vec::with_capacity(windows.len());
    for w in windows {
        let frame = w * hop;
        let near = hits.partition_point(|h| h.frame + reach < frame);
        let hit = hits[near..]
            .iter()
            .take_while(|h| h.frame <= frame + reach)
            .min_by_key(|h| h.frame.abs_diff(frame));
        let beat = hit.map_or((frame, false), |h| (h.frame, true));
        if found.last().is_none_or(|last| beat.0 > last.0) {
            found.push(beat);
        }
    }
    let first = found.iter().position(|b| b.1);
    let last = found.iter().rposition(|b| b.1);
    progress(1.0);
    Ok(match (first, last) {
        (Some(a), Some(b)) => found[a..=b].iter().map(|b| b.0).collect(),
        _ => Vec::new(),
    })
}

/// The middle of the tempos of its stretches: a performance that changes pace
/// has no one tempo that the whole of it repeats at.
fn overall_bpm(
    channels: &[&[f32]],
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Option<f64>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    let size = (STRETCH_SECS * f64::from(sample_rate)) as usize;
    let mut found = Vec::new();
    let mut from = 0;
    while size > 0 && from < frames {
        // The last one takes in whatever is left over.
        let to = match frames - from < size * 3 / 2 {
            true => frames,
            false => from + size,
        };
        let part: Vec<&[f32]> = channels.iter().map(|c| &c[from..to]).collect();
        let done = from as f32 / frames as f32;
        if let Some(t) = tempo(&part, sample_rate, &mut |p| {
            progress(done + p * (to - from) as f32 / frames as f32)
        })? {
            found.push(t.bpm);
        }
        from = to;
    }
    found.sort_by(f64::total_cmp);
    Ok(found.get(found.len() / 2).copied())
}

/// For a short performance that changes pace too much to repeat: the tempo of
/// the usual gap between one onset and the next, doubled or halved into the
/// range most music is counted in.
fn usual_gap_bpm(hits: &[Onset], sample_rate: u32) -> Option<f64> {
    if hits.len() < MIN_HITS {
        return None;
    }
    let mut gaps: Vec<usize> = hits.windows(2).map(|w| w[1].frame - w[0].frame).collect();
    gaps.sort_unstable();
    let gap = gaps[gaps.len() / 2];
    let mut bpm = 60.0 * f64::from(sample_rate) / gap.max(1) as f64;
    while bpm > 180.0 {
        bpm /= 2.0;
    }
    while bpm < 70.0 {
        bpm *= 2.0;
    }
    Some(bpm)
}

/// The length of a beat, in windows, around each window.
fn local_periods(strength: &[f64], rate: f64, overall: f64) -> Vec<f64> {
    let n = strength.len();
    let around = (AROUND_SECS * rate) as usize;
    let every = ((EVERY_SECS * rate) as usize).max(1);
    let (short, long) = (
        (overall / DRIFT).floor().max(1.0) as usize,
        (overall * DRIFT).ceil() as usize,
    );
    let judged: Vec<f64> = (0..n.div_ceil(every))
        .map(|k| {
            let at = k * every;
            let part = &strength[at.saturating_sub(around)..(at + around).min(n)];
            let mean = part.iter().sum::<f64>() / part.len().max(1) as f64;
            let at_lag = |lag: usize| {
                let count = part.len().saturating_sub(lag);
                if count == 0 {
                    return f64::MIN;
                }
                let sum: f64 = part[..count]
                    .iter()
                    .zip(&part[lag..])
                    .map(|(a, b)| (a - mean) * (b - mean))
                    .sum();
                sum / count as f64
            };
            // Peaks are a window or two wide, and rarely a whole number apart.
            let near = |lag: usize| at_lag(lag - 1).max(at_lag(lag)).max(at_lag(lag + 1));
            (short.max(1)..=long)
                .map(|lag| {
                    let off = (lag as f64 / overall).log2();
                    (near(lag) * (-2.0 * off * off).exp(), lag)
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .filter(|best| best.0 > 0.0)
                .map_or(overall, |best| best.1 as f64)
        })
        .collect();
    (0..n)
        .map(|t| {
            let k = t / every;
            let part = (t % every) as f64 / every as f64;
            let a = judged[k];
            let b = judged.get(k + 1).copied().unwrap_or(a);
            a + (b - a) * part
        })
        .collect()
}
