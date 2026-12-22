//! Writing audio files with an ffmpeg subprocess.
//!
//! ffmpeg only ever receives raw samples we produced, on stdin. Decoding goes
//! through Symphonia, so untrusted files never reach it. Arguments are passed
//! directly, never through a shell.

use std::ffi::OsString;
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use mm_core::{AudioClip, SampleSource};

use crate::{Cancelled, Progress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// PCM, 24-bit by default. See [`ExportOptions::wav_bits`].
    Wav,
    /// 24-bit by default. See [`ExportOptions::flac_bits`].
    Flac,
    /// LAME, VBR quality 2 by default. See [`ExportOptions::mp3`].
    Mp3,
    /// Vorbis, quality 5 by default. See [`ExportOptions::ogg_quality`].
    Ogg,
    /// Opus in an Ogg container, 128 kb/s by default. Needs an ffmpeg built
    /// with `libopus`. Opus always runs at 48 kHz internally, so ffmpeg
    /// resamples other rates.
    Opus,
}

/// Sample format of a WAV file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavBits {
    Pcm16,
    Pcm24,
    Float32,
}

/// FLAC sample size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlacBits {
    Bits16,
    Bits24,
}

/// MP3 rate control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mp3Quality {
    /// Variable bit rate, `0` (best) to `9` (smallest).
    Vbr(u8),
    /// Constant bit rate in kb/s, `32` to `320`.
    Cbr(u32),
}

/// Per-format encoder settings. `Default` is what [`encode`] uses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExportOptions {
    pub wav_bits: WavBits,
    pub flac_bits: FlacBits,
    /// `0` (fastest) to `12` (smallest file). Never changes the audio.
    pub flac_compression: u8,
    pub mp3: Mp3Quality,
    /// Vorbis quality, `-1.0` (smallest) to `10.0` (best).
    pub ogg_quality: f32,
    /// Opus bit rate in kb/s, `6` to `510`.
    pub opus_kbps: u32,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            wav_bits: WavBits::Pcm24,
            flac_bits: FlacBits::Bits24,
            flac_compression: 5,
            mp3: Mp3Quality::Vbr(2),
            ogg_quality: 5.0,
            opus_kbps: 128,
        }
    }
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
            Format::Ogg => "ogg",
            Format::Opus => "opus",
        }
    }

    fn args(self, o: &ExportOptions) -> Result<Vec<String>> {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Ok(match self {
            Format::Wav => {
                let codec = match o.wav_bits {
                    WavBits::Pcm16 => "pcm_s16le",
                    WavBits::Pcm24 => "pcm_s24le",
                    WavBits::Float32 => "pcm_f32le",
                };
                v(&["-c:a", codec, "-f", "wav"])
            }
            Format::Flac => {
                if o.flac_compression > 12 {
                    bail!("FLAC compression level must be 0 to 12");
                }
                let fmt = match o.flac_bits {
                    FlacBits::Bits16 => "s16",
                    FlacBits::Bits24 => "s32",
                };
                let mut a = v(&["-c:a", "flac", "-sample_fmt", fmt]);
                a.extend(v(&["-compression_level", &o.flac_compression.to_string()]));
                a.extend(v(&["-f", "flac"]));
                a
            }
            Format::Mp3 => {
                let mut a = v(&["-c:a", "libmp3lame"]);
                match o.mp3 {
                    Mp3Quality::Vbr(q) if q <= 9 => a.extend(v(&["-q:a", &q.to_string()])),
                    Mp3Quality::Cbr(k) if (32..=320).contains(&k) => {
                        a.extend(v(&["-b:a", &format!("{k}k")]))
                    }
                    other => bail!("MP3 quality out of range: {other:?}"),
                }
                a.extend(v(&["-f", "mp3"]));
                a
            }
            Format::Ogg => {
                if !(-1.0..=10.0).contains(&o.ogg_quality) {
                    bail!("Ogg quality must be -1 to 10");
                }
                v(&[
                    "-c:a",
                    "libvorbis",
                    "-q:a",
                    &o.ogg_quality.to_string(),
                    "-f",
                    "ogg",
                ])
            }
            Format::Opus => {
                if !(6..=510).contains(&o.opus_kbps) {
                    bail!("Opus bit rate must be 6 to 510 kb/s");
                }
                v(&[
                    "-c:a",
                    "libopus",
                    "-b:a",
                    &format!("{}k", o.opus_kbps),
                    "-f",
                    "opus",
                ])
            }
        })
    }
}

/// Write `clip` to `dest`, replacing it. With `channels == 1` the two sides are
/// averaged, which is exact for audio that was mono to begin with.
pub fn encode(
    clip: &AudioClip,
    channels: u16,
    format: Format,
    dest: &Path,
    ffmpeg: &Path,
) -> Result<()> {
    encode_with(
        clip,
        channels,
        format,
        &ExportOptions::default(),
        dest,
        ffmpeg,
    )
}

/// Like [`encode`], with explicit encoder settings. Out-of-range settings are
/// rejected before ffmpeg is started.
pub fn encode_with(
    clip: &AudioClip,
    channels: u16,
    format: Format,
    options: &ExportOptions,
    dest: &Path,
    ffmpeg: &Path,
) -> Result<()> {
    encode_with_progress(clip, channels, format, options, dest, ffmpeg, &mut |_| true)
}

/// Frames handed to ffmpeg between one report and the next.
const REPORT_FRAMES: usize = 16 * 1024;

/// Like [`encode_with`], telling `progress` how much of the audio ffmpeg has
/// taken. If it says to stop, ffmpeg is killed and the result is
/// [`Cancelled`], with `dest` possibly partly written.
pub fn encode_with_progress(
    clip: &AudioClip,
    channels: u16,
    format: Format,
    options: &ExportOptions,
    dest: &Path,
    ffmpeg: &Path,
    progress: &mut Progress,
) -> Result<()> {
    let rate = clip.sample_rate;
    encode_source(
        clip, rate, channels, format, options, dest, ffmpeg, progress,
    )
}

/// Like [`encode_with_progress`], reading the audio from any source, so it
/// need not be in memory: a [`crate::StreamFile`], say. The source is read on
/// this thread and may block.
#[allow(clippy::too_many_arguments)]
pub fn encode_source(
    source: &dyn SampleSource,
    sample_rate: u32,
    channels: u16,
    format: Format,
    options: &ExportOptions,
    dest: &Path,
    ffmpeg: &Path,
    progress: &mut Progress,
) -> Result<()> {
    encode_tagged(
        source,
        sample_rate,
        channels,
        format,
        options,
        &[],
        dest,
        ffmpeg,
        progress,
    )
}

/// A metadata tag (title, artist, ...) to write into an encoded file: a name
/// and a value.
pub type Tag = (String, String);

/// ffmpeg arguments writing `tags`. Names are letters, digits and
/// underscores (lower-cased), which every format that holds free-form tags accepts; anything
/// else in a name is dropped, and a tag with no name or no value is skipped.
/// Tags cannot start an option: ffmpeg gets each as the one argument
/// `NAME=value` after `-metadata`.
pub fn tag_args(tags: &[Tag]) -> Vec<String> {
    let mut args = Vec::new();
    for (name, value) in tags {
        let name: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(32)
            .collect::<String>()
            .to_ascii_lowercase();
        // Control characters, other than a line break in a comment, don't
        // belong in a tag; ffmpeg's own limit is far above this one.
        let value: String = value
            .chars()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(4096)
            .collect();
        if name.is_empty() || value.trim().is_empty() {
            continue;
        }
        args.push("-metadata".to_string());
        args.push(format!("{name}={value}"));
    }
    args
}

/// Like [`encode_source`], also writing `tags` into the file. Which tags a
/// format keeps is up to it: WAV keeps the common ones (title, artist, album,
/// date, genre, comment, track), MP3 stores ID3 frames, and FLAC, Ogg and Opus
/// keep any name.
#[allow(clippy::too_many_arguments)]
pub fn encode_tagged(
    source: &dyn SampleSource,
    sample_rate: u32,
    channels: u16,
    format: Format,
    options: &ExportOptions,
    tags: &[Tag],
    dest: &Path,
    ffmpeg: &Path,
    progress: &mut Progress,
) -> Result<()> {
    if !(1..=2).contains(&channels) {
        bail!("can only write mono or stereo, not {channels} channels");
    }
    let format_args = format.args(options)?;
    let to_24_bits = match format {
        Format::Wav => options.wav_bits == WavBits::Pcm24,
        Format::Flac => options.flac_bits == FlacBits::Bits24,
        _ => false,
    };
    // The explicit protocol stops a name like `http:...` being read as a URL.
    let mut target = OsString::from("file:");
    target.push(dest);

    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "f32le", "-ar", &sample_rate.to_string()])
        .args(["-ac", &channels.to_string(), "-i", "pipe:0"])
        .args(format_args)
        .args(tag_args(tags))
        .arg(target)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", ffmpeg.display()))?;
    let stdin = child.stdin.take().expect("stdin was piped");
    let mut stderr = child.stderr.take().expect("stderr was piped");

    // Drain stderr on another thread while stdin is fed, so neither pipe can
    // fill and stall the other.
    let (fed, why) = std::thread::scope(|scope| {
        let drain = scope.spawn(move || {
            let mut why = Vec::new();
            stderr.read_to_end(&mut why).map(|_| why)
        });
        let fed = feed(source, channels, to_24_bits, stdin, progress);
        // Kill before waiting: a cancelled encode should not finish the file.
        if matches!(&fed, Ok(false)) {
            let _ = child.kill();
        }
        (fed, drain.join())
    });
    let status = child.wait()?;
    if matches!(&fed, Ok(false)) {
        return Err(Cancelled.into());
    }
    if !status.success() {
        let why = why.map_err(|_| anyhow!("reading from ffmpeg panicked"))??;
        let why = String::from_utf8_lossy(&why);
        bail!("ffmpeg failed ({status}): {}", why.trim());
    }
    fed?;
    Ok(())
}

/// Write the samples to ffmpeg, closing its input at the end. Resolves false if
/// `progress` called a halt.
fn feed(
    source: &dyn SampleSource,
    channels: u16,
    to_24_bits: bool,
    stdin: ChildStdin,
    progress: &mut Progress,
) -> std::io::Result<bool> {
    let mut w = BufWriter::new(stdin);
    let frames = source.frames();
    let (mut left, mut right) = (vec![0.0; REPORT_FRAMES], vec![0.0; REPORT_FRAMES]);
    let mut at = 0;
    while at < frames {
        if !progress((at as f64 / frames as f64) as f32) {
            return Ok(false);
        }
        let n = (frames - at).min(REPORT_FRAMES as u64) as usize;
        source.read(at, &mut left[..n], &mut right[..n]);
        let fit = |x: f32| if to_24_bits { nearest_24_bit(x) } else { x };
        for (&l, &r) in left[..n].iter().zip(&right[..n]) {
            if channels == 1 {
                w.write_all(&fit((l + r) * 0.5).to_le_bytes())?;
            } else {
                w.write_all(&fit(l).to_le_bytes())?;
                w.write_all(&fit(r).to_le_bytes())?;
            }
        }
        at += n as u64;
    }
    w.flush()?;
    Ok(progress(1.0))
}

/// `x` on the nearest step of 24-bit PCM, which a float holds exactly. ffmpeg
/// would cut it down to the step below.
fn nearest_24_bit(x: f32) -> f32 {
    const FULL: f64 = 8_388_608.0;
    ((f64::from(x) * FULL).round().clamp(-FULL, FULL - 1.0) / FULL) as f32
}
