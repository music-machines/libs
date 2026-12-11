//! Record from an input device (or a synthetic tone) into an asset store.
//!
//! ```text
//! cargo run -p mm-engine --example record -- --list
//! cargo run -p mm-engine --example record -- --seconds 5 --out /tmp/rec
//! cargo run -p mm-engine --example record -- --device "USB Audio" --monitor
//! cargo run -p mm-engine --example record -- --tone      # no hardware needed
//! ```

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use mm_dsp::Sine;
use mm_engine::{
    list_input_devices, open_input, play_monitor, InputOptions, Recorder, RecorderConfig, StartAt,
};
use mm_media::AssetStore;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (mut device, mut seconds, mut out) = (None, 3.0f32, PathBuf::from("recordings"));
    let (mut monitor, mut tone) = (false, false);
    let mut rate: Option<u32> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--list" => {
                for d in list_input_devices() {
                    println!(
                        "{}: {}{} ({} ch, {} Hz)",
                        d.host,
                        d.name,
                        if d.is_default { " [default]" } else { "" },
                        d.channels,
                        d.sample_rate
                    );
                }
                return Ok(());
            }
            "--device" => device = args.next(),
            "--seconds" => seconds = args.next().ok_or_else(|| anyhow!("--seconds N"))?.parse()?,
            "--out" => out = args.next().ok_or_else(|| anyhow!("--out DIR"))?.into(),
            "--monitor" => monitor = true,
            "--tone" => tone = true,
            "--rate" => rate = Some(args.next().ok_or_else(|| anyhow!("--rate HZ"))?.parse()?),
            other => return Err(anyhow!("unknown argument {other}")),
        }
    }

    let store = Arc::new(AssetStore::open(out.join("assets"))?);
    let mut cfg = RecorderConfig::new(out.join("takes"));
    cfg.store = Some(store);
    cfg.monitor = monitor;

    if tone {
        record_tone(cfg, seconds)
    } else {
        record_device(cfg, device, rate, seconds, monitor)
    }
}

fn record_device(
    cfg: RecorderConfig,
    device: Option<String>,
    rate: Option<u32>,
    seconds: f32,
    monitor: bool,
) -> Result<()> {
    let opts = InputOptions {
        device,
        sample_rate: rate,
        ..Default::default()
    };
    let mut input = open_input(&opts, cfg)?;
    println!(
        "input: {} / {} ({} ch, {} Hz)",
        input.info.host, input.info.name, input.info.channels, input.info.sample_rate
    );
    let _monitor_out = match (monitor, input.recorder.take_monitor_tap()) {
        (true, Some(tap)) => Some(play_monitor(tap, None, input.info.sample_rate)?),
        _ => None,
    };

    input.recorder.start(StartAt::Now)?;
    let began = Instant::now();
    while began.elapsed().as_secs_f32() < seconds {
        std::thread::sleep(Duration::from_millis(250));
        println!("level {:.2}", input.stats.take_peak());
    }
    finish(&mut input.recorder)
}

/// The same recorder fed by a generated tone at real-time pace, standing in for
/// a device.
fn record_tone(cfg: RecorderConfig, seconds: f32) -> Result<()> {
    let rate = 48_000;
    let (mut recorder, mut input) = Recorder::new(cfg, rate, 1)?;
    let running = Arc::new(AtomicBool::new(true));
    let feeder = std::thread::spawn({
        let running = running.clone();
        move || {
            let mut osc = Sine::new(440.0, rate as f32);
            let mut block = [0.0f32; 480];
            while running.load(Ordering::Relaxed) {
                for s in &mut block {
                    *s = osc.tick() * 0.5;
                }
                input.process(&block);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    });
    recorder.start(StartAt::Now)?;
    std::thread::sleep(Duration::from_secs_f32(seconds));
    let result = finish(&mut recorder); // needs the feeder running to acknowledge the stop
    running.store(false, Ordering::Relaxed);
    feeder.join().map_err(|_| anyhow!("feeder panicked"))?;
    result
}

fn finish(recorder: &mut Recorder) -> Result<()> {
    let stats = recorder.stats();
    let take = recorder.stop()?;
    println!(
        "recorded {} frames ({:.2} s, {} ch, {} Hz) starting at timeline frame {}",
        take.frames,
        take.frames as f64 / take.sample_rate as f64,
        take.channels,
        take.sample_rate,
        take.start_frame
    );
    println!("file: {}", take.path.display());
    if let Some(id) = &take.asset {
        println!("asset: {id}");
    }
    println!(
        "dropped frames: {} ({} blocks), device errors: {}",
        take.dropped_frames,
        stats.dropped_blocks.load(Ordering::Relaxed),
        stats.device_errors.load(Ordering::Relaxed)
    );
    Ok(())
}
