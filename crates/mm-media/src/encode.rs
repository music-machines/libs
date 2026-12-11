//! Writing audio files with an ffmpeg subprocess.
//!
//! ffmpeg only ever receives raw samples we produced, on stdin. Decoding goes
//! through Symphonia, so untrusted files never reach it. Arguments are passed
//! directly, never through a shell.

use std::ffi::OsString;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use mm_core::AudioClip;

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
    if !(1..=2).contains(&channels) {
        bail!("can only write mono or stereo, not {channels} channels");
    }
    let format_args = format.args(options)?;
    // The explicit protocol stops a name like `http:...` being read as a URL.
    let mut target = OsString::from("file:");
    target.push(dest);

    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "f32le", "-ar", &clip.sample_rate.to_string()])
        .args(["-ac", &channels.to_string(), "-i", "pipe:0"])
        .args(format_args)
        .arg(target)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", ffmpeg.display()))?;
    let stdin = child.stdin.take().expect("stdin was piped");

    // Feed stdin from another thread while stderr is drained, so neither pipe
    // can fill and stall the other.
    let (fed, output) = std::thread::scope(|scope| {
        let feeder = scope.spawn(move || -> std::io::Result<()> {
            let mut w = BufWriter::new(stdin);
            for (&l, &r) in clip.l.iter().zip(&clip.r) {
                if channels == 1 {
                    w.write_all(&((l + r) * 0.5).to_le_bytes())?;
                } else {
                    w.write_all(&l.to_le_bytes())?;
                    w.write_all(&r.to_le_bytes())?;
                }
            }
            w.flush()
        });
        let output = child.wait_with_output();
        (feeder.join(), output)
    });
    let output = output?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        bail!("ffmpeg failed ({}): {}", output.status, why.trim());
    }
    fed.map_err(|_| anyhow!("writing to ffmpeg panicked"))??;
    Ok(())
}
