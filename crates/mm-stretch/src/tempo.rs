//! Guessing the tempo of recorded music.
//!
//! The curve of how much the spectrum rises over time, the same one onsets are
//! picked from, repeats at the beat. Its autocorrelation gives the beat roughly,
//! with a preference for tempos near 120 to choose between a beat and its half
//! or double, and the period that the whole curve lines up with best gives it
//! precisely.

use crate::onsets::flux;
use crate::{Cancelled, Progress};

/// The slowest and fastest tempos that are looked for.
const RANGE: (f64, f64) = (50.0, 220.0);
/// Less audio than this says nothing about its tempo.
const MIN_SECS: f64 = 3.0;

/// A tempo found in audio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tempo {
    /// Beats a minute. It may be half or twice what a listener would count.
    pub bpm: f64,
    /// How regularly the audio repeats at that tempo, 0 to 1.
    pub confidence: f32,
}

/// The tempo of `channels`, or `None` if they are too short or nothing in them
/// repeats like a beat. All channels must be as long as each other.
pub fn tempo(
    channels: &[&[f32]],
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Option<Tempo>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if sample_rate == 0 || (frames as f64) < MIN_SECS * f64::from(sample_rate) {
        return Ok(None);
    }
    let (mut curve, hop, _) = flux(channels, sample_rate, &mut |p| progress(p * 0.85))?;
    let rate = f64::from(sample_rate) / hop as f64;
    let mean = curve.iter().map(|&x| f64::from(x)).sum::<f64>() / curve.len() as f64;
    if mean < 1e-4 {
        return Ok(None);
    }
    for x in &mut curve {
        *x -= mean as f32;
    }
    let n = curve.len();
    let power = curve.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / n as f64;
    let correlate = |lag: usize| {
        let sum: f64 = curve[..n - lag]
            .iter()
            .zip(&curve[lag..])
            .map(|(&a, &b)| f64::from(a) * f64::from(b))
            .sum();
        sum / (n - lag) as f64 / power
    };
    // A beat rarely lands on a whole number of windows, so take the best of
    // the lags around each.
    let at = |lag: usize| {
        (lag.saturating_sub(1)..=(lag + 1).min(n - 1))
            .map(correlate)
            .fold(f64::MIN, f64::max)
    };
    let shortest = (rate * 60.0 / RANGE.1).floor() as usize;
    let longest = ((rate * 60.0 / RANGE.0).ceil() as usize).min(n / 2);
    let mut best: Option<(f64, usize, f64)> = None;
    for lag in shortest..=longest {
        if lag % 32 == 0 && !progress(0.85 + 0.1 * (lag - shortest) as f32 / longest as f32) {
            return Err(Cancelled);
        }
        let octaves = (rate * 60.0 / lag as f64 / 120.0).log2();
        let repeats = at(lag);
        let score = repeats * (-0.5 * (octaves / 0.9).powi(2)).exp();
        if best.is_none_or(|b| score > b.0) {
            best = Some((score, lag, repeats));
        }
    }
    let Some((_, lag, repeats)) = best.filter(|b| b.2 > 0.15) else {
        return Ok(None);
    };

    // How well the whole curve lines up with a period, to a hundredth of a bpm.
    let lines_up = |bpm: f64| {
        let step = std::f64::consts::TAU * bpm / 60.0 / rate;
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, &x) in curve.iter().enumerate() {
            let (sin, cos) = (step * i as f64).sin_cos();
            re += f64::from(x) * cos;
            im += f64::from(x) * sin;
        }
        re * re + im * im
    };
    let rough = rate * 60.0 / lag as f64;
    let mut found = (rough, lines_up(rough));
    for pass in [(rough * 0.03, 0.05), (0.06, 0.005)] {
        let centre = found.0;
        let steps = (pass.0 / pass.1).ceil() as i64;
        for k in -steps..=steps {
            if k % 16 == 0 && !progress(0.95) {
                return Err(Cancelled);
            }
            let bpm = centre + k as f64 * pass.1;
            let fit = lines_up(bpm);
            if fit > found.1 {
                found = (bpm, fit);
            }
        }
    }
    progress(1.0);
    Ok(Some(Tempo {
        bpm: found.0,
        confidence: repeats.clamp(0.0, 1.0) as f32,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 22_050;

    fn noise(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// `secs` of a short hit every beat at `bpm`, and a quieter one `between`
    /// times a beat.
    fn rhythm(bpm: f64, secs: f64, between: usize) -> Vec<f32> {
        let mut audio = vec![0.0f32; (secs * f64::from(RATE)) as usize];
        let step = 60.0 / bpm / between as f64 * f64::from(RATE);
        let mut seed = 3;
        for k in 0.. {
            let at = (k as f64 * step).round() as usize;
            if at >= audio.len() {
                break;
            }
            let level = if k % between == 0 { 0.8 } else { 0.25 };
            for (i, x) in audio[at..].iter_mut().take(1500).enumerate() {
                *x += noise(&mut seed) * level * (-(i as f32) / 250.0).exp();
            }
        }
        audio
    }

    fn find(audio: &[f32]) -> Option<Tempo> {
        tempo(&[audio], RATE, &mut |_| true).unwrap()
    }

    #[test]
    fn steady_hits_at_known_tempos() {
        for bpm in [84.0, 100.0, 120.0, 140.0, 156.0] {
            let found = find(&rhythm(bpm, 20.0, 1)).unwrap();
            assert!((found.bpm - bpm).abs() < 0.3, "{found:?}, not {bpm}");
            assert!(found.confidence > 0.3, "{found:?}");
        }
    }

    #[test]
    fn a_tempo_between_whole_numbers() {
        let found = find(&rhythm(97.5, 40.0, 1)).unwrap();
        assert!((found.bpm - 97.5).abs() < 0.15, "{found:?}");
    }

    #[test]
    fn quieter_hits_between_the_beats_do_not_double_it() {
        for bpm in [96.0, 112.0] {
            let found = find(&rhythm(bpm, 20.0, 2)).unwrap();
            assert!((found.bpm - bpm).abs() < 0.3, "{found:?}, not {bpm}");
        }
    }

    #[test]
    fn nothing_to_go_on() {
        assert_eq!(find(&[]), None);
        assert_eq!(find(&rhythm(120.0, 2.0, 1)), None, "too short");
        assert_eq!(find(&vec![0.0; RATE as usize * 10]), None, "silence");
        let held: Vec<f32> = (0..RATE * 10)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                0.4 * (std::f32::consts::TAU * 220.0 * t).sin() * (t / 2.0).min(1.0)
            })
            .collect();
        assert_eq!(find(&held), None, "a held note");
    }

    #[test]
    fn hits_at_no_particular_times() {
        let mut audio = vec![0.0f32; RATE as usize * 20];
        let mut seed = 77;
        let mut at = 0usize;
        loop {
            at += (noise(&mut seed).abs() * 40_000.0) as usize + 2_500;
            if at + 1500 >= audio.len() {
                break;
            }
            for i in 0..1500 {
                audio[at + i] += noise(&mut seed) * 0.7 * (-(i as f32) / 250.0).exp();
            }
        }
        assert!(find(&audio).is_none_or(|t| t.confidence < 0.35));
    }

    #[test]
    fn it_can_be_cancelled() {
        let audio = rhythm(120.0, 10.0, 1);
        assert_eq!(tempo(&[&audio], RATE, &mut |_| false), Err(Cancelled));
    }
}
