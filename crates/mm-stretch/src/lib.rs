//! Changing how long audio lasts and how high it sounds. These work on whole
//! stretches of audio and allocate, so they are not for the audio thread.
//!
//! - [`change_speed`] plays it faster or slower, like a tape: pitch and length
//!   change together.
//! - [`change_tempo`] changes the length and keeps the pitch.
//! - [`change_pitch`] changes the pitch and keeps the length.
//! - [`warp`] moves chosen moments to other times and keeps the pitch.
//! - [`onsets`] finds where notes and hits begin, and [`tempo`] how fast they go.
//! - [`track_pitch`] follows the pitch of one voice, and [`retune`] changes it.
//! - [`beats`] finds where each beat of a performance falls, and [`downbeats`]
//!   which of them begin a bar.
//!
//! Audio is one `Vec` per channel; all must be the same length. Channels are
//! stretched together, so the phase between them, which places a sound in
//! stereo, stays. Each function takes a progress callback, told how far it has
//! got from 0 to 1; returning `false` stops it with [`Cancelled`].

mod beats;
mod complex;
mod meter;
mod modes;
mod onsets;
mod pitch;
mod resample;
mod stream;
mod tempo;
mod vocoder;

pub use beats::beats;
pub use meter::downbeats;
pub use modes::{warp_mode, warp_sliced, Mode, SliceOptions};
pub use onsets::{onsets, Onset};
pub use pitch::{
    retune, retune_to, track_pitch, PitchNote, PitchTrack, Plan, Retune, MAX_PITCH_SHIFT,
};
pub use resample::{resample, resample_streaming};
pub use stream::{Read, Write};
pub use tempo::{tempo, Tempo};
pub use vocoder::{stretch, stretch_streaming, warp, warp_along};

/// Told how far an operation has got; `false` stops it.
pub type Progress<'a> = dyn FnMut(f32) -> bool + 'a;

/// The error of an operation its [`Progress`] stopped.
#[derive(Debug, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// The frames `frames` become when something plays `speed` times as fast.
pub fn len_at_speed(frames: usize, speed: f64) -> usize {
    (frames as f64 / speed).round() as usize
}

/// `channels` played `speed` times as fast, so [`len_at_speed`] frames long.
pub fn change_speed(
    channels: &[&[f32]],
    speed: f64,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let len = len_at_speed(channels.first().map_or(0, |c| c.len()), speed);
    resample(channels, len, progress)
}

/// `channels` at `tempo` times the pace and the same pitch, so
/// [`len_at_speed`] frames long.
pub fn change_tempo(
    channels: &[&[f32]],
    tempo: f64,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let len = len_at_speed(channels.first().map_or(0, |c| c.len()), tempo);
    stretch(channels, len, sample_rate, progress)
}

/// `channels` with every pitch moved by `semitones`, as long as before.
pub fn change_pitch(
    channels: &[&[f32]],
    semitones: f64,
    sample_rate: u32,
    progress: &mut Progress,
) -> Result<Vec<Vec<f32>>, Cancelled> {
    let frames = channels.first().map_or(0, |c| c.len());
    let ratio = 2f64.powf(semitones / 12.0);
    // Make it `ratio` times as long at the same pitch, then play that faster.
    let longer = (frames as f64 * ratio).round() as usize;
    let stretched = stretch(channels, longer, sample_rate, &mut |p| progress(p * 0.7))?;
    let stretched: Vec<&[f32]> = stretched.iter().map(Vec::as_slice).collect();
    resample(&stretched, frames, &mut |p| progress(0.7 + p * 0.3))
}
