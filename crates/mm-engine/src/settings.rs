//! What the user chose, where it is kept, and what to open given the devices
//! that are actually there.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::devices::{AudioDevice, AudioDevices};

/// The user's choices. `None` means "whatever the system does by default".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct AudioSettings {
    /// The audio system the output and input belong to.
    pub host: Option<String>,
    pub output: Option<String>,
    pub input: Option<String>,
    pub sample_rate: Option<u32>,
    pub buffer_frames: Option<u32>,
    /// A MIDI input port, by name, for applications that play notes.
    pub midi_input: Option<String>,
    /// Ports open beside `midi_input`, for applications that open several.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub more_midi_inputs: Vec<String>,
}

/// What is running now, which can differ from what was asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AudioActual {
    /// `None` when there is no sound.
    pub output: Option<String>,
    pub input: Option<String>,
    pub sample_rate: u32,
    /// The largest buffer the device has asked for, once it has run.
    pub buffer_frames: Option<u32>,
    pub midi_input: Option<String>,
}

/// Everything a settings dialog shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AudioState {
    pub settings: AudioSettings,
    pub devices: AudioDevices,
    pub actual: AudioActual,
    /// Why what is running differs from what was chosen.
    pub notes: Vec<String>,
}

/// `<config dir>/<app>/audio.json`, or `None` without a home directory.
pub fn settings_path(app: &str) -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(config.join(app).join("audio.json"))
}

impl AudioSettings {
    /// Every chosen MIDI input port, each once.
    pub fn midi_ports(&self) -> Vec<String> {
        let mut ports: Vec<String> = Vec::new();
        for name in self.midi_input.iter().chain(&self.more_midi_inputs) {
            if !ports.contains(name) {
                ports.push(name.clone());
            }
        }
        ports
    }

    /// Choose these MIDI input ports.
    pub fn set_midi_ports(&mut self, ports: impl IntoIterator<Item = String>) {
        let mut ports = ports.into_iter();
        self.midi_input = ports.next();
        self.more_midi_inputs = ports.collect();
    }

    /// The settings in `path`, or the defaults if there is no file yet.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
    }

    /// Write the file, whole or not at all.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let part = path.with_extension("json.part");
        std::fs::write(&part, serde_json::to_vec_pretty(self)?)
            .and_then(|()| std::fs::rename(&part, path))
            .with_context(|| format!("saving {}", path.display()))
    }
}

/// What to open: the choice, adjusted to the devices present.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub host: Option<String>,
    pub device: Option<String>,
    pub sample_rate: Option<u32>,
    pub buffer_frames: Option<u32>,
    pub notes: Vec<String>,
}

fn choose(
    what: &str,
    devices: &[AudioDevice],
    host: Option<&str>,
    name: Option<&str>,
    sample_rate: Option<u32>,
    buffer_frames: Option<u32>,
) -> Choice {
    let mut choice = Choice {
        host: host.map(Into::into),
        device: name.map(Into::into),
        sample_rate,
        buffer_frames,
        notes: Vec::new(),
    };
    // Nothing could be listed: let opening it say what is wrong.
    if devices.is_empty() {
        return choice;
    }
    let of_host = |d: &&AudioDevice| host.is_none_or(|h| d.host == h);
    let named = name.and_then(|n| devices.iter().filter(of_host).find(|d| d.name == n));
    if let (Some(n), None) = (name, named) {
        choice.notes.push(format!(
            "The {what} \u{201c}{n}\u{201d} is not connected, so the default is used"
        ));
        choice.host = None;
        choice.device = None;
    }
    let Some(device) = named.or_else(|| devices.iter().find(|d| d.is_default)) else {
        return choice;
    };
    if let Some(rate) = sample_rate {
        if !device.sample_rates.is_empty() && !device.sample_rates.contains(&rate) {
            choice.notes.push(format!(
                "The {what} does not run at {rate} Hz, so it uses {} Hz",
                device.sample_rate
            ));
            choice.sample_rate = None;
        }
    }
    if let Some(frames) = buffer_frames {
        let fits = frames
            .max(device.min_buffer.unwrap_or(0))
            .min(device.max_buffer.unwrap_or(u32::MAX));
        if fits != frames {
            choice.notes.push(format!(
                "The {what} cannot use a buffer of {frames} frames, so it uses {fits}"
            ));
            choice.buffer_frames = Some(fits);
        }
    }
    choice
}

pub fn choose_output(settings: &AudioSettings, devices: &AudioDevices) -> Choice {
    choose(
        "output device",
        &devices.outputs,
        settings.host.as_deref(),
        settings.output.as_deref(),
        settings.sample_rate,
        settings.buffer_frames,
    )
}

/// The input to open beside an output running at `rate`.
pub fn choose_input(settings: &AudioSettings, devices: &AudioDevices, rate: u32) -> Choice {
    choose(
        "input device",
        &devices.inputs,
        settings.host.as_deref(),
        settings.input.as_deref(),
        Some(rate),
        settings.buffer_frames,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            host: "Mock".into(),
            name: name.into(),
            is_default,
            channels: 2,
            sample_rate: 48_000,
            sample_rates: vec![44_100, 48_000],
            min_buffer: Some(64),
            max_buffer: Some(2048),
        }
    }

    fn devices() -> AudioDevices {
        AudioDevices {
            outputs: vec![device("Built in", true), device("USB", false)],
            inputs: vec![device("Mic", true)],
        }
    }

    fn chosen(output: &str, rate: u32, buffer: u32) -> AudioSettings {
        AudioSettings {
            host: Some("Mock".into()),
            output: Some(output.into()),
            sample_rate: Some(rate),
            buffer_frames: Some(buffer),
            ..Default::default()
        }
    }

    #[test]
    fn a_present_device_is_used_as_chosen() {
        let c = choose_output(&chosen("USB", 44_100, 256), &devices());
        assert_eq!(c.device.as_deref(), Some("USB"));
        assert_eq!((c.sample_rate, c.buffer_frames), (Some(44_100), Some(256)));
        assert!(c.notes.is_empty());
    }

    #[test]
    fn a_missing_device_falls_back_to_the_default() {
        let c = choose_output(&chosen("Gone", 48_000, 256), &devices());
        assert_eq!((c.device, c.host), (None, None));
        assert!(c.notes[0].contains("Gone"), "{:?}", c.notes);
    }

    #[test]
    fn impossible_rates_and_buffers_are_adjusted_and_said() {
        let c = choose_output(&chosen("USB", 96_000, 16), &devices());
        assert_eq!((c.sample_rate, c.buffer_frames), (None, Some(64)));
        assert_eq!(c.notes.len(), 2);
    }

    #[test]
    fn an_empty_list_changes_nothing() {
        let c = choose_output(&chosen("USB", 96_000, 16), &AudioDevices::default());
        assert_eq!(c.device.as_deref(), Some("USB"));
        assert!(c.notes.is_empty());
    }

    #[test]
    fn settings_survive_a_round_trip() {
        let dir = mm_testdir::TestDir::new("mm-settings");
        let path = dir.join("app/audio.json");
        assert_eq!(
            AudioSettings::load(&path).unwrap(),
            AudioSettings::default()
        );
        let s = chosen("USB", 44_100, 128);
        s.save(&path).unwrap();
        assert_eq!(AudioSettings::load(&path).unwrap(), s);
        std::fs::write(&path, "not json").unwrap();
        assert!(AudioSettings::load(&path).is_err());
    }
}
