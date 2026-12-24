//! Measuring the tone and loudness of a whole stereo recording, fitting channel
//! equalisers to a wanted change of tone, and proposing settings for an
//! equaliser, a compressor and a limiter that take a mix to a loudness.
//!
//! Nothing here is real-time safe: it is for analysis off the audio thread.

use realfft::num_complex::Complex32;
use realfft::RealFftPlanner;

use crate::{ChannelEq, Compressor, EqBand, LookaheadLimiter, Loudness, Measurement, EQ_BANDS};

/// Third-octave bands from 20 Hz to 20 kHz.
pub const TONE_BANDS: usize = 31;
const WINDOW: usize = 8192;
/// What a band with nothing in it reads, in dB.
const SILENT: f32 = -200.0;
/// A band this far under the loudest one holds nothing worth equalising.
const AUDIBLE_DB: f32 = 55.0;

/// The centre of each tone band, in Hz.
pub fn tone_centres() -> [f32; TONE_BANDS] {
    std::array::from_fn(|i| 1000.0 * 2f32.powf((i as f32 - 17.0) / 3.0))
}

/// What a recording is like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    pub loudness: Measurement,
    /// The long-term average level of each tone band in dB, relative to the
    /// mean of the middle bands, so that it says nothing about level.
    pub tone: [f32; TONE_BANDS],
}

impl Profile {
    /// Whether band `i` holds enough to be worth equalising.
    pub fn heard(&self, i: usize) -> bool {
        let top = self.tone.iter().copied().fold(SILENT, f32::max);
        self.tone[i] > top - AUDIBLE_DB
    }

    /// The true peak over the integrated loudness, in dB: how far the peaks
    /// stick out.
    pub fn peak_to_loudness_db(&self) -> f32 {
        self.loudness.true_peak_db() - self.loudness.integrated
    }
}

/// Measure a whole recording. `None` if it is silent or shorter than a
/// loudness block.
pub fn analyse(l: &[f32], r: &[f32], sample_rate: u32) -> Option<Profile> {
    let loudness = Loudness::measure(l, r, sample_rate);
    if !loudness.integrated.is_finite() {
        return None;
    }
    let frames = l.len().min(r.len());
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(WINDOW);
    let window: Vec<f32> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / WINDOW as f32).cos())
        .collect();
    let mut time = vec![0.0f32; WINDOW];
    let mut bins = vec![Complex32::default(); WINDOW / 2 + 1];
    let mut scratch = vec![Complex32::default(); fft.get_scratch_len()];
    let mut power = vec![0.0f64; WINDOW / 2 + 1];
    let mut start = 0;
    while start < frames {
        for (i, (t, w)) in time.iter_mut().zip(&window).enumerate() {
            let at = start + i;
            let x = if at < frames {
                (l[at] + r[at]) * 0.5
            } else {
                0.0
            };
            *t = if x.is_finite() { x * w } else { 0.0 };
        }
        // Pauses would only dilute every band alike.
        let loud = time.iter().any(|&x| x.abs() > 1e-4);
        if loud
            && fft
                .process_with_scratch(&mut time, &mut bins, &mut scratch)
                .is_ok()
        {
            for (p, b) in power.iter_mut().zip(&bins) {
                *p += f64::from(b.norm_sqr());
            }
        }
        start += WINDOW / 2;
    }
    let hz = sample_rate as f32 / WINDOW as f32;
    let edge = 2f32.powf(1.0 / 6.0);
    let mut tone = tone_centres().map(|centre| {
        let first = (centre / edge / hz).ceil() as usize;
        let end = ((centre * edge / hz).ceil() as usize).min(power.len());
        let sum: f64 = if first < end {
            power[first..end].iter().sum()
        } else {
            // A band narrower than a bin takes its share of the nearest one.
            let at = ((centre / hz).round() as usize).min(power.len() - 1);
            power[at] * f64::from(centre * (edge - 1.0 / edge) / hz)
        };
        if sum > 0.0 {
            10.0 * sum.log10() as f32
        } else {
            SILENT
        }
    });
    let middle = middle_mean(&tone);
    tone.iter_mut().for_each(|t| *t -= middle);
    Some(Profile { loudness, tone })
}

/// The mean of the bands from about 100 Hz to 5 kHz.
fn middle_mean(tone: &[f32; TONE_BANDS]) -> f32 {
    let middle = &tone[7..25];
    middle.iter().sum::<f32>() / middle.len() as f32
}

/// A tonal balance to aim for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToneTarget {
    #[default]
    Balanced,
    Warm,
    Bright,
}

impl ToneTarget {
    /// The third-octave levels aimed for, relative as in [`Profile::tone`].
    pub fn curve(self) -> [f32; TONE_BANDS] {
        const POINTS: [(f32, f32); 11] = [
            (20.0, -12.0),
            (31.5, -3.0),
            (63.0, 5.0),
            (125.0, 4.0),
            (250.0, 2.0),
            (500.0, 1.0),
            (1000.0, 0.0),
            (2000.0, -2.0),
            (4000.0, -4.0),
            (8000.0, -7.0),
            (20000.0, -15.0),
        ];
        let mut curve = tone_centres().map(|f| {
            let f = f.clamp(POINTS[0].0, POINTS[POINTS.len() - 1].0);
            let i = POINTS
                .windows(2)
                .position(|w| f <= w[1].0)
                .unwrap_or(POINTS.len() - 2);
            let ((a, x), (b, y)) = (POINTS[i], POINTS[i + 1]);
            let level = x + (y - x) * (f / a).log2() / (b / a).log2();
            // Octaves from 700 Hz, for the tilt of the other targets.
            let octaves = (f / 700.0).log2();
            level
                + match self {
                    Self::Balanced => 0.0,
                    Self::Warm => -0.6 * octaves,
                    Self::Bright => 0.6 * octaves,
                }
        });
        let middle = middle_mean(&curve);
        curve.iter_mut().for_each(|t| *t -= middle);
        curve
    }
}

/// A change of tone: the gain wanted in each band, and how much it matters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneChange {
    pub gain_db: [f32; TONE_BANDS],
    pub weight: [f32; TONE_BANDS],
}

/// What takes `source` towards the tone `wanted`: `amount` of the difference
/// (0 to 1), smoothed over neighbouring bands and held within `limit_db`.
/// Bands that `source`, or `wanted`, holds nothing in are left out.
pub fn tone_change(
    source: &Profile,
    wanted: &[f32; TONE_BANDS],
    amount: f32,
    limit_db: f32,
) -> ToneChange {
    let top = wanted.iter().copied().fold(SILENT, f32::max);
    let weight: [f32; TONE_BANDS] = std::array::from_fn(|i| {
        if !source.heard(i) || wanted[i] <= top - AUDIBLE_DB {
            0.0
        } else if (3..=29).contains(&i) {
            1.0
        } else {
            0.3
        }
    });
    let raw: [f32; TONE_BANDS] = std::array::from_fn(|i| wanted[i] - source.tone[i]);
    let gain_db = std::array::from_fn(|i| {
        let mut sum = 0.0;
        let mut of = 0.0;
        for (j, share) in [(i.wrapping_sub(1), 1.0), (i, 2.0), (i + 1, 1.0)] {
            if weight.get(j).is_some_and(|&w| w > 0.0) {
                sum += raw[j] * share;
                of += share;
            }
        }
        if weight[i] > 0.0 {
            (sum / of * amount).clamp(-limit_db, limit_db)
        } else {
            0.0
        }
    });
    ToneChange { gain_db, weight }
}

/// The parts of a band the fit moves: the two shelves and the two peaks of a
/// channel equaliser, with the range of each one's frequency.
const FITTED: [(usize, f32, f32, f32); 4] = [
    (1, 40.0, 100.0, 400.0),
    (2, 80.0, 500.0, 2000.0),
    (3, 500.0, 2500.0, 10_000.0),
    (4, 2000.0, 8000.0, 14_000.0),
];

fn flat() -> [EqBand; EQ_BANDS] {
    [30.0, 100.0, 500.0, 2500.0, 8000.0, 18_000.0].map(|freq_hz| EqBand {
        on: false,
        freq_hz,
        q: 0.707,
        gain_db: 0.0,
    })
}

/// The squared error that remains, leaving aside any difference in level.
fn error(bands: &[EqBand; EQ_BANDS], change: &ToneChange, sample_rate: f32) -> f32 {
    let eq = ChannelEq::new(bands, sample_rate);
    let left: [f32; TONE_BANDS] = {
        let centres = tone_centres();
        std::array::from_fn(|i| change.gain_db[i] - eq.response_db(centres[i]))
    };
    let of: f32 = change.weight.iter().sum();
    let level: f32 = left
        .iter()
        .zip(&change.weight)
        .map(|(l, w)| l * w)
        .sum::<f32>()
        / of.max(1e-6);
    let spread: f32 = left
        .iter()
        .zip(&change.weight)
        .map(|(l, w)| w * (l - level) * (l - level))
        .sum();
    // Gains that only cancel each other are not wanted.
    let effort: f32 = bands.iter().map(|b| b.gain_db * b.gain_db).sum();
    spread + 0.02 * effort
}

fn fit_one(change: &ToneChange, limit_db: f32, sample_rate: f32) -> [EqBand; EQ_BANDS] {
    let mut bands = flat();
    for (i, _, start, _) in FITTED {
        bands[i].on = true;
        bands[i].freq_hz = start;
        bands[i].q = if i == 2 || i == 3 { 1.0 } else { 0.707 };
    }
    let mut best = error(&bands, change, sample_rate);
    let (mut gain_step, mut freq_step, mut q_step) = (3.0f32, 1.6f32, 1.6f32);
    let mut rounds = 0;
    while gain_step > 0.05 && rounds < 300 {
        rounds += 1;
        let mut moved = false;
        for (i, low, _, high) in FITTED {
            let peak = i == 2 || i == 3;
            for part in 0..if peak { 3 } else { 2 } {
                for up in [true, false] {
                    let mut to = bands;
                    let b = &mut to[i];
                    let by = |x: f32, f: f32| if up { x * f } else { x / f };
                    match part {
                        0 => {
                            let step = if up { gain_step } else { -gain_step };
                            b.gain_db = (b.gain_db + step).clamp(-limit_db, limit_db);
                        }
                        1 => b.freq_hz = by(b.freq_hz, freq_step).clamp(low, high),
                        _ => b.q = by(b.q, q_step).clamp(0.3, 3.0),
                    }
                    let e = error(&to, change, sample_rate);
                    if e < best - 1e-4 {
                        best = e;
                        bands = to;
                        moved = true;
                        break;
                    }
                }
            }
        }
        if !moved {
            gain_step *= 0.5;
            freq_step = freq_step.sqrt();
            q_step = q_step.sqrt();
        }
    }
    // A band that does next to nothing is better left off.
    for b in &mut bands {
        b.gain_db = (b.gain_db * 10.0).round() / 10.0;
        b.freq_hz = b.freq_hz.round();
        b.q = (b.q * 100.0).round() / 100.0;
        b.on = b.on && b.gain_db.abs() >= 0.3;
    }
    bands
}

/// Fit up to `count` channel equalisers, one after another, each to what the
/// ones before it leave over. No band goes beyond `limit_db`. Equalisers that
/// would do nothing are left out.
pub fn fit_equalisers(
    change: &ToneChange,
    count: usize,
    limit_db: f32,
    sample_rate: f32,
) -> Vec<[EqBand; EQ_BANDS]> {
    let mut left = *change;
    let mut fitted = Vec::new();
    let centres = tone_centres();
    for _ in 0..count {
        if left.weight.iter().all(|&w| w == 0.0) {
            break;
        }
        let bands = fit_one(&left, limit_db, sample_rate);
        if bands.iter().all(|b| !b.on) {
            break;
        }
        let eq = ChannelEq::new(&bands, sample_rate);
        for (gain, &f) in left.gain_db.iter_mut().zip(&centres) {
            *gain -= eq.response_db(f);
        }
        fitted.push(bands);
    }
    fitted
}

/// A compressor's settings, as [`Compressor::new`] takes them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompressorSettings {
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

/// A lookahead limiter's settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LimiterSettings {
    pub input_db: f32,
    pub ceiling_db: f32,
    pub release_ms: f32,
    pub lookahead_ms: f32,
}

/// What a mix should come out as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MasteringTarget {
    /// Integrated loudness, in LUFS.
    pub lufs: f32,
    /// The limiter's ceiling, in dBFS.
    pub ceiling_db: f32,
    pub tone: ToneTarget,
}

/// Settings proposed for a mix, and what they measure when run over it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Proposal {
    pub eq: Option<[EqBand; EQ_BANDS]>,
    pub compressor: Option<CompressorSettings>,
    pub limiter: LimiterSettings,
    /// The mix run through all of the above and then `gain_db`.
    pub result: Measurement,
}

const RELEASE_MS: f32 = 120.0;
const LOOKAHEAD_MS: f32 = 3.0;

fn run(
    input: (&[f32], &[f32]),
    mut eq: Option<ChannelEq>,
    mut compressor: Option<Compressor>,
    mut limiter: Option<LookaheadLimiter>,
    gain: f32,
) -> (Vec<f32>, Vec<f32>) {
    input
        .0
        .iter()
        .zip(input.1)
        .map(|(&l, &r)| {
            let mut s = (l, r);
            if let Some(eq) = &mut eq {
                s = eq.tick(s.0, s.1);
            }
            if let Some(c) = &mut compressor {
                s = c.tick(s.0, s.1);
            }
            if let Some(limiter) = &mut limiter {
                s = limiter.tick(s.0, s.1);
            }
            (s.0 * gain, s.1 * gain)
        })
        .unzip()
}

/// Propose settings that take the mix `l`, `r` to `target`, with `gain_db` (the
/// master fader) still to come after them. The limiter's drive is found by
/// running the chain over the mix and measuring. `None` for silence.
pub fn propose(
    l: &[f32],
    r: &[f32],
    sample_rate: u32,
    target: &MasteringTarget,
    gain_db: f32,
) -> Option<Proposal> {
    let rate = sample_rate as f32;
    let source = analyse(l, r, sample_rate)?;
    let change = tone_change(&source, &target.tone.curve(), 0.6, 5.0);
    let eq = fit_equalisers(&change, 1, 5.0, rate).pop();
    let channel = || eq.map(|bands| ChannelEq::new(&bands, rate));
    let gain = 10f32.powf(gain_db / 20.0);

    let (el, er) = run((l, r), channel(), None, None, 1.0);
    let equalised = Loudness::measure(&el, &er, sample_rate);
    // How much of the peaks would have to go to reach the loudness.
    let excess = (equalised.true_peak_db() - equalised.integrated)
        - (target.ceiling_db + gain_db - target.lufs);
    let compressor = (excess > 3.0).then(|| CompressorSettings {
        threshold_db: ((equalised.true_peak_db() - excess.min(12.0) - 2.0).clamp(-60.0, 0.0)
            * 10.0)
            .round()
            / 10.0,
        ratio: if excess > 8.0 { 3.0 } else { 2.0 },
        attack_ms: 30.0,
        release_ms: 200.0,
        makeup_db: 0.0,
    });
    let squash = || {
        compressor.map(|c| {
            Compressor::new(
                c.threshold_db,
                c.ratio,
                c.attack_ms,
                c.release_ms,
                c.makeup_db,
                rate,
            )
        })
    };

    let frames = (LOOKAHEAD_MS * 0.001 * rate).round() as usize;
    let measure = |input_db: f32| {
        let limiter = LookaheadLimiter::new(input_db, target.ceiling_db, RELEASE_MS, frames, rate);
        let (l, r) = run((l, r), channel(), squash(), Some(limiter), gain);
        Loudness::measure(&l, &r, sample_rate)
    };
    let mut input_db = 0.0f32;
    let mut result = measure(input_db);
    for _ in 0..6 {
        let short = target.lufs - result.integrated;
        let next = ((input_db + short) * 10.0).round() / 10.0;
        let next = next.clamp(0.0, 24.0);
        if short.abs() < 0.2 || next == input_db {
            break;
        }
        input_db = next;
        result = measure(input_db);
    }
    Some(Proposal {
        eq,
        compressor,
        limiter: LimiterSettings {
            input_db,
            ceiling_db: target.ceiling_db,
            release_ms: RELEASE_MS,
            lookahead_ms: LOOKAHEAD_MS,
        },
        result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// Noise with beats in it, so that there are peaks to limit.
    fn mix(level: f32) -> (Vec<f32>, Vec<f32>) {
        let mut seed = 1u32;
        let mut low = 0.0;
        let samples: Vec<f32> = (0..SR as usize * 4)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let white = seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
                low += 0.15 * (white - low);
                let beat = if i % 12_000 < 600 { 3.0 } else { 1.0 };
                (low + white * 0.1) * beat * level
            })
            .collect();
        (samples.clone(), samples)
    }

    fn filtered(input: &(Vec<f32>, Vec<f32>), bands: &[EqBand; EQ_BANDS]) -> (Vec<f32>, Vec<f32>) {
        run(
            (&input.0, &input.1),
            Some(ChannelEq::new(bands, SR as f32)),
            None,
            None,
            1.0,
        )
    }

    fn apart(a: &Profile, b: &Profile) -> f32 {
        (5..28).map(|i| (a.tone[i] - b.tone[i]).abs()).sum::<f32>() / 23.0
    }

    #[test]
    fn silence_has_no_profile_and_a_tone_shows_in_its_band() {
        assert!(analyse(&[0.0; 48_000], &[0.0; 48_000], SR).is_none());
        let sine: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / SR as f32).sin() * 0.5)
            .collect();
        let p = analyse(&sine, &sine, SR).unwrap();
        let loudest = (0..TONE_BANDS)
            .max_by(|&a, &b| p.tone[a].total_cmp(&p.tone[b]))
            .unwrap();
        assert_eq!(loudest, 17);
        assert!(!p.heard(3));
    }

    #[test]
    fn a_fitted_equaliser_brings_one_recording_to_the_tone_of_another() {
        let plain = mix(0.2);
        let mut bands = flat();
        for (i, gain) in [(1, 6.0), (3, -5.0), (4, 4.0)] {
            bands[i].on = true;
            bands[i].gain_db = gain;
        }
        let other = filtered(&plain, &bands);
        let source = analyse(&plain.0, &plain.1, SR).unwrap();
        let reference = analyse(&other.0, &other.1, SR).unwrap();
        let change = tone_change(&source, &reference.tone, 1.0, 12.0);
        let fitted = fit_equalisers(&change, 2, 12.0, SR as f32);
        assert!(!fitted.is_empty());
        let mut out = plain.clone();
        for eq in &fitted {
            out = filtered(&out, eq);
        }
        let matched = analyse(&out.0, &out.1, SR).unwrap();
        let before = apart(&source, &reference);
        let after = apart(&matched, &reference);
        assert!(after < before * 0.4, "{before} {after}");
        assert!(after < 1.0, "{after}");
    }

    #[test]
    fn a_recording_matched_to_itself_needs_no_equaliser() {
        let plain = mix(0.2);
        let p = analyse(&plain.0, &plain.1, SR).unwrap();
        let change = tone_change(&p, &p.tone, 1.0, 12.0);
        assert!(fit_equalisers(&change, 2, 12.0, SR as f32).is_empty());
    }

    #[test]
    fn a_proposal_reaches_the_loudness_under_the_ceiling() {
        let (l, r) = mix(0.1);
        let target = MasteringTarget {
            lufs: -16.0,
            ceiling_db: -1.0,
            tone: ToneTarget::Balanced,
        };
        let p = propose(&l, &r, SR, &target, 0.0).unwrap();
        assert!(
            (p.result.integrated - target.lufs).abs() < 1.0,
            "{:?}",
            p.result
        );
        // Between samples a peak may rise a little over the sample ceiling.
        assert!(p.result.true_peak_db() < -0.2, "{:?}", p.result);
        assert!(p.limiter.input_db > 0.0);
    }

    #[test]
    fn a_fader_after_the_chain_is_made_up_for() {
        let (l, r) = mix(0.1);
        let target = MasteringTarget {
            lufs: -20.0,
            ceiling_db: -1.0,
            tone: ToneTarget::Warm,
        };
        let p = propose(&l, &r, SR, &target, -3.0).unwrap();
        assert!(
            (p.result.integrated - target.lufs).abs() < 1.0,
            "{:?}",
            p.result
        );
    }
}
