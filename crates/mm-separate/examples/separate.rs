//! Split a song into stems (vocals, drums, bass, other) with an HTDemucs ONNX model.
//!
//! ```text
//! cargo run --release -p mm-separate --features ort --example separate -- song.mp3 out/
//! ```
//!
//! Writes `out/<name>.wav` per stem (32-bit float, 44.1 kHz stereo) and prints timing and a
//! sanity report (energy per stem and how closely the stems add back up to the mix).
//!
//! Options (after the two paths):
//!
//! - `--model PATH`   ONNX graph; default `$MM_SEPARATE_MODEL` or `~/.cache/mm-separate/htdemucs_fp32.onnx`
//! - `--seconds N`    only process the first N seconds
//! - `--overlap F`    chunk overlap, default 0.25
//! - `--threads N`    ONNX Runtime threads, default: all cores
//!
//! Get the model once (about 170 MB, not stored in this repository):
//!
//! ```text
//! mkdir -p ~/.cache/mm-separate && curl -L -o ~/.cache/mm-separate/htdemucs_fp32.onnx \
//!   https://huggingface.co/Ryan5453/unblend/resolve/main/htdemucs_fp32.onnx
//! ```

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use mm_core::AudioClip;
use mm_separate::{separate, CancelToken, Options, OrtSeparator, Separator};

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut flag = |name: &str| -> Option<String> {
        let i = args.iter().position(|a| a == name)?;
        args.remove(i);
        (i < args.len()).then(|| args.remove(i))
    };
    let model = flag("--model")
        .map(PathBuf::from)
        .unwrap_or_else(default_model);
    let seconds: Option<f64> = flag("--seconds").map(|s| s.parse()).transpose()?;
    let overlap: f32 = flag("--overlap")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(0.25);
    let threads: usize = flag("--threads")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(0);
    let [input, out_dir] = args.as_slice() else {
        bail!("usage: separate <audio file> <output dir> [--model PATH] [--seconds N] [--overlap F] [--threads N]");
    };
    if !model.exists() {
        bail!(
            "model not found at {}\nfetch it with:\n  mkdir -p {} && curl -L -o {} https://huggingface.co/Ryan5453/unblend/resolve/main/htdemucs_fp32.onnx",
            model.display(),
            model.parent().unwrap_or(Path::new(".")).display(),
            model.display()
        );
    }

    let t0 = Instant::now();
    let mut sep = OrtSeparator::load(&model, threads)?;
    let info = sep.info().clone();
    eprintln!(
        "model loaded in {:.1}s: stems {:?}",
        t0.elapsed().as_secs_f64(),
        info.stems
    );

    let mut clip = mm_media::load(input).with_context(|| format!("reading {input}"))?;
    if clip.sample_rate != info.sample_rate {
        clip = mm_media::resample(&clip, info.sample_rate)?;
    }
    if let Some(s) = seconds {
        let n = ((s * info.sample_rate as f64) as usize).min(clip.frames());
        clip.l.truncate(n);
        clip.r.truncate(n);
    }
    let audio_s = clip.seconds();
    eprintln!("input: {audio_s:.1}s at {} Hz", clip.sample_rate);

    let mut last = -1.0f32;
    let start = Instant::now();
    let stems = separate(
        &mut sep,
        &clip,
        &Options { overlap },
        &CancelToken::new(),
        &mut |p| {
            if p - last >= 0.1 || p >= 1.0 {
                last = p;
                eprintln!(
                    "  {:>3.0}%  {:.1}s",
                    p * 100.0,
                    start.elapsed().as_secs_f64()
                );
            }
        },
    )?;
    let wall = start.elapsed().as_secs_f64();

    std::fs::create_dir_all(out_dir)?;
    for (name, s) in info.stems.iter().zip(&stems) {
        write_wav(&Path::new(out_dir).join(format!("{name}.wav")), s)?;
    }

    println!("wall time: {wall:.1}s for {audio_s:.1}s of audio, real-time factor {:.2}x (lower is faster)", wall / audio_s);
    println!("mix rms: {:.4}", rms2(&clip.l, &clip.r));
    for (name, s) in info.stems.iter().zip(&stems) {
        println!("  {name:<7} rms {:.4}", rms2(&s.l, &s.r));
    }
    let (mut err, mut sig) = (0.0f64, 0.0f64);
    for i in 0..clip.frames() {
        let sl: f32 = stems.iter().map(|s| s.l[i]).sum();
        let sr: f32 = stems.iter().map(|s| s.r[i]).sum();
        err += ((sl - clip.l[i]) as f64).powi(2) + ((sr - clip.r[i]) as f64).powi(2);
        sig += (clip.l[i] as f64).powi(2) + (clip.r[i] as f64).powi(2);
    }
    println!(
        "sum-of-stems vs mix: error {:.1} dB below the mix ({:.2}% rms)",
        10.0 * (err / sig.max(1e-30)).log10(),
        100.0 * (err / sig.max(1e-30)).sqrt()
    );
    println!("wrote {} stems to {out_dir}", stems.len());
    Ok(())
}

fn default_model() -> PathBuf {
    if let Some(p) = std::env::var_os("MM_SEPARATE_MODEL") {
        return p.into();
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".cache/mm-separate/htdemucs_fp32.onnx")
}

fn rms2(l: &[f32], r: &[f32]) -> f64 {
    let sum: f64 = l.iter().chain(r).map(|v| (*v as f64).powi(2)).sum();
    (sum / (l.len() + r.len()).max(1) as f64).sqrt()
}

fn write_wav(path: &Path, clip: &AudioClip) -> Result<()> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: clip.sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    for (l, r) in clip.l.iter().zip(&clip.r) {
        w.write_sample(*l)?;
        w.write_sample(*r)?;
    }
    w.finalize()?;
    Ok(())
}
