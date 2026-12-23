//! Check installed CLAP, LV2 and VST3 plugins, with no audio device and no plugin window.
//!
//! Every plugin found is loaded, has some parameters set and read back, is
//! played for a second (a chord for instruments, a tone for effects), has its
//! state saved and restored into a second instance, and is run once more the way
//! a live audio callback would run it.
//!
//! ```sh
//! cargo run -p mm-plugin --features host --example check [--only TEXT] [folder...]
//! ```
//!
//! It is its own host process: `check host ...` runs the host. Exits 1 if any
//! plugin failed. Warnings are things worth a look that a correct plugin may
//! still do, such as staying silent or rounding a value.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use mm_plugin::{
    default_search_paths, find_plugin_files, scan_files, Config, HostCommand, ParamInfo, Plugin,
    PluginEvent, ScannedPlugin, Status,
};

const RATE: f64 = 48_000.0;
const BLOCK: usize = 512;
/// Parameters changed on each plugin.
const CHANGED: usize = 8;

fn main() -> anyhow::Result<ExitCode> {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|a| a == "host") {
        return Ok(mm_plugin::host::run(args.skip(1)));
    }
    let mut only = None;
    if args.peek().is_some_and(|a| a == "--only") {
        args.next();
        only = args.next().map(|a| a.to_string_lossy().into_owned());
    }
    let mut dirs: Vec<PathBuf> = args.map(PathBuf::from).collect();
    if dirs.is_empty() {
        dirs = default_search_paths();
    }
    let host = HostCommand::new(std::env::current_exe()?).arg("host");
    let report = scan_files(&host, &find_plugin_files(&dirs), Duration::from_secs(30));
    println!("{} plugins in {dirs:?}", report.plugins.len());
    let mut failed = report.failures.len();
    for (path, why) in &report.failures {
        println!("FAIL scan {}: {why}", path.display());
    }
    let mut warned = 0;
    let mut checked = 0;
    for plugin in &report.plugins {
        let name = format!(
            "{} {} ({})",
            plugin.descriptor.name, plugin.descriptor.version, plugin.descriptor.id
        );
        if only.as_ref().is_some_and(|only| !name.contains(only)) {
            continue;
        }
        checked += 1;
        let mut warnings = Vec::new();
        match check(&host, plugin, &mut warnings) {
            Ok(summary) => println!("ok   {name}: {summary}"),
            Err(e) => {
                failed += 1;
                println!("FAIL {name}: {e:#}");
            }
        }
        warned += usize::from(!warnings.is_empty());
        for warning in warnings {
            println!("     warning: {warning}");
        }
    }
    println!("{checked} checked, {failed} failed, {warned} with warnings");
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// What one run produced.
struct Heard {
    peak: f32,
    finite: bool,
    /// Which extra outputs made a sound, and how many MIDI messages came out.
    aux: Vec<bool>,
    midi: usize,
}

/// Play a second: a held chord into an instrument, a tone into an effect.
fn play(plugin: &Plugin, blocks: usize, pace: bool) -> Heard {
    let processor = plugin.processor();
    let notes = plugin.info().note_input;
    let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    let mut heard = Heard {
        peak: 0.0,
        finite: true,
        aux: vec![false; plugin.info().aux_outputs.len()],
        midi: 0,
    };
    let (mut aux_l, mut aux_r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
    for block in 0..blocks {
        if notes && block == 0 {
            for key in [48, 60, 67] {
                processor.push_event(
                    0,
                    PluginEvent::NoteOn {
                        channel: 0,
                        key,
                        velocity: 100,
                    },
                );
            }
        }
        if notes && block == blocks / 2 {
            processor.push_event(0, PluginEvent::AllNotesOff);
        }
        let input: Vec<f32> = (0..BLOCK)
            .map(|i| {
                let t = (block * BLOCK + i) as f64 / RATE;
                (0.25 * (std::f64::consts::TAU * 220.0 * t).sin()) as f32
            })
            .collect();
        processor.process(&input, &input, &mut l, &mut r);
        for &s in l.iter().chain(&r) {
            heard.finite &= s.is_finite();
            heard.peak = heard.peak.max(s.abs());
        }
        for (port, sounded) in heard.aux.iter_mut().enumerate() {
            processor.read_output(port, &mut aux_l, &mut aux_r);
            for &s in aux_l.iter().chain(&aux_r) {
                heard.finite &= s.is_finite();
                *sounded |= s != 0.0;
            }
        }
        processor.take_midi(|_, _| heard.midi += 1);
        if pace {
            std::thread::sleep(Duration::from_secs_f64(BLOCK as f64 / RATE));
        }
    }
    heard
}

/// Parameters a host may reasonably set.
fn settable(params: &[ParamInfo]) -> impl Iterator<Item = &ParamInfo> {
    params
        .iter()
        .filter(|p| p.automatable && !p.hidden && !p.readonly && p.max > p.min)
        .filter(|p| !p.name.to_ascii_lowercase().contains("bypass") && p.name != "-")
}

fn target(p: &ParamInfo) -> f64 {
    let span = p.max - p.min;
    let mut value = p.min + 0.3 * span;
    if p.stepped {
        value = value.round().clamp(p.min, p.max);
    }
    if (value - p.value).abs() < 0.05 * span {
        value = if p.stepped { p.max } else { p.min + 0.6 * span };
    }
    value
}

fn close(p: &ParamInfo, a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-3 * (p.max - p.min).max(1e-9)
}

/// Names of the settable parameters whose values differ.
fn differences(expected: &[ParamInfo], got: &[ParamInfo]) -> Vec<String> {
    settable(expected)
        .filter_map(|p| {
            let other = got.iter().find(|q| q.id == p.id)?;
            (!close(p, p.value, other.value))
                .then(|| format!("{} ({} -> {})", p.name, p.value, other.value))
        })
        .collect()
}

fn few(list: &[String]) -> String {
    let shown = list.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
    match list.len() {
        0..=4 => shown,
        n => format!("{shown} and {} more", n - 4),
    }
}

fn check(
    host: &HostCommand,
    found: &ScannedPlugin,
    warnings: &mut Vec<String>,
) -> anyhow::Result<String> {
    let load = |config: &Config| Plugin::load(host, &found.path, &found.descriptor.id, config);
    let running = |plugin: &Plugin, what: &str| {
        anyhow::ensure!(
            plugin.status() == Status::Running,
            "{what}: the host is {:?}",
            plugin.status()
        );
        Ok(())
    };
    let offline = Config::offline(RATE, BLOCK);
    let plugin = load(&offline)?;
    let params = plugin.params()?;

    let changed: Vec<(ParamInfo, f64)> = settable(&params)
        .take(CHANGED)
        .map(|p| (p.clone(), target(p)))
        .collect();
    for (p, value) in &changed {
        plugin.set_param(p.id, *value)?;
    }
    running(&plugin, "setting parameters")?;
    let heard = play(&plugin, RATE as usize / BLOCK, false);
    running(&plugin, "processing")?;
    anyhow::ensure!(heard.finite, "output is not finite");
    let sounding = heard.aux.iter().filter(|s| **s).count();
    let note_output = plugin.info().note_output;
    let mut extras = String::new();
    if !heard.aux.is_empty() {
        extras += &format!(", {sounding} of {} extra outputs sound", heard.aux.len());
    }
    if note_output {
        extras += &format!(", {} MIDI out", heard.midi);
    }
    // A note effect has no audio to be silent.
    if heard.peak == 0.0 && sounding == 0 && plugin.info().audio_outputs > 0 {
        warnings.push("silent".into());
    } else if heard.peak > 8.0 {
        warnings.push(format!("peak {:.1}", heard.peak));
    }

    let after = plugin.params()?;
    let lost: Vec<String> = changed
        .iter()
        .filter_map(|(p, value)| {
            let got = after.iter().find(|q| q.id == p.id)?.value;
            (!close(p, *value, got)).then(|| format!("{} (set {value}, reads {got})", p.name))
        })
        .collect();
    if !lost.is_empty() {
        warnings.push(format!("values not kept: {}", few(&lost)));
    }

    // Restore into a second instance, as opening a project does.
    let state = plugin.save_state()?;
    let second = load(&offline)?;
    if plugin.info().has_state {
        second.load_state(&state)?;
        second.settle()?;
        play(&second, 4, false);
        running(&second, "after restoring state")?;
        let differ = differences(&after, &second.params()?);
        if !differ.is_empty() {
            warnings.push(format!("restored state differs: {}", few(&differ)));
        }
    } else {
        warnings.push("no saved state".into());
    }
    let latency = plugin.latency();
    drop(plugin);
    drop(second);

    // As a live callback would: never waiting, one block behind.
    let live = load(&Config::realtime(RATE, BLOCK))?;
    play(&live, 40, true);
    running(&live, "realtime processing")?;
    let late = live.processor().late_blocks();
    if late > 4 {
        warnings.push(format!("{late} of 40 realtime blocks late"));
    }

    let info = live.info();
    Ok(format!(
        "{}>{}{}, {} params, state {} B, peak {:.3}, latency {latency}{extras}",
        info.audio_inputs,
        info.audio_outputs,
        if info.note_input { " notes" } else { "" },
        params.len(),
        state.len(),
        heard.peak,
    ))
}
