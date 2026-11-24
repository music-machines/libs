//! Audio file decoding into in-memory stereo clips.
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

/// Planar stereo audio. Mono sources are duplicated to both channels, and
/// sources with more than two channels keep only the first two.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioClip {
    pub sample_rate: u32,
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl AudioClip {
    pub fn frames(&self) -> usize {
        self.l.len()
    }

    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }

    /// Linear-interpolation resample. Good enough to get sessions playing at the
    /// right pitch; a proper band-limited resampler replaces it later.
    pub fn resampled(&self, target: u32) -> AudioClip {
        if target == self.sample_rate || self.l.is_empty() {
            return AudioClip {
                sample_rate: target,
                ..self.clone()
            };
        }
        let ratio = self.sample_rate as f64 / target as f64;
        let out_len = (self.frames() as f64 / ratio).round() as usize;
        let lerp = |src: &[f32], i: usize| {
            let pos = i as f64 * ratio;
            let k = pos as usize;
            let frac = (pos - k as f64) as f32;
            let a = src[k.min(src.len() - 1)];
            let b = src[(k + 1).min(src.len() - 1)];
            a + (b - a) * frac
        };
        AudioClip {
            sample_rate: target,
            l: (0..out_len).map(|i| lerp(&self.l, i)).collect(),
            r: (0..out_len).map(|i| lerp(&self.r, i)).collect(),
        }
    }
}

/// Decode any format Symphonia supports (WAV, AIFF, FLAC, MP3, Ogg Vorbis, ...).
pub fn load(path: impl AsRef<Path>) -> Result<AudioClip> {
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
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;

    let (mut l, mut r) = (Vec::new(), Vec::new());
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
                for frame in sb.samples().chunks(ch) {
                    l.push(frame[0]);
                    r.push(if ch > 1 { frame[1] } else { frame[0] });
                }
            }
            Err(SymError::DecodeError(_)) => continue, // skip a corrupt packet
            Err(e) => return Err(e.into()),
        }
    }
    if l.is_empty() {
        return Err(anyhow!("{} contains no audio", path.display()));
    }
    Ok(AudioClip { sample_rate, l, r })
}

/// Decoded clips keyed by the string a `Region::media` refers to.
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
        let clip = load(path)?.resampled(sample_rate);
        Ok(self.insert(key, clip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("cadence-media-{}-{name}", std::process::id()))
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
        let p = tmp("stereo.wav");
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
        let p = tmp("mono.wav");
        write_wav(&p, 48_000, 1, 100, |i, _| i as f32 / 100.0);
        let clip = load(&p).unwrap();
        assert_eq!(clip.l, clip.r);
        assert_eq!(clip.frames(), 100);
    }

    #[test]
    fn extra_channels_are_dropped() {
        let p = tmp("quad.wav");
        write_wav(&p, 48_000, 4, 50, |_, c| c as f32 * 0.1);
        let clip = load(&p).unwrap();
        assert!((clip.l[0] - 0.0).abs() < 1e-6);
        assert!((clip.r[0] - 0.1).abs() < 1e-6);
    }

    #[test]
    fn rejects_non_audio_and_missing_files() {
        let p = tmp("junk.wav");
        std::fs::write(&p, b"this is not audio").unwrap();
        assert!(load(&p).is_err());
        assert!(load(tmp("does-not-exist.wav")).is_err());
    }

    #[test]
    fn resampling_preserves_duration_and_pitch() {
        let sr = 24_000;
        let clip = AudioClip {
            sample_rate: sr,
            l: (0..sr as usize)
                .map(|i| (i as f32 / sr as f32 * 1000.0 * std::f32::consts::TAU).sin())
                .collect(),
            r: vec![0.0; sr as usize],
        };
        let up = clip.resampled(48_000);
        assert_eq!(up.sample_rate, 48_000);
        assert_eq!(up.frames(), 48_000);
        // Count rising zero crossings: 1 kHz for 1 s should give ~1000.
        let crossings =
            up.l.windows(2)
                .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
                .count();
        assert!((crossings as i32 - 1000).abs() <= 2, "got {crossings}");
    }

    #[test]
    fn resampling_to_same_rate_is_identity() {
        let clip = AudioClip {
            sample_rate: 48_000,
            l: vec![0.1, 0.2],
            r: vec![0.3, 0.4],
        };
        assert_eq!(clip.resampled(48_000), clip);
    }
}
