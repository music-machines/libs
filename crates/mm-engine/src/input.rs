//! Input devices: enumeration, selection and an input stream feeding a
//! [`Recorder`].

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::record::{InputStats, MonitorTap, Recorder, RecorderConfig};
use crate::{pick_host, DeviceInfo};

/// An input device as reported by a host.
#[derive(Clone, Debug)]
pub struct InputDeviceInfo {
    pub host: String,
    pub name: String,
    pub is_default: bool,
    /// Channels of the device's default input configuration.
    pub channels: u16,
    pub sample_rate: u32,
}

/// Every input device on every available host. Devices that cannot report a
/// default configuration are skipped.
pub fn list_input_devices() -> Vec<InputDeviceInfo> {
    let mut out = Vec::new();
    for id in cpal::available_hosts() {
        let Ok(host) = cpal::host_from_id(id) else {
            continue;
        };
        let default = host.default_input_device().and_then(|d| d.name().ok());
        let Ok(devices) = host.input_devices() else {
            continue;
        };
        for d in devices {
            let (Ok(name), Ok(cfg)) = (d.name(), d.default_input_config()) else {
                continue;
            };
            out.push(InputDeviceInfo {
                host: format!("{id:?}"),
                is_default: default.as_deref() == Some(name.as_str()),
                name,
                channels: cfg.channels(),
                sample_rate: cfg.sample_rate().0,
            });
        }
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct InputOptions {
    /// Host name, e.g. "Alsa" or "Jack". `None` = platform default.
    pub host: Option<String>,
    /// Device name as listed by [`list_input_devices`]. `None` = host default.
    pub device: Option<String>,
    /// Requested buffer size in frames. `None` = device default.
    pub buffer_frames: Option<u32>,
    /// Requested sample rate. `None` = the device default. Fails if the device
    /// cannot run at it; see [`crate::input_sample_rates`].
    pub sample_rate: Option<u32>,
}

/// An open input stream and the recorder it feeds. The stream runs, and meters
/// and monitors, from [`open_input`] until this is dropped; takes are only
/// written between `recorder.start` and `recorder.stop`.
pub struct RecordingInput {
    _stream: cpal::Stream,
    pub info: DeviceInfo,
    pub recorder: Recorder,
    pub stats: Arc<InputStats>,
    gone: Arc<AtomicBool>,
}

impl RecordingInput {
    /// Whether the device has gone, or errors without end. Open another one.
    pub fn lost(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
            || self.stats.device_errors.load(Ordering::Relaxed) >= crate::LOST_AFTER
    }
}

pub(crate) fn find_input_device(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device> {
    match name {
        None => host
            .default_input_device()
            .ok_or_else(|| anyhow!("no default input device on {:?}", host.id())),
        Some(want) => host
            .input_devices()?
            .find(|d| {
                d.name()
                    .is_ok_and(|n| n == want || n.eq_ignore_ascii_case(want))
            })
            .ok_or_else(|| anyhow!("input device '{want}' not found on {:?}", host.id())),
    }
}

/// Open an input device and attach a recorder to it.
pub fn open_input(opts: &InputOptions, cfg: RecorderConfig) -> Result<RecordingInput> {
    let host = pick_host(opts.host.as_deref())?;
    let device = find_input_device(&host, opts.device.as_deref())?;
    let mut supported = device.default_input_config()?;
    if let Some(rate) = opts.sample_rate.filter(|&r| r != supported.sample_rate().0) {
        let ranges = crate::rates::input_ranges(&device)?;
        let i = crate::rates::pick_range(&ranges, supported.channels(), rate)
            .ok_or_else(|| crate::rates::no_such_rate("input device", rate, &ranges))?;
        let want = ranges[i];
        supported = device
            .supported_input_configs()?
            .filter(|c| c.sample_format() == cpal::SampleFormat::F32)
            .find(|c| {
                c.channels() == want.channels
                    && c.min_sample_rate().0 <= rate
                    && rate <= c.max_sample_rate().0
            })
            .ok_or_else(|| crate::rates::no_such_rate("input device", rate, &ranges))?
            .with_sample_rate(cpal::SampleRate(rate));
    }
    if supported.sample_format() != cpal::SampleFormat::F32 {
        return Err(anyhow!(
            "only f32 input supported for now, got {:?}",
            supported.sample_format()
        ));
    }
    let sample_rate = supported.sample_rate().0;
    let channels = supported.channels();
    let mut stream_cfg: cpal::StreamConfig = supported.into();
    if let Some(n) = opts.buffer_frames {
        stream_cfg.buffer_size = cpal::BufferSize::Fixed(n);
    }

    let (recorder, mut processor) = Recorder::new(cfg, sample_rate, channels)?;
    let stats = recorder.stats();
    let err_stats = stats.clone();
    let gone = Arc::new(AtomicBool::new(false));
    let err_gone = gone.clone();
    let stream = device.build_input_stream(
        &stream_cfg,
        move |data: &[f32], _| processor.process(data),
        move |err| {
            if matches!(err, cpal::StreamError::DeviceNotAvailable) {
                err_gone.store(true, Ordering::Relaxed);
            }
            if err_stats.device_errors.fetch_add(1, Ordering::Relaxed) == 0 {
                eprintln!("audio input error: {err}");
            }
        },
        None,
    )?;
    stream.play()?;
    Ok(RecordingInput {
        _stream: stream,
        info: DeviceInfo {
            host: format!("{:?}", host.id()),
            name: device.name().unwrap_or_default(),
            sample_rate,
            channels,
            buffer_frames: opts.buffer_frames,
        },
        recorder,
        stats,
        gone,
    })
}

/// Output stream that plays a [`MonitorTap`] on a device, for hearing the input
/// while recording. Mix the tap into your own output callback instead if you
/// already have one; this is for programs that have none.
pub struct MonitorOutput {
    _stream: cpal::Stream,
    pub info: DeviceInfo,
}

/// Open the default output device of `host` and play `tap` on it. The output
/// device must run at `sample_rate`, because no resampling happens.
pub fn play_monitor(
    tap: MonitorTap,
    host: Option<&str>,
    sample_rate: u32,
) -> Result<MonitorOutput> {
    play_monitor_on(tap, host, None, sample_rate)
}

/// [`play_monitor`] on the output device called `device`.
pub fn play_monitor_on(
    mut tap: MonitorTap,
    host: Option<&str>,
    device: Option<&str>,
    sample_rate: u32,
) -> Result<MonitorOutput> {
    let host = pick_host(host)?;
    let device = crate::find_output_device(&host, device)?;
    let supported = device.default_output_config()?;
    if supported.sample_format() != cpal::SampleFormat::F32 {
        return Err(anyhow!("only f32 output supported for now"));
    }
    if supported.sample_rate().0 != sample_rate {
        return Err(anyhow!(
            "output runs at {} Hz but the input at {sample_rate} Hz",
            supported.sample_rate().0
        ));
    }
    let channels = supported.channels();
    let stream = device.build_output_stream(
        &supported.into(),
        move |data: &mut [f32], _| {
            data.fill(0.0);
            tap.mix_into(data, channels as usize);
        },
        |err| eprintln!("audio stream error: {err}"),
        None,
    )?;
    stream.play()?;
    Ok(MonitorOutput {
        _stream: stream,
        info: DeviceInfo {
            host: format!("{:?}", host.id()),
            name: device.name().unwrap_or_default(),
            sample_rate,
            channels,
            buffer_frames: None,
        },
    })
}
