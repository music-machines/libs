//! Scan for CLAP plugins, then load each one and run a second of audio through
//! it (a note for instruments, a tone for effects). No audio device is used.
//!
//! ```sh
//! cargo run -p mm-plugin --features host --example clap [folder...]
//! ```
//!
//! It is its own host process: `clap host ...` runs the host.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use mm_plugin::{
    default_search_paths, find_plugin_files, scan_files, Config, HostCommand, Plugin, PluginEvent,
    ScannedPlugin,
};

const RATE: f64 = 48_000.0;
const BLOCK: usize = 512;

fn main() -> anyhow::Result<ExitCode> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|a| a == "host") {
        return Ok(mm_plugin::host::run(args.skip(1)));
    }
    let mut dirs: Vec<PathBuf> = args.map(PathBuf::from).collect();
    if dirs.is_empty() {
        dirs = default_search_paths();
    }
    let host = HostCommand::new(std::env::current_exe()?).arg("host");
    let report = scan_files(&host, &find_plugin_files(&dirs), Duration::from_secs(20));
    println!("{} plugins in {dirs:?}", report.plugins.len());
    for (path, why) in &report.failures {
        println!("FAILED {}: {why}", path.display());
    }
    for plugin in &report.plugins {
        println!(
            "\n{} ({}) {}",
            plugin.descriptor.name,
            plugin.descriptor.id,
            plugin.path.display()
        );
        if let Err(e) = try_plugin(&host, plugin) {
            println!("  FAILED: {e:#}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn try_plugin(host: &HostCommand, found: &ScannedPlugin) -> anyhow::Result<()> {
    let config = Config::offline(RATE, BLOCK);
    let plugin = Plugin::load(host, &found.path, &found.descriptor.id, &config)?;
    let info = plugin.info();
    println!(
        "  {} in, {} out, notes: {}, latency {} frames",
        info.audio_inputs, info.audio_outputs, info.note_input, info.latency
    );
    let params = plugin.params()?;
    println!("  {} parameters", params.len());
    for p in params.iter().filter(|p| !p.hidden).take(8) {
        println!("    {} = {} [{}, {}]", p.name, p.text, p.min, p.max);
    }
    println!("  state: {} bytes", plugin.save_state()?.len());

    let processor = plugin.processor();
    if info.note_input {
        processor.push_event(
            0,
            PluginEvent::NoteOn {
                channel: 0,
                key: 60,
                velocity: 100,
            },
        );
    }
    let mut peak = 0.0f32;
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    for block in 0..(RATE as usize / BLOCK) {
        let input: Vec<f32> = (0..BLOCK)
            .map(|i| {
                let t = (block * BLOCK + i) as f64 / RATE;
                (0.25 * (std::f64::consts::TAU * 220.0 * t).sin()) as f32
            })
            .collect();
        processor.process(&input, &input, &mut l, &mut r);
        peak = l.iter().chain(&r).fold(peak, |p, s| p.max(s.abs()));
    }
    println!(
        "  one second processed: peak {peak:.3}, {:?}",
        plugin.status()
    );
    Ok(())
}
