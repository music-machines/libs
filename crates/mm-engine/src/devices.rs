//! Which audio devices there are, and what each can do.

use cpal::traits::{DeviceTrait, HostTrait};
use serde::{Deserialize, Serialize};

use crate::rates::{self, common_rates};

/// An output or input device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AudioDevice {
    /// The audio system it belongs to, e.g. "Alsa" or "Jack".
    pub host: String,
    pub name: String,
    /// The one its host picks when none is named.
    pub is_default: bool,
    pub channels: u16,
    /// The rate it runs at unless asked for another.
    pub sample_rate: u32,
    /// The usual rates it can be asked for.
    pub sample_rates: Vec<u32>,
    /// The buffer sizes it accepts, in frames, if it says.
    pub min_buffer: Option<u32>,
    pub max_buffer: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AudioDevices {
    pub outputs: Vec<AudioDevice>,
    pub inputs: Vec<AudioDevice>,
}

fn describe(
    host: &str,
    default: Option<&str>,
    device: &cpal::Device,
    output: bool,
) -> Option<AudioDevice> {
    let name = device.name().ok()?;
    let config = if output {
        device.default_output_config()
    } else {
        device.default_input_config()
    }
    .ok()?;
    let ranges = if output {
        rates::output_ranges(device)
    } else {
        rates::input_ranges(device)
    }
    .unwrap_or_default();
    let (min_buffer, max_buffer) = match *config.buffer_size() {
        cpal::SupportedBufferSize::Range { min, max } => (Some(min), Some(max)),
        cpal::SupportedBufferSize::Unknown => (None, None),
    };
    Some(AudioDevice {
        host: host.to_string(),
        is_default: default == Some(name.as_str()),
        name,
        channels: config.channels(),
        sample_rate: config.sample_rate().0,
        sample_rates: common_rates(&ranges),
        min_buffer,
        max_buffer,
    })
}

/// Every device on every host. Devices that cannot report a default
/// configuration are skipped. This probes hardware, so it can take a moment.
pub fn system_devices() -> AudioDevices {
    let mut found = AudioDevices::default();
    // The default host first, so that its default device is the first one.
    let first = cpal::default_host().id();
    let mut ids = cpal::available_hosts();
    ids.sort_by_key(|&id| id != first);
    for id in ids {
        let Ok(host) = cpal::host_from_id(id) else {
            continue;
        };
        let name = format!("{id:?}");
        let output = host.default_output_device().and_then(|d| d.name().ok());
        for d in host.output_devices().into_iter().flatten() {
            found
                .outputs
                .extend(describe(&name, output.as_deref(), &d, true));
        }
        let input = host.default_input_device().and_then(|d| d.name().ok());
        for d in host.input_devices().into_iter().flatten() {
            found
                .inputs
                .extend(describe(&name, input.as_deref(), &d, false));
        }
    }
    found
}
