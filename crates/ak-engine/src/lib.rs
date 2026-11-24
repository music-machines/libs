//! Audio device abstraction and the real-time callback.
//!
//! Rules for anything running inside the callback: no allocation, no locks,
//! no syscalls. Cross-thread state goes through atomics.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Result};
use cadence_dsp::Sine;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Counters the audio thread updates and other threads read.
#[derive(Default)]
pub struct Stats {
    pub callbacks: AtomicU64,
    pub frames: AtomicU64,
    /// Largest callback buffer seen, in frames.
    pub max_buffer: AtomicU64,
    /// Worst callback processing time, in nanoseconds.
    pub max_cb_ns: AtomicU64,
    /// Callbacks whose processing time exceeded the buffer period (a guaranteed glitch).
    pub overruns: AtomicU64,
    /// Callbacks that used more than 50% of the buffer period (dangerously close).
    pub near_misses: AtomicU64,
    /// Sum of callback times, for averaging.
    pub total_cb_ns: AtomicU64,
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    /// Host name, e.g. "Alsa" or "Jack". `None` = platform default.
    pub host: Option<String>,
    /// Requested buffer size in frames. `None` = device default.
    pub buffer_frames: Option<u32>,
    /// Synthetic DSP load as a fraction of the buffer period (0.0..), for stress testing.
    pub load: f32,
    pub freq: f32,
    pub gain: f32,
}

impl Config {
    pub fn new() -> Self {
        Self {
            host: None,
            buffer_frames: None,
            load: 0.0,
            freq: 440.0,
            gain: 0.1,
        }
    }
}

pub struct DeviceInfo {
    pub host: String,
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub buffer_frames: Option<u32>,
}

pub struct TonePlayer {
    _stream: cpal::Stream,
    pub info: DeviceInfo,
    pub stats: Arc<Stats>,
}

/// List available hosts and their output devices.
pub fn list_devices() -> Vec<String> {
    let mut out = Vec::new();
    for id in cpal::available_hosts() {
        match cpal::host_from_id(id) {
            Ok(host) => match host.output_devices() {
                Ok(devs) => {
                    for d in devs {
                        out.push(format!("{:?}: {}", id, d.name().unwrap_or_default()));
                    }
                }
                Err(e) => out.push(format!("{:?}: <error: {e}>", id)),
            },
            Err(e) => out.push(format!("{:?}: <unavailable: {e}>", id)),
        }
    }
    out
}

fn pick_host(name: Option<&str>) -> Result<cpal::Host> {
    match name {
        None => Ok(cpal::default_host()),
        Some(n) => {
            let id = cpal::available_hosts()
                .into_iter()
                .find(|id| format!("{id:?}").eq_ignore_ascii_case(n))
                .ok_or_else(|| anyhow!("host '{n}' not available"))?;
            Ok(cpal::host_from_id(id)?)
        }
    }
}

/// Burn CPU for roughly `ns` nanoseconds. Allocation-free, so safe in the callback.
#[inline]
fn spin_ns(ns: u64) {
    let start = Instant::now();
    while (start.elapsed().as_nanos() as u64) < ns {
        std::hint::spin_loop();
    }
}

/// The audio-thread state and per-callback work. Kept separate from the device
/// so it can be driven directly by tests (including allocation checks).
pub struct Processor {
    osc: Sine,
    gain: f32,
    load: f32,
    channels: usize,
    sample_rate: u32,
    stats: Arc<Stats>,
}

impl Processor {
    pub fn new(cfg: &Config, sample_rate: u32, channels: u16, stats: Arc<Stats>) -> Self {
        Self {
            osc: Sine::new(cfg.freq, sample_rate as f32),
            gain: cfg.gain,
            load: cfg.load,
            channels: channels as usize,
            sample_rate,
            stats,
        }
    }

    /// Fill one interleaved output buffer. Must not allocate, lock, or block.
    pub fn process(&mut self, data: &mut [f32]) {
        let t0 = Instant::now();
        let frames = (data.len() / self.channels) as u64;
        let period_ns = frames * 1_000_000_000 / self.sample_rate as u64;

        for frame in data.chunks_mut(self.channels) {
            frame.fill(self.osc.tick() * self.gain);
        }
        if self.load > 0.0 {
            spin_ns((period_ns as f32 * self.load) as u64);
        }

        let dt = t0.elapsed().as_nanos() as u64;
        let s = &self.stats;
        s.callbacks.fetch_add(1, Ordering::Relaxed);
        s.frames.fetch_add(frames, Ordering::Relaxed);
        s.max_buffer.fetch_max(frames, Ordering::Relaxed);
        s.max_cb_ns.fetch_max(dt, Ordering::Relaxed);
        s.total_cb_ns.fetch_add(dt, Ordering::Relaxed);
        if dt > period_ns {
            s.overruns.fetch_add(1, Ordering::Relaxed);
        } else if dt * 2 > period_ns {
            s.near_misses.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Open the output device and play a sine tone.
pub fn play_tone(cfg: &Config) -> Result<TonePlayer> {
    let host = pick_host(cfg.host.as_deref())?;
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow!("no default output device on {:?}", host.id()))?;
    let supported = device.default_output_config()?;
    if supported.sample_format() != cpal::SampleFormat::F32 {
        return Err(anyhow!(
            "only f32 output supported for now, got {:?}",
            supported.sample_format()
        ));
    }
    let sample_rate = supported.sample_rate().0;
    let channels = supported.channels();

    let mut stream_cfg: cpal::StreamConfig = supported.clone().into();
    if let Some(n) = cfg.buffer_frames {
        stream_cfg.buffer_size = cpal::BufferSize::Fixed(n);
    }

    let stats = Arc::new(Stats::default());
    let mut proc = Processor::new(cfg, sample_rate, channels, stats.clone());

    let stream = device.build_output_stream(
        &stream_cfg,
        move |data: &mut [f32], _| proc.process(data),
        |err| eprintln!("audio stream error: {err}"),
        None,
    )?;
    stream.play()?;

    Ok(TonePlayer {
        _stream: stream,
        info: DeviceInfo {
            host: format!("{:?}", host.id()),
            name: device.name().unwrap_or_default(),
            sample_rate,
            channels,
            buffer_frames: cfg.buffer_frames,
        },
        stats,
    })
}
