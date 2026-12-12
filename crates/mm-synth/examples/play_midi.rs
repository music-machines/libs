//! Render a Standard MIDI File to a WAV file with the built-in synth. No audio
//! device is used.
//!
//! ```text
//! cargo run -p mm-synth --example play_midi -- crates/mm-synth/examples/demo.mid out.wav
//! ```
//!
//! Arguments: `<input.mid> <output.wav> [--rate HZ] [--wave saw|square|triangle|sine]`.

use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use mm_graph::GraphBuilder;
use mm_midi::{offline, MidiNode, Smf};
use mm_synth::{Synth, SynthParams, Waveform};

/// Longest render, to keep a hostile file from asking for unlimited memory.
const MAX_SECONDS: u64 = 30 * 60;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (mut paths, mut rate, mut wave) = (Vec::new(), 48_000u32, None);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--rate" => rate = args.next().context("--rate HZ")?.parse()?,
            "--wave" => {
                wave = Some(match args.next().context("--wave NAME")?.as_str() {
                    "saw" => Waveform::Saw,
                    "square" => Waveform::Square,
                    "triangle" => Waveform::Triangle,
                    "sine" => Waveform::Sine,
                    other => bail!("unknown waveform {other}"),
                })
            }
            _ => paths.push(PathBuf::from(a)),
        }
    }
    let [input, output] = <[PathBuf; 2]>::try_from(paths).map_err(|_| {
        anyhow!("usage: play_midi <input.mid> <output.wav> [--rate HZ] [--wave NAME]")
    })?;
    if !(8_000..=192_000).contains(&rate) {
        bail!("--rate must be 8000 to 192000");
    }

    let bytes = std::fs::read(&input).with_context(|| format!("reading {}", input.display()))?;
    let smf = Smf::parse(&bytes)?;
    let events = smf.clip.schedule(&smf.tempo, rate, 0);
    // Leave two seconds for the last notes to ring out.
    let end = smf.tempo.tick_to_frame(smf.clip.length_ticks, rate) + 2 * rate as u64;
    if end > MAX_SECONDS * rate as u64 {
        bail!("the piece is longer than {MAX_SECONDS} seconds");
    }

    let mut params = SynthParams::default();
    if let Some(w) = wave {
        params.osc1 = w;
        params.osc2 = w;
    }
    let mut graph = GraphBuilder::new();
    let synth = graph.add(MidiNode::new(Synth::new(params, rate), events));
    let mut graph = graph.compile(synth, 512)?;
    let audio = offline::render(&mut graph, rate, 0, end as usize, 512)?;

    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&output, spec)
        .with_context(|| format!("creating {}", output.display()))?;
    let mut peak = 0.0f32;
    for (&l, &r) in audio.l.iter().zip(&audio.r) {
        peak = peak.max(l.abs()).max(r.abs());
        writer.write_sample(l)?;
        writer.write_sample(r)?;
    }
    writer.finalize()?;
    println!(
        "{}: {:.2} s, {rate} Hz stereo, {} MIDI events, peak {peak:.2}",
        output.display(),
        end as f64 / rate as f64,
        smf.clip.events().len()
    );
    if peak > 1.0 {
        println!("note: the peak is above full scale; lower the level before converting to integer formats");
    }
    Ok(())
}
