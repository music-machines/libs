//! Writing audio files with an ffmpeg subprocess.
//!
//! ffmpeg only ever receives raw samples we produced, on stdin. Decoding goes
//! through Symphonia, so untrusted files never reach it. Arguments are passed
//! directly, never through a shell.

use std::ffi::OsString;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use ak_core::AudioClip;
use anyhow::{anyhow, bail, Context, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// 24-bit PCM.
    Wav,
    /// 24-bit.
    Flac,
    /// LAME VBR, quality 2.
    Mp3,
    /// Vorbis, quality 5.
    Ogg,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Wav => "wav",
            Format::Flac => "flac",
            Format::Mp3 => "mp3",
            Format::Ogg => "ogg",
        }
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Format::Wav => &["-c:a", "pcm_s24le", "-f", "wav"],
            Format::Flac => &["-c:a", "flac", "-sample_fmt", "s32", "-f", "flac"],
            Format::Mp3 => &["-c:a", "libmp3lame", "-q:a", "2", "-f", "mp3"],
            Format::Ogg => &["-c:a", "libvorbis", "-q:a", "5", "-f", "ogg"],
        }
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
    if !(1..=2).contains(&channels) {
        bail!("can only write mono or stereo, not {channels} channels");
    }
    // The explicit protocol stops a name like `http:...` being read as a URL.
    let mut target = OsString::from("file:");
    target.push(dest);

    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-f", "f32le", "-ar", &clip.sample_rate.to_string()])
        .args(["-ac", &channels.to_string(), "-i", "pipe:0"])
        .args(format.args())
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
