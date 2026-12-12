//! Audio files: decoding into in-memory stereo clips, sample rate conversion,
//! encoding, and a content-addressed asset store.
//!
//! First slice: whole files are decoded up front. Streaming from disk (so long
//! files don't live in RAM) comes later; the `AudioClip` API is what graph
//! nodes consume either way.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

mod encode;
mod progress;
mod resample;
mod store;

pub use encode::{
    encode, encode_with, encode_with_progress, ExportOptions, FlacBits, Format, Mp3Quality, WavBits,
};
pub use mm_core::{AudioClip, SampleSource};
pub use progress::{Cancelled, Progress};
pub use resample::{resample, resample_with};
pub use store::{AssetId, AssetStore};

/// A decoded file, plus what the stereo clip no longer shows.
#[derive(Debug)]
pub struct Decoded {
    pub clip: AudioClip,
    /// Channels in the source file.
    pub channels: usize,
}

/// Decode any format Symphonia supports (WAV, AIFF, FLAC, MP3, Ogg Vorbis, ...).
pub fn load(path: impl AsRef<Path>) -> Result<AudioClip> {
    Ok(load_limited(path, u64::MAX)?.clip)
}

/// Like [`load`], but give up as soon as the audio passes `max_frames`, so an
/// untrusted file (a small, highly compressed one, say) cannot exhaust memory.
pub fn load_limited(path: impl AsRef<Path>, max_frames: u64) -> Result<Decoded> {
    load_limited_with(path, max_frames, &mut |_| true)
}

/// Like [`load_limited`], telling `progress` how far it has got after each
/// packet, and stopping with [`Cancelled`] if it says to. A file that doesn't
/// say how long it is reports zero until it is done.
pub fn load_limited_with(
    path: impl AsRef<Path>,
    max_frames: u64,
    progress: &mut Progress,
) -> Result<Decoded> {
    let path = path.as_ref();
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .with_context(|| format!("unrecognized audio format: {}", path.display()))?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| anyhow!("no audio track"))?;
    let track_id = track.id;
    let sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| anyhow!("unknown sample rate"))?;
    let expected = track.codec_params.n_frames.filter(|&n| n > 0);
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;

    let (mut l, mut r) = (Vec::new(), Vec::new());
    let mut channels = 0;
    let mut sbuf: Option<SampleBuffer<f32>> = None;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => break,
            Err(e) => return Err(e.into()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                let ch = spec.channels.count().max(1);
                let sb = sbuf.get_or_insert_with(|| {
                    SampleBuffer::<f32>::new(decoded.capacity() as u64, spec)
                });
                sb.copy_interleaved_ref(decoded);
                channels = channels.max(ch);
                for frame in sb.samples().chunks(ch) {
                    l.push(frame[0]);
                    r.push(if ch > 1 { frame[1] } else { frame[0] });
                }
                if l.len() as u64 > max_frames {
                    return Err(anyhow!(
                        "{} is longer than the limit of {max_frames} frames",
                        path.display()
                    ));
                }
                let fraction = expected.map_or(0.0, |n| (l.len() as f64 / n as f64).min(1.0));
                if !progress(fraction as f32) {
                    return Err(Cancelled.into());
                }
            }
            Err(SymError::DecodeError(_)) => continue, // skip a corrupt packet
            Err(e) => return Err(e.into()),
        }
    }
    if l.is_empty() {
        return Err(anyhow!("{} contains no audio", path.display()));
    }
    Ok(Decoded {
        clip: AudioClip { sample_rate, l, r },
        channels,
    })
}

/// Decoded clips held in memory, keyed by a name the caller chooses.
#[derive(Default)]
pub struct MediaLibrary {
    clips: HashMap<String, Arc<AudioClip>>,
}

impl MediaLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: impl Into<String>, clip: AudioClip) -> Arc<AudioClip> {
        let clip = Arc::new(clip);
        self.clips.insert(key.into(), clip.clone());
        clip
    }

    pub fn get(&self, key: &str) -> Option<&Arc<AudioClip>> {
        self.clips.get(key)
    }

    /// Decode `path`, resample to `sample_rate`, and store it under `key`.
    pub fn load_file(
        &mut self,
        key: impl Into<String>,
        path: impl AsRef<Path>,
        sample_rate: u32,
    ) -> Result<Arc<AudioClip>> {
        let clip = resample(&load(path)?, sample_rate)?;
        Ok(self.insert(key, clip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path in a folder of its own, which goes with the returned guard.
    fn tmp(name: &str) -> (mm_testdir::TestDir, std::path::PathBuf) {
        let dir = mm_testdir::TestDir::new("mm-media");
        let path = dir.join(name);
        (dir, path)
    }

    fn write_wav(
        path: &Path,
        sr: u32,
        channels: u16,
        frames: usize,
        f: impl Fn(usize, u16) -> f32,
    ) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: sr,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..frames {
            for c in 0..channels {
                w.write_sample(f(i, c)).unwrap();
            }
        }
        w.finalize().unwrap();
    }

    #[test]
    fn decodes_stereo_wav_exactly() {
        let (_dir, p) = tmp("stereo.wav");
        write_wav(&p, 44_100, 2, 1000, |i, c| {
            if c == 0 {
                i as f32 / 1000.0
            } else {
                -0.5
            }
        });
        let clip = load(&p).unwrap();
        assert_eq!(clip.sample_rate, 44_100);
        assert_eq!(clip.frames(), 1000);
        assert!((clip.l[500] - 0.5).abs() < 1e-6);
        assert!(clip.r.iter().all(|&x| (x + 0.5).abs() < 1e-6));
    }

    #[test]
    fn mono_is_duplicated_to_both_channels() {
        let (_dir, p) = tmp("mono.wav");
        write_wav(&p, 48_000, 1, 100, |i, _| i as f32 / 100.0);
        let clip = load(&p).unwrap();
        assert_eq!(clip.l, clip.r);
        assert_eq!(clip.frames(), 100);
    }

    #[test]
    fn extra_channels_are_dropped() {
        let (_dir, p) = tmp("quad.wav");
        write_wav(&p, 48_000, 4, 50, |_, c| c as f32 * 0.1);
        let clip = load(&p).unwrap();
        assert!((clip.l[0] - 0.0).abs() < 1e-6);
        assert!((clip.r[0] - 0.1).abs() < 1e-6);
    }

    #[test]
    fn decoding_reports_how_far_it_is_and_can_be_cancelled() {
        let (_dir, p) = tmp("progress.wav");
        write_wav(&p, 48_000, 2, 100_000, |_, _| 0.1);
        let mut seen = Vec::new();
        let decoded = load_limited_with(&p, u64::MAX, &mut |f| {
            seen.push(f);
            true
        })
        .unwrap();
        assert_eq!(decoded.clip.frames(), 100_000);
        assert!(seen.len() > 1 && seen.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(seen.last(), Some(&1.0));
        let error = load_limited_with(&p, u64::MAX, &mut |_| false).unwrap_err();
        assert!(error.is::<Cancelled>(), "{error}");
    }

    #[test]
    fn rejects_non_audio_and_missing_files() {
        let (_dir, p) = tmp("junk.wav");
        std::fs::write(&p, b"this is not audio").unwrap();
        assert!(load(&p).is_err());
        assert!(load(tmp("does-not-exist.wav").1).is_err());
    }
}

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
