//! Audio device abstraction and the real-time callback.
//!
//! Rules for anything running inside the callback: no allocation, no locks,
//! no syscalls. Cross-thread state goes through atomics.

pub mod backend;
pub mod devices;
mod feed;
mod hardware;
pub mod input;
pub mod latency;
pub mod live;
pub mod rates;
pub mod record;
pub mod settings;
mod tape;

pub use backend::{open_with_settings, Backend, MakeGraph, Mock, System};
pub use devices::{system_devices, AudioDevice, AudioDevices};
pub use feed::{MonitorFeed, ReturnFeed};
pub use hardware::{HardwareOuts, MAX_OUTPUTS, MAX_SEND_BLOCK};
pub use input::{
    list_input_devices, open_input, play_monitor, play_monitor_on, InputDeviceInfo, InputOptions,
    MonitorOutput, RecordingInput,
};
pub use rates::{common_rates, input_sample_rates, output_sample_rates, SampleRateRange};
pub use record::{
    InputProcessor, InputStats, MonitorSource, MonitorTap, RecordChannels, Recorder,
    RecorderConfig, StartAt, Take, MAX_CHANNELS,
};
pub use settings::{
    choose_input, choose_output, settings_path, AudioActual, AudioSettings, AudioState, Choice,
};
pub use tape::{MAX_SHUTTLE, MAX_SPEED, MAX_TRIM, MIN_SPEED};

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use mm_dsp::Sine;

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
    /// The device has gone, and the stream with it.
    pub lost: AtomicBool,
    /// Errors the stream has reported.
    pub errors: AtomicU64,
}

impl Stats {
    /// Record one callback. Atomics only, so this is real-time safe.
    pub fn record(&self, frames: u64, dt_ns: u64, period_ns: u64) {
        self.callbacks.fetch_add(1, Ordering::Relaxed);
        self.frames.fetch_add(frames, Ordering::Relaxed);
        self.max_buffer.fetch_max(frames, Ordering::Relaxed);
        self.max_cb_ns.fetch_max(dt_ns, Ordering::Relaxed);
        self.total_cb_ns.fetch_add(dt_ns, Ordering::Relaxed);
        if dt_ns > period_ns {
            self.overruns.fetch_add(1, Ordering::Relaxed);
        } else if dt_ns * 2 > period_ns {
            self.near_misses.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    /// Host name, e.g. "Alsa" or "Jack". `None` = platform default.
    pub host: Option<String>,
    /// Output device name, as [`system_devices`] lists it. `None` = the
    /// host's default.
    pub device: Option<String>,
    /// Requested buffer size in frames. `None` = device default.
    pub buffer_frames: Option<u32>,
    /// Requested sample rate. `None` = the device default. Fails if the device
    /// cannot run at it; see [`output_sample_rates`].
    pub sample_rate: Option<u32>,
    /// Output channels wanted, for sends to hardware: a device whose usual
    /// configuration has fewer is opened with more if it can. 0 for as usual.
    pub min_channels: u16,
    /// Synthetic DSP load as a fraction of the buffer period (0.0..), for stress testing.
    pub load: f32,
    /// For `play_graph`: leave the transport paused until told to play.
    pub start_paused: bool,
    pub freq: f32,
    pub gain: f32,
}

impl Config {
    pub fn new() -> Self {
        Self {
            host: None,
            device: None,
            buffer_frames: None,
            sample_rate: None,
            min_channels: 0,
            load: 0.0,
            start_paused: false,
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

pub(crate) fn pick_host(name: Option<&str>) -> Result<cpal::Host> {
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
        self.stats.record(frames, dt, period_ns);
    }
}

struct Output {
    host_id: String,
    device: cpal::Device,
    stream_cfg: cpal::StreamConfig,
    sample_rate: u32,
    channels: u16,
}

pub(crate) fn find_output_device(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device> {
    match name {
        None => host
            .default_output_device()
            .ok_or_else(|| anyhow!("no default output device on {:?}", host.id())),
        Some(want) => host
            .output_devices()?
            .find(|d| d.name().is_ok_and(|n| n == want))
            .ok_or_else(|| anyhow!("output device '{want}' not found on {:?}", host.id())),
    }
}

fn open_output(cfg: &Config) -> Result<Output> {
    let host = pick_host(cfg.host.as_deref())?;
    let device = find_output_device(&host, cfg.device.as_deref())?;
    let mut supported = device.default_output_config()?;
    if let Some(rate) = cfg.sample_rate.filter(|&r| r != supported.sample_rate().0) {
        let ranges = rates::output_ranges(&device)?;
        let i = rates::pick_range(&ranges, supported.channels(), rate)
            .ok_or_else(|| rates::no_such_rate("output device", rate, &ranges))?;
        let want = ranges[i];
        supported = device
            .supported_output_configs()?
            .filter(|c| c.sample_format() == cpal::SampleFormat::F32)
            .find(|c| {
                c.channels() == want.channels
                    && c.min_sample_rate().0 <= rate
                    && rate <= c.max_sample_rate().0
            })
            .ok_or_else(|| rates::no_such_rate("output device", rate, &ranges))?
            .with_sample_rate(cpal::SampleRate(rate));
    }
    if cfg.min_channels > supported.channels() {
        // The fewest channels that are enough, at the same rate. Without such
        // a configuration the sends past the device's channels are not heard.
        let rate = supported.sample_rate();
        let more = device
            .supported_output_configs()?
            .filter(|c| {
                c.sample_format() == cpal::SampleFormat::F32
                    && c.channels() >= cfg.min_channels
                    && usize::from(c.channels()) <= hardware::MAX_OUTPUTS
                    && c.min_sample_rate() <= rate
                    && rate <= c.max_sample_rate()
            })
            .min_by_key(|c| c.channels());
        if let Some(more) = more {
            supported = more.with_sample_rate(rate);
        }
    }
    if supported.sample_format() != cpal::SampleFormat::F32 {
        return Err(anyhow!(
            "only f32 output supported for now, got {:?}",
            supported.sample_format()
        ));
    }
    let sample_rate = supported.sample_rate().0;
    let channels = supported.channels();
    let mut stream_cfg: cpal::StreamConfig = supported.into();
    if let Some(n) = cfg.buffer_frames {
        stream_cfg.buffer_size = cpal::BufferSize::Fixed(n);
    }
    Ok(Output {
        host_id: format!("{:?}", host.id()),
        device,
        stream_cfg,
        sample_rate,
        channels,
    })
}

impl Output {
    fn info(&self, cfg: &Config) -> DeviceInfo {
        DeviceInfo {
            host: self.host_id.clone(),
            name: self.device.name().unwrap_or_default(),
            sample_rate: self.sample_rate,
            channels: self.channels,
            buffer_frames: cfg.buffer_frames,
        }
    }
}

/// Open the output device and play a sine tone.
pub fn play_tone(cfg: &Config) -> Result<TonePlayer> {
    let out = open_output(cfg)?;
    let stats = Arc::new(Stats::default());
    let mut proc = Processor::new(cfg, out.sample_rate, out.channels, stats.clone());
    let stream = out.device.build_output_stream(
        &out.stream_cfg,
        move |data: &mut [f32], _| proc.process(data),
        |err| eprintln!("audio stream error: {err}"),
        None,
    )?;
    stream.play()?;
    Ok(TonePlayer {
        _stream: stream,
        info: out.info(cfg),
        stats,
    })
}

/// A live stream running a render graph that can be replaced while playing.
pub struct LivePlayer {
    /// `None` for a mock device, which a test drives.
    _stream: Option<cpal::Stream>,
    pub info: DeviceInfo,
    pub stats: Arc<Stats>,
    pub transport: Arc<live::Transport>,
    pub graph: live::GraphHandle,
}

/// Errors after which a stream is given up for lost: an unplugged device can
/// report something else than that it is gone, over and over.
pub(crate) const LOST_AFTER: u64 = 100;

impl LivePlayer {
    /// Whether the device has gone. Open another one.
    pub fn lost(&self) -> bool {
        self.stats.lost.load(Ordering::Relaxed)
            || self.stats.errors.load(Ordering::Relaxed) >= LOST_AFTER
    }
}

/// Open the output device and run the graph returned by `make(sample_rate)`
/// (it gets the device's rate so media can be resampled to match).
/// Later graphs are installed with `LivePlayer::graph.publish`.
pub fn play_graph(
    cfg: &Config,
    make: impl FnOnce(u32) -> Result<mm_graph::Compiled>,
) -> Result<LivePlayer> {
    let out = open_output(cfg)?;
    let stats = Arc::new(Stats::default());
    let (mut player, mut handle, transport) =
        live::channel(out.sample_rate, out.channels, stats.clone());
    handle.publish(make(out.sample_rate)?);
    if !cfg.start_paused {
        transport.play();
    }
    let errors = stats.clone();
    let stream = out.device.build_output_stream(
        &out.stream_cfg,
        move |data: &mut [f32], _| player.process(data),
        move |err| {
            if matches!(err, cpal::StreamError::DeviceNotAvailable) {
                errors.lost.store(true, Ordering::Relaxed);
            }
            if errors.errors.fetch_add(1, Ordering::Relaxed) == 0 {
                eprintln!("audio stream error: {err}");
            }
        },
        None,
    )?;
    stream.play()?;
    Ok(LivePlayer {
        _stream: Some(stream),
        info: out.info(cfg),
        stats,
        transport,
        graph: handle,
    })
}

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
