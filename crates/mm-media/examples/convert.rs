//! Convert an audio file to another format and sample rate.
//!
//! ```text
//! cargo run -p mm-media --example convert -- in.mp3 out.flac 48000
//! ```
//!
//! The output format follows the extension: wav, flac, mp3 or ogg. Needs
//! `ffmpeg` on the PATH to write the result.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use mm_core::Peaks;
use mm_media::{encode, load_limited, resample, Format};

/// Whole files are held in memory, so cap what we accept (about an hour at 48 kHz).
const MAX_FRAMES: u64 = 48_000 * 60 * 60;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output, rate] = args.as_slice() else {
        bail!("usage: convert <input> <output.wav|flac|mp3|ogg> <sample-rate>");
    };
    let output = PathBuf::from(output);
    let format = format_for(&output)?;
    let rate: u32 = rate.parse().context("the sample rate must be a number")?;
    if rate == 0 {
        bail!("the sample rate must be above zero");
    }

    let decoded = load_limited(input, MAX_FRAMES)?;
    let clip = &decoded.clip;
    // A single bucket over the whole file gives its lowest and highest sample.
    let peak = [&clip.l, &clip.r]
        .into_iter()
        .flat_map(|channel| Peaks::build(channel).query(0, channel.len(), 1))
        .fold(0.0f32, |peak, m| peak.max(m.max).max(-m.min));
    println!(
        "{input}: {} Hz, {} channel(s), {:.2} s, peak {peak:.3}",
        clip.sample_rate,
        decoded.channels,
        clip.seconds()
    );

    let converted = resample(clip, rate)?;
    // Mono stays mono. Anything wider was already reduced to stereo.
    let channels = if decoded.channels == 1 { 1 } else { 2 };
    encode(&converted, channels, format, &output, Path::new("ffmpeg"))?;
    println!(
        "{}: {rate} Hz, {} frames",
        output.display(),
        converted.frames()
    );
    Ok(())
}

fn format_for(path: &Path) -> Result<Format> {
    let extension = path.extension().and_then(|e| e.to_str());
    [
        Format::Wav,
        Format::Flac,
        Format::Mp3,
        Format::Ogg,
        Format::Opus,
    ]
    .into_iter()
    .find(|f| extension.is_some_and(|e| e.eq_ignore_ascii_case(f.extension())))
    .context("the output must end in .wav, .flac, .mp3, .ogg or .opus")
}
