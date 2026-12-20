//! Audio files: decoding into in-memory stereo clips, sample rate conversion,
//! encoding, and a content-addressed asset store.
//!
//! Short files are decoded into an [`AudioClip`]. Long ones can stay on disk
//! instead, see [`stream`]. Graph nodes read either through [`SampleSource`].

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
mod shape;
mod store;
pub mod stream;
mod voices;

pub use encode::{
    encode, encode_source, encode_tagged, encode_with, encode_with_progress, tag_args,
    ExportOptions, FlacBits, Format, Mp3Quality, Tag, WavBits,
};
pub use mm_core::{AudioClip, SampleSource, VoiceFeed, VoiceRead};
pub use progress::{Cancelled, Progress};
pub use resample::{resample, resample_with};
pub use shape::{measure_loudness, Gain, Quantised};
pub use store::{AssetId, AssetStore};
pub use stream::{Placement, Schedule, StreamCache, StreamFile, StreamWriter};
pub use voices::VoiceStreams;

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
    let (mut l, mut r) = (Vec::new(), Vec::new());
    let decoded = decode_each(path, progress, &mut |_, a, b| {
        l.extend_from_slice(a);
        r.extend_from_slice(b);
        if l.len() as u64 > max_frames {
            return Err(anyhow!(
                "{} is longer than the limit of {max_frames} frames",
                path.display()
            ));
        }
        Ok(())
    })?;
    Ok(Decoded {
        clip: AudioClip {
            sample_rate: decoded.0,
            l,
            r,
        },
        channels: decoded.1,
    })
}

/// Takes the file's sample rate and the next run of its audio.
type Packets<'a> = dyn FnMut(u32, &[f32], &[f32]) -> Result<()> + 'a;

/// Decode `path` a packet at a time into `sink`. Returns the file's sample
/// rate and channel count.
fn decode_each(path: &Path, progress: &mut Progress, sink: &mut Packets) -> Result<(u32, usize)> {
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
    let mut frames = 0u64;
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
                l.clear();
                r.clear();
                for frame in sb.samples().chunks(ch) {
                    l.push(frame[0]);
                    r.push(if ch > 1 { frame[1] } else { frame[0] });
                }
                frames += l.len() as u64;
                sink(sample_rate, &l, &r)?;
                let fraction = expected.map_or(0.0, |n| (frames as f64 / n as f64).min(1.0));
                if !progress(fraction as f32) {
                    return Err(Cancelled.into());
                }
            }
            Err(SymError::DecodeError(_)) => continue, // skip a corrupt packet
            Err(e) => return Err(e.into()),
        }
    }
    if frames == 0 {
        return Err(anyhow!("{} contains no audio", path.display()));
    }
    Ok((sample_rate, channels))
}

/// Audio decoded and at the rate it was asked for: in memory if it is short,
/// in a cache file if not.
pub enum Loaded {
    Memory(AudioClip),
    Disk(StreamFile),
}

/// Decode `path` and resample it to `sample_rate`. Audio longer than
/// `over_frames` (counted at `sample_rate`) goes to an unnamed file in `dir` as
/// it is decoded, so it is never all in memory.
pub fn load_streaming(
    path: impl AsRef<Path>,
    sample_rate: u32,
    over_frames: u64,
    dir: &Path,
) -> Result<Loaded> {
    let how = Streaming {
        sample_rate,
        over_frames,
        max_seconds: u64::MAX,
        dir,
    };
    Ok(load_streaming_with(path, &how, &mut |_| true)?.audio)
}

/// How [`load_streaming_with`] is to load a file.
#[derive(Clone, Copy, Debug)]
pub struct Streaming<'a> {
    /// The rate to convert to.
    pub sample_rate: u32,
    /// Audio longer than this, counted at `sample_rate`, goes to disk.
    pub over_frames: u64,
    /// Give up on a file that holds more than this, so an untrusted one cannot
    /// fill the disk.
    pub max_seconds: u64,
    /// Where the files of long audio are made.
    pub dir: &'a Path,
}

/// What [`load_streaming_with`] made of a file.
pub struct Streamed {
    pub audio: Loaded,
    /// Channels in the source file.
    pub channels: usize,
    /// The source file's own sample rate.
    pub source_rate: u32,
}

/// Like [`load_streaming`], with a limit on the length, telling `progress` how
/// far it has got after each packet, and stopping with [`Cancelled`] if it says
/// to. A file that doesn't say how long it is reports zero until it is done.
pub fn load_streaming_with(
    path: impl AsRef<Path>,
    how: &Streaming,
    progress: &mut Progress,
) -> Result<Streamed> {
    let path = path.as_ref();
    let max_seconds = how.max_seconds;
    let mut keeping = Keeping::new(how);
    let mut keep = |l: &[f32], r: &[f32]| keeping.push(l, r);
    let mut converter: Option<resample::Converter> = None;
    let mut taken = 0u64;
    let (source_rate, channels) = decode_each(path, progress, &mut |rate, l, r| {
        taken += l.len() as u64;
        if taken > max_seconds.saturating_mul(u64::from(rate)) {
            return Err(anyhow!(
                "{} is longer than the limit of {max_seconds} seconds",
                path.display()
            ));
        }
        if converter.is_none() {
            converter = Some(resample::Converter::new(rate, how.sample_rate)?);
        }
        let converter = converter.as_mut().expect("just made");
        converter.push(l, r, &mut keep)
    })?;
    if let Some(converter) = converter {
        converter.finish(&mut keep)?;
    }
    Ok(Streamed {
        audio: keeping.finish()?,
        channels,
        source_rate,
    })
}

/// Convert audio at `from_rate` to `how.sample_rate`, keeping the result as
/// [`load_streaming`] would, so that neither has to be whole in memory.
/// `how.max_seconds` is not applied.
pub fn resample_streaming(
    source: &dyn SampleSource,
    from_rate: u32,
    how: &Streaming,
    progress: &mut Progress,
) -> Result<Loaded> {
    const BLOCK: u64 = 16 * 1024;
    let mut keeping = Keeping::new(how);
    let mut keep = |l: &[f32], r: &[f32]| keeping.push(l, r);
    let mut converter = resample::Converter::new(from_rate, how.sample_rate)?;
    let (mut l, mut r) = (vec![0.0; BLOCK as usize], vec![0.0; BLOCK as usize]);
    let frames = source.frames();
    let mut at = 0;
    while at < frames {
        if !progress(at as f32 / frames as f32) {
            return Err(Cancelled.into());
        }
        let n = (frames - at).min(BLOCK) as usize;
        source.read(at, &mut l[..n], &mut r[..n]);
        converter.push(&l[..n], &r[..n], &mut keep)?;
        at += n as u64;
    }
    converter.finish(&mut keep)?;
    if !progress(1.0) {
        return Err(Cancelled.into());
    }
    keeping.finish()
}

/// Audio being collected: in memory until it grows long, then in a file.
struct Keeping<'a> {
    over_frames: u64,
    dir: &'a Path,
    clip: AudioClip,
    disk: Option<StreamWriter>,
}

impl<'a> Keeping<'a> {
    fn new(how: &Streaming<'a>) -> Self {
        Self {
            over_frames: how.over_frames,
            dir: how.dir,
            clip: AudioClip {
                sample_rate: how.sample_rate,
                l: Vec::new(),
                r: Vec::new(),
            },
            disk: None,
        }
    }

    fn push(&mut self, l: &[f32], r: &[f32]) -> Result<()> {
        if let Some(writer) = &mut self.disk {
            return writer.push(l, r);
        }
        let clip = &mut self.clip;
        clip.l.extend_from_slice(l);
        clip.r.extend_from_slice(r);
        if clip.frames() as u64 > self.over_frames {
            let mut writer = StreamWriter::create(self.dir, clip.sample_rate)?;
            writer.push(&clip.l, &clip.r)?;
            (clip.l, clip.r) = (Vec::new(), Vec::new());
            self.disk = Some(writer);
        }
        Ok(())
    }

    fn finish(self) -> Result<Loaded> {
        Ok(match self.disk {
            Some(writer) => Loaded::Disk(writer.finish()?),
            None => Loaded::Memory(self.clip),
        })
    }
}

/// Seconds of a sample on disk that an instrument keeps in memory, so a note
/// can start at once.
const HEAD_SECONDS: u32 = 1;

/// Audio for an instrument to play.
pub struct Sample {
    /// All of it, or its first second if there is a `tail`.
    pub head: Arc<AudioClip>,
    /// All of a long one, to read the rest from.
    pub tail: Option<Arc<dyn SampleSource>>,
    /// The page cache the tail reads, to be kept filled through
    /// [`VoiceStreams`]; `None` offline, where the tail reads the disk itself.
    pub cache: Option<Arc<StreamCache>>,
}

/// The head of a sample on disk and the pages its instruments share, apart
/// from the timeline's, which would evict them.
type Heads = Arc<Mutex<HashMap<String, (Arc<AudioClip>, Arc<StreamCache>)>>>;

/// Decoded audio, keyed by a name the caller chooses.
///
/// Everything is held in memory unless [`MediaLibrary::stream_over`] is used,
/// after which long files stay on disk. Cloning is cheap: the audio is shared.
#[derive(Clone, Default)]
pub struct MediaLibrary {
    clips: HashMap<String, Arc<AudioClip>>,
    disk: HashMap<String, Arc<StreamCache>>,
    streaming: Option<(f64, PathBuf)>,
    offline: bool,
    heads: Heads,
    voices: VoiceStreams,
}

impl MediaLibrary {
    pub fn new() -> Self {
        Self::default()
    }

    /// From now on, keep files longer than `seconds` on disk, decoded into
    /// unnamed files in `dir`.
    pub fn stream_over(&mut self, seconds: f64, dir: impl Into<PathBuf>) {
        self.streaming = Some((seconds, dir.into()));
    }

    /// The same audio for an offline render: sources read the disk directly,
    /// blocking, so nothing is ever missing. Never play these live.
    pub fn offline(&self) -> Self {
        Self {
            offline: true,
            ..self.clone()
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, clip: AudioClip) -> Arc<AudioClip> {
        let key = key.into();
        self.disk.remove(&key);
        let clip = Arc::new(clip);
        self.clips.insert(key, clip.clone());
        clip
    }

    /// The clip under `key`, if it is held in memory.
    pub fn get(&self, key: &str) -> Option<&Arc<AudioClip>> {
        self.clips.get(key)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.clips.contains_key(key) || self.disk.contains_key(key)
    }

    /// The page cache under `key`, if that audio is on disk.
    pub fn cache(&self, key: &str) -> Option<&Arc<StreamCache>> {
        self.disk.get(key)
    }

    /// The samplers playing this library's audio from disk.
    pub fn voices(&self) -> &VoiceStreams {
        &self.voices
    }

    /// Whether any audio is on disk.
    pub fn is_streaming(&self) -> bool {
        !self.disk.is_empty()
    }

    /// Reads by instruments that wanted audio which was not in memory yet.
    pub fn voice_underruns(&self) -> u64 {
        let heads = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        heads.values().map(|(_, cache)| cache.underruns()).sum()
    }

    /// `key` for an instrument: whole if it is in memory, else its head and
    /// something to read the rest from.
    pub fn sample(&self, key: &str) -> Option<Sample> {
        if let Some(clip) = self.clips.get(key) {
            return Some(Sample {
                head: clip.clone(),
                tail: None,
                cache: None,
            });
        }
        let file = self.disk.get(key)?.file();
        let mut heads = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        let held = heads
            .get(key)
            .filter(|(_, cache)| Arc::ptr_eq(cache.file(), file));
        let (head, cache) = match held {
            Some((head, cache)) => (head.clone(), cache.clone()),
            None => {
                let rate = file.sample_rate();
                let frames = file.frames().min(u64::from(rate * HEAD_SECONDS)) as usize;
                let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
                file.read_at(0, &mut l, &mut r).ok()?;
                let head = Arc::new(AudioClip {
                    sample_rate: rate,
                    l,
                    r,
                });
                let cache = Arc::new(StreamCache::new(file.clone()));
                heads.insert(key.to_string(), (head.clone(), cache.clone()));
                (head, cache)
            }
        };
        Some(if self.offline {
            Sample {
                head,
                tail: Some(file.clone()),
                cache: None,
            }
        } else {
            Sample {
                head,
                tail: Some(cache.clone()),
                cache: Some(cache),
            }
        })
    }

    /// Something to play `key` from, wherever it is kept.
    pub fn source(&self, key: &str) -> Option<Arc<dyn SampleSource>> {
        if let Some(clip) = self.clips.get(key) {
            return Some(clip.clone());
        }
        let cache = self.disk.get(key)?;
        Some(if self.offline {
            cache.file().clone()
        } else {
            cache.clone()
        })
    }

    pub fn sample_rate(&self, key: &str) -> Option<u32> {
        match self.clips.get(key) {
            Some(clip) => Some(clip.sample_rate),
            None => Some(self.disk.get(key)?.file().sample_rate()),
        }
    }

    pub fn frames(&self, key: &str) -> Option<u64> {
        Some(self.source(key)?.frames())
    }

    pub fn seconds(&self, key: &str) -> Option<f64> {
        Some(self.frames(key)? as f64 / f64::from(self.sample_rate(key)?))
    }

    /// The whole of `key` in memory, reading it in if it is on disk. For work
    /// that needs all of the signal at once; drop it when that is done.
    pub fn full(&self, key: &str) -> Option<Arc<AudioClip>> {
        match self.clips.get(key) {
            Some(clip) => Some(clip.clone()),
            None => Some(Arc::new(self.disk.get(key)?.file().load().ok()?)),
        }
    }

    /// The lowest and highest value of the two channels' average over
    /// `frames` of `key`, for drawing waveforms. `None` if there is no audio
    /// there. For audio on disk, long ranges come from a summary and may take
    /// in up to 511 frames either side.
    pub fn min_max(&self, key: &str, frames: std::ops::Range<u64>) -> Option<(f32, f32)> {
        let Some(clip) = self.clips.get(key) else {
            return self.disk.get(key)?.file().min_max(frames);
        };
        let end = (frames.end as usize).min(clip.frames());
        let start = frames.start as usize;
        if start >= end {
            return None;
        }
        let mut out = (f32::MAX, f32::MIN);
        for (l, r) in clip.l[start..end].iter().zip(&clip.r[start..end]) {
            let v = (l + r) * 0.5;
            out = (out.0.min(v), out.1.max(v));
        }
        Some(out)
    }

    /// Decode `path`, resample to `sample_rate`, and store it under `key`.
    pub fn load_file(
        &mut self,
        key: impl Into<String>,
        path: impl AsRef<Path>,
        sample_rate: u32,
    ) -> Result<()> {
        let key = key.into();
        let loaded = match &self.streaming {
            Some((seconds, dir)) => {
                let over = (seconds * f64::from(sample_rate)) as u64;
                load_streaming(path, sample_rate, over, dir)?
            }
            None => Loaded::Memory(resample(&load(path)?, sample_rate)?),
        };
        match loaded {
            Loaded::Memory(clip) => {
                self.insert(key, clip);
            }
            Loaded::Disk(file) => {
                self.clips.remove(&key);
                self.disk
                    .insert(key, Arc::new(StreamCache::new(Arc::new(file))));
            }
        }
        Ok(())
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
    fn a_long_file_stays_on_disk_and_reads_the_same() {
        let (dir, p) = tmp("long.wav");
        write_wav(&p, 44_100, 2, 120_000, |i, c| {
            (i as f32 * 0.01 + c as f32).sin() * 0.4
        });
        let whole = resample(&load(&p).unwrap(), 48_000).unwrap();
        let mut media = MediaLibrary::new();
        media.stream_over(1.0, dir.join("cache"));
        media.load_file("a", &p, 48_000).unwrap();
        assert!(media.get("a").is_none() && media.contains("a"));
        assert_eq!(media.frames("a"), Some(whole.frames() as u64));
        assert_eq!(*media.full("a").unwrap(), whole);
        media.stream_over(10.0, dir.join("cache"));
        media.load_file("b", &p, 48_000).unwrap();
        assert_eq!(**media.get("b").unwrap(), whole);
    }

    #[test]
    fn a_streamed_load_says_what_it_read_and_can_be_stopped_or_limited() {
        let (dir, p) = tmp("limited.wav");
        write_wav(&p, 8_000, 1, 24_000, |_, _| 0.25);
        let how = Streaming {
            sample_rate: 8_000,
            over_frames: 100,
            max_seconds: 3,
            dir: dir.path(),
        };
        let mut seen = Vec::new();
        let done = load_streaming_with(&p, &how, &mut |f| {
            seen.push(f);
            true
        })
        .unwrap();
        assert_eq!((done.channels, done.source_rate), (1, 8_000));
        assert!(matches!(done.audio, Loaded::Disk(ref f) if f.load().unwrap().frames() == 24_000));
        assert_eq!(seen.last(), Some(&1.0));
        let error = load_streaming_with(&p, &how, &mut |_| false).err().unwrap();
        assert!(error.is::<Cancelled>(), "{error}");
        let short = Streaming {
            max_seconds: 2,
            ..how
        };
        assert!(load_streaming_with(&p, &short, &mut |_| true).is_err());
    }

    #[test]
    fn resampling_through_disk_gives_what_resampling_in_memory_does() {
        let dir = mm_testdir::TestDir::new("mm-media");
        let clip = AudioClip {
            sample_rate: 44_100,
            l: (0..50_000).map(|i| (i as f32 * 0.01).sin() * 0.4).collect(),
            r: (0..50_000).map(|i| (i as f32 * 0.02).sin() * 0.3).collect(),
        };
        let how = Streaming {
            sample_rate: 48_000,
            over_frames: 100,
            max_seconds: u64::MAX,
            dir: dir.path(),
        };
        let Loaded::Disk(file) = resample_streaming(&clip, 44_100, &how, &mut |_| true).unwrap()
        else {
            panic!("kept in memory");
        };
        assert_eq!(file.load().unwrap(), resample(&clip, 48_000).unwrap());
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
