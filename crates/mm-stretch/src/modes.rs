//! Ways to move moments of audio to other times, each for a kind of material.
//!
//! - [`Mode::Polyphonic`] is the phase vocoder of [`crate::warp_along`]: it
//!   suits anything, chords and mixes included.
//! - [`Mode::Complex`] takes the hits and the held sound apart first and moves
//!   each with windows that suit it: for dense mixes, at about three times the
//!   work.
//! - [`Mode::Monophonic`] repeats or drops whole periods of one voice (pitch
//!   synchronous overlap-add), so it keeps a voice's formants and has no
//!   phasiness. It needs the audio to be one voice or instrument.
//! - [`Mode::Slicing`] cuts the audio at its hits and lays each slice down
//!   where it is wanted, at its own speed. A slice that has to fill more room
//!   than it has ends in silence. It suits drums and other short sounds.
//! - [`Mode::Rhythmic`] is slicing, but a slice that has to fill more room
//!   goes on by looping its tail. It suits rhythmic material with sustain.
//! - [`Mode::Speed`] plays the audio faster or slower, like tape: the pitch
//!   follows the speed.

use crate::complex::warp_complex;
use crate::pitch::marks;
use crate::{track_pitch, warp_along, Cancelled, Progress};

/// What a piece of audio is moved with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Polyphonic,
    Monophonic,
    Slicing,
    Rhythmic,
    Speed,
    Complex,
}

/// What Slicing and Rhythmic do with each slice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliceOptions {
    /// The part of each slice that is played, from its start: 1 is all of it.
    pub length: f64,
    /// How far each slice's level falls away by the end of its room: 0 holds
    /// it, 1 falls to nothing.
    pub decay: f64,
    /// Slicing only: fill a gap by looping the slice's tail, as Rhythmic does.
    pub fill: bool,
    /// The length of the tail that is looped, in seconds.
    pub loop_secs: f64,
    /// Cut only at the anchors, not at `hits`: tracks of one take warped with
    /// the same anchors are then cut in the same places.
    pub anchors_only: bool,
}

impl Default for SliceOptions {
    fn default() -> Self {
        Self {
            length: 1.0,
            decay: 0.0,
            fill: false,
            loop_secs: 0.04,
            anchors_only: false,
        }
    }
}

/// Fade at a slice's edges, in seconds.
const EDGE: f64 = 0.004;
/// The period of the noise grains between voiced stretches, in seconds.
const NOISE_PERIOD: f64 = 0.01;

/// `channels` over `len` frames with each of `anchors` (a frame of the input,
/// and the frame of the output it plays at) held in place, and `bends` too,
/// where the mode treats them alike. `hits` are input frames where a sound
/// begins, which Slicing and Rhythmic cut at; the others ignore them.
#[allow(clippy::too_many_arguments)]
pub fn warp_mode(
    mode: Mode,
    channels: &[&[f32]],
    anchors: &[(usize, usize)],
    bends: &[(usize, usize)],
    hits: &[usize],
    len: usize,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let options = SliceOptions::default();
    warp_sliced(
        mode,
        &options,
        channels,
        anchors,
        bends,
        hits,
        len,
        sample_rate,
        progress,
    )
}

/// [`warp_mode`] with what Slicing and Rhythmic do with their slices.
#[allow(clippy::too_many_arguments)]
pub fn warp_sliced(
    mode: Mode,
    options: &SliceOptions,
    channels: &[&[f32]],
    anchors: &[(usize, usize)],
    bends: &[(usize, usize)],
    hits: &[usize],
    len: usize,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    if mode == Mode::Polyphonic || frames == 0 || len == 0 {
        return warp_along(channels, anchors, bends, len, sample_rate, progress);
    }
    // Nothing moved: what rings and what hits add up to the input as it was.
    let unmoved = len == frames && anchors.iter().chain(bends).all(|a| a.0 == a.1);
    if mode == Mode::Complex && !unmoved {
        return warp_complex(channels, anchors, bends, len, sample_rate, progress);
    }
    if mode == Mode::Complex {
        return Ok(channels.iter().map(|c| c.to_vec()).collect());
    }
    let map = Knots::new(frames, len, anchors, bends);
    match mode {
        Mode::Speed => speed(channels, &map, len, progress),
        Mode::Slicing | Mode::Rhythmic => slices(
            channels,
            &map,
            if options.anchors_only { &[] } else { hits },
            anchors,
            len,
            sample_rate,
            mode == Mode::Rhythmic || options.fill,
            options,
            progress,
        ),
        _ => voice(channels, &map, len, sample_rate, progress),
    }
}

/// Straight lines between moments, as (output, input) frames.
struct Knots(Vec<(f64, f64)>);

impl Knots {
    fn new(
        frames: usize,
        len: usize,
        anchors: &[(usize, usize)],
        bends: &[(usize, usize)],
    ) -> Self {
        let mut all: Vec<(usize, usize)> = anchors.iter().chain(bends).copied().collect();
        all.sort();
        let mut knots = vec![(0.0, 0.0)];
        for (i, o) in all {
            let last = knots[knots.len() - 1];
            if (o as f64) > last.0 && (i as f64) > last.1 && o < len && i < frames {
                knots.push((o as f64, i as f64));
            }
        }
        knots.push((len as f64, frames as f64));
        Self(knots)
    }

    /// Straight lines through (x, y) pairs, extended past the ends.
    fn line(pairs: impl Fn(usize) -> (f64, f64), count: usize, at: f64) -> f64 {
        let (mut lo, mut hi) = (0, count);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if pairs(mid).0 <= at {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let a = pairs(lo.min(count - 2));
        let b = pairs(lo.min(count - 2) + 1);
        a.1 + (at - a.0) * (b.1 - a.1) / (b.0 - a.0).max(1e-9)
    }

    fn input_at(&self, output: f64) -> f64 {
        Self::line(|k| self.0[k], self.0.len(), output)
    }

    fn output_at(&self, input: f64) -> f64 {
        Self::line(|k| (self.0[k].1, self.0[k].0), self.0.len(), input)
    }
}

fn sample(c: &[f32], at: f64) -> f32 {
    let i = at.floor();
    if i < 0.0 || i as usize + 1 >= c.len() {
        return c.get(i.max(0.0) as usize).copied().unwrap_or(0.0);
    }
    let f = (at - i) as f32;
    c[i as usize] * (1.0 - f) + c[i as usize + 1] * f
}

fn speed(
    channels: &[&[f32]],
    map: &Knots,
    len: usize,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let mut out = vec![vec![0.0f32; len]; channels.len()];
    for n in 0..len {
        if n.is_multiple_of(65_536) && !progress(n as f32 / len as f32) {
            return Err(Cancelled);
        }
        let at = map.input_at(n as f64);
        for (o, c) in out.iter_mut().zip(channels) {
            o[n] = sample(c, at);
        }
    }
    progress(1.0);
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn slices(
    channels: &[&[f32]],
    map: &Knots,
    hits: &[usize],
    anchors: &[(usize, usize)],
    len: usize,
    rate: u32,
    looped: bool,
    options: &SliceOptions,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels[0].len();
    let mut starts: Vec<usize> = hits
        .iter()
        .copied()
        .chain(anchors.iter().map(|a| a.0))
        .filter(|&h| h > 0 && h < frames)
        .collect();
    starts.push(0);
    starts.sort_unstable();
    starts.dedup();
    let edge = ((f64::from(rate) * EDGE) as usize).max(1);
    let mut out = vec![vec![0.0f32; len]; channels.len()];
    for (k, &from) in starts.iter().enumerate() {
        if !progress(k as f32 / starts.len() as f32) {
            return Err(Cancelled);
        }
        let to = starts.get(k + 1).copied().unwrap_or(frames);
        let begin = map.output_at(from as f64).round().max(0.0) as usize;
        let end = if k + 1 == starts.len() {
            len
        } else {
            (map.output_at(to as f64).round() as usize).min(len)
        };
        if end <= begin {
            continue;
        }
        let room = end - begin;
        // What of the slice is used.
        let own = ((to - from) as f64 * options.length.clamp(0.01, 1.0)).round() as usize;
        let own = own.clamp(1, to - from);
        let played = own.min(room);
        // A slice cut short, or left short of its room, fades out.
        let fade_out = edge.min(played / 2 + 1);
        let fade_in = if k == 0 {
            1
        } else {
            (edge / 8).max(1).min(played / 2 + 1)
        };
        for (o, c) in out.iter_mut().zip(channels) {
            for n in 0..played {
                let g = (((n + 1) as f32) / fade_in as f32)
                    .min(((played - n) as f32) / fade_out as f32)
                    .min(1.0);
                o[begin + n] += c[from + n] * g;
            }
        }
        if looped && own < room {
            // Go on with the tail, laid over itself with a crossfade.
            let tail = ((f64::from(rate) * options.loop_secs.max(0.0)) as usize)
                .min(own / 2)
                .max(edge * 2);
            if own < tail * 2 || tail < 2 {
                die_away(&mut out, begin, end, options.decay);
                continue;
            }
            let fade = tail / 2;
            let mut at = begin + own;
            while at < end {
                for (o, c) in out.iter_mut().zip(channels) {
                    for n in 0..tail {
                        let Some(slot) = o.get_mut(at + n - fade.min(at - begin)) else {
                            break;
                        };
                        let pos = at + n - fade.min(at - begin);
                        if pos >= end + fade {
                            break;
                        }
                        let rise = ((n as f32 + 1.0) / fade as f32).min(1.0);
                        let fall = (((tail - n) as f32) / fade as f32).min(1.0);
                        // The overall fade-out at the end of the room.
                        let last =
                            (((end + edge).saturating_sub(pos)) as f32 / edge as f32).min(1.0);
                        *slot += c[from + own - tail + n] * rise * fall * last;
                    }
                }
                at += tail - fade;
            }
        }
        die_away(&mut out, begin, end, options.decay);
    }
    progress(1.0);
    Ok(out)
}

/// Let the level of the slice laid from `begin` to `end` fall away.
fn die_away(out: &mut [Vec<f32>], begin: usize, end: usize, decay: f64) {
    let decay = decay.clamp(0.0, 1.0) as f32;
    if decay == 0.0 {
        return;
    }
    for o in out {
        let room = (end - begin).max(1) as f32;
        for (n, x) in o[begin..end].iter_mut().enumerate() {
            *x *= 1.0 - decay * n as f32 / room;
        }
    }
}

fn voice(
    channels: &[&[f32]],
    map: &Knots,
    len: usize,
    rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels[0].len();
    let track = track_pitch(channels, rate, &mut |p| progress(p * 0.4))?;
    let hop = track.hop.max(1);
    let mut mono = vec![0.0f32; frames];
    for c in channels {
        for (m, &s) in mono.iter_mut().zip(*c) {
            *m += s / channels.len() as f32;
        }
    }
    let sr = f64::from(rate);
    let period_at = |at: usize| -> usize {
        let p = track
            .pitch
            .get((at + hop / 2) / hop)
            .copied()
            .unwrap_or(f32::NAN);
        if p.is_nan() {
            ((sr * NOISE_PERIOD) as usize).max(2)
        } else {
            ((sr / (440.0 * 2f64.powf((f64::from(p) - 69.0) / 12.0))).round() as usize).max(2)
        }
    };
    // A mark in each period: found by alignment where the sound is pitched,
    // and regular where it is not.
    let mut all: Vec<usize> = Vec::new();
    let readings = track.pitch.len();
    let mut i = 0;
    while i < readings {
        let voiced = !track.pitch[i].is_nan();
        let first = i;
        while i < readings && track.pitch[i].is_nan() != voiced {
            i += 1;
        }
        let from = (first * hop).saturating_sub(hop / 2);
        let to = (i * hop + hop / 2).min(frames);
        if to <= from {
            continue;
        }
        if voiced {
            let found = marks(&mono, from, to, &period_at);
            all.extend(found);
        } else {
            let mut at = from;
            while at < to {
                all.push(at);
                at += period_at(at);
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    if all.is_empty() {
        all.push(0);
    }
    let mut out = vec![vec![0.0f32; len + 4096]; channels.len()];
    let mut weight = vec![0.0f32; len + 4096];
    let mut at = 0.0f64;
    let mut count = 0usize;
    while at < len as f64 {
        count += 1;
        if count.is_multiple_of(512) && !progress(0.4 + 0.6 * (at / len as f64) as f32) {
            return Err(Cancelled);
        }
        let want = map.input_at(at);
        let nearest = all.partition_point(|&m| (m as f64) < want);
        let pick = if nearest == 0 {
            0
        } else if nearest == all.len()
            || (want - all[nearest - 1] as f64) <= (all[nearest] as f64 - want)
        {
            nearest - 1
        } else {
            nearest
        };
        let mark = all[pick];
        let half = period_at(mark);
        let centre = at.round() as i64;
        for k in -(half as i64) + 1..half as i64 {
            let (Ok(src), Ok(dst)) = (
                usize::try_from(mark as i64 + k),
                usize::try_from(centre + k),
            ) else {
                continue;
            };
            if src >= frames || dst >= len {
                continue;
            }
            let w = 0.5 + 0.5 * (std::f32::consts::PI * k as f32 / half as f32).cos();
            weight[dst] += w;
            for (o, c) in out.iter_mut().zip(channels) {
                o[dst] += c[src] * w;
            }
        }
        at += half as f64;
    }
    for o in &mut out {
        for (x, w) in o.iter_mut().zip(&weight) {
            *x /= w.max(0.5);
        }
        o.truncate(len);
    }
    progress(1.0);
    Ok(out)
}
