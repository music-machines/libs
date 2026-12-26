//! Where output streams come from: the system's devices, or a mock whose
//! devices a test can plug and unplug.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{anyhow, Result};
use mm_graph::Compiled;

use crate::devices::{system_devices, AudioDevice, AudioDevices};
use crate::live::{self, GraphPlayer};
use crate::settings::{choose_output, AudioSettings};
use crate::{play_graph, Config, DeviceInfo, LivePlayer, Stats};

/// Builds the first graph, given the rate the device runs at.
pub type MakeGraph<'a> = dyn FnMut(u32) -> Result<Compiled> + 'a;

pub trait Backend {
    fn devices(&self) -> AudioDevices;
    fn open_output(&self, config: &Config, make: &mut MakeGraph) -> Result<LivePlayer>;
}

/// The machine's own audio devices.
pub struct System;

impl Backend for System {
    fn devices(&self) -> AudioDevices {
        system_devices()
    }

    fn open_output(&self, config: &Config, make: &mut MakeGraph) -> Result<LivePlayer> {
        play_graph(config, make)
    }
}

/// Open the output the settings ask for. If that device is gone or will not
/// open, open the default one instead and say why.
pub fn open_with_settings(
    backend: &dyn Backend,
    settings: &AudioSettings,
    base: &Config,
    make: &mut MakeGraph,
) -> Result<(LivePlayer, Vec<String>)> {
    let choice = choose_output(settings, &backend.devices());
    let mut notes = choice.notes;
    let mut config = base.clone();
    config.host = choice.host;
    config.device = choice.device;
    config.sample_rate = choice.sample_rate;
    config.buffer_frames = choice.buffer_frames;
    match backend.open_output(&config, make) {
        Ok(player) => Ok((player, notes)),
        Err(e) => {
            notes.push(format!(
                "Could not open the chosen output ({e}), so the default is used"
            ));
            let player = backend.open_output(base, make)?;
            Ok((player, notes))
        }
    }
}

#[derive(Default)]
struct MockState {
    devices: AudioDevices,
    /// The last stream opened: its audio, its counters and its device.
    open: Option<(GraphPlayer, Arc<Stats>, String)>,
    refuses: Vec<String>,
}

/// Devices made of nothing. Clones share them, so a test can keep one and
/// change what the application sees.
#[derive(Clone, Default)]
pub struct Mock(Arc<Mutex<MockState>>);

impl Mock {
    /// A stereo device that runs at 48 kHz unless asked for 44.1 or 96.
    pub fn device(name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            host: "Mock".into(),
            name: name.into(),
            is_default,
            channels: 2,
            sample_rate: 48_000,
            sample_rates: vec![44_100, 48_000, 96_000],
            min_buffer: Some(32),
            max_buffer: Some(4096),
        }
    }

    pub fn new(devices: AudioDevices) -> Self {
        let mock = Self::default();
        mock.lock().devices = devices;
        mock
    }

    fn lock(&self) -> MutexGuard<'_, MockState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn plug_output(&self, device: AudioDevice) {
        self.lock().devices.outputs.push(device);
    }

    /// Take a device away. A stream on it is lost, as when a cable is pulled.
    pub fn unplug(&self, name: &str) {
        let mut s = self.lock();
        s.devices.outputs.retain(|d| d.name != name);
        s.devices.inputs.retain(|d| d.name != name);
        if let Some((_, stats, open)) = &s.open {
            if open == name {
                stats.lost.store(true, Ordering::Relaxed);
            }
        }
    }

    /// Make opening a device fail, as when another program holds it.
    pub fn refuse(&self, name: &str) {
        self.lock().refuses.push(name.into());
    }

    /// Run one callback of the open stream into `output` (interleaved, as many
    /// channels as the device has).
    pub fn step(&self, output: &mut [f32]) {
        if let Some((player, ..)) = &mut self.lock().open {
            player.process(output);
        }
    }
}

impl Backend for Mock {
    fn devices(&self) -> AudioDevices {
        self.lock().devices.clone()
    }

    fn open_output(&self, config: &Config, make: &mut MakeGraph) -> Result<LivePlayer> {
        let device = {
            let s = self.lock();
            let device = match &config.device {
                Some(name) => s.devices.outputs.iter().find(|d| &d.name == name),
                None => s.devices.outputs.iter().find(|d| d.is_default),
            }
            .ok_or_else(|| anyhow!("no such output device"))?
            .clone();
            if s.refuses.contains(&device.name) {
                return Err(anyhow!("{} is busy", device.name));
            }
            device
        };
        let rate = config.sample_rate.unwrap_or(device.sample_rate);
        if !device.sample_rates.contains(&rate) {
            return Err(anyhow!("{} does not run at {rate} Hz", device.name));
        }
        let stats = Arc::new(Stats::default());
        let (player, mut graph, transport) = live::channel(rate, device.channels, stats.clone());
        graph.publish(make(rate)?);
        if !config.start_paused {
            transport.play();
        }
        self.lock().open = Some((player, stats.clone(), device.name.clone()));
        Ok(LivePlayer {
            _stream: None,
            info: DeviceInfo {
                host: device.host,
                name: device.name,
                sample_rate: rate,
                channels: device.channels,
                buffer_frames: config.buffer_frames,
            },
            stats,
            transport,
            graph,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_graph::{Bus, GraphBuilder};

    fn silence(_rate: u32) -> Result<Compiled> {
        let mut g = GraphBuilder::new();
        let bus = g.add(Bus);
        Ok(g.compile(bus, 1024)?)
    }

    fn mock() -> Mock {
        Mock::new(AudioDevices {
            outputs: vec![Mock::device("Built in", true), Mock::device("USB", false)],
            inputs: vec![],
        })
    }

    fn usb() -> AudioSettings {
        AudioSettings {
            output: Some("USB".into()),
            sample_rate: Some(96_000),
            ..Default::default()
        }
    }

    #[test]
    fn a_pulled_device_is_noticed_and_the_default_takes_over() {
        let mock = mock();
        let (player, notes) =
            open_with_settings(&mock, &usb(), &Config::new(), &mut silence).unwrap();
        assert_eq!(
            (player.info.name.as_str(), player.info.sample_rate),
            ("USB", 96_000)
        );
        assert!(notes.is_empty());
        mock.step(&mut [0.0; 256]);
        assert!(!player.lost());

        mock.unplug("USB");
        assert!(player.lost());
        let (player, notes) =
            open_with_settings(&mock, &usb(), &Config::new(), &mut silence).unwrap();
        assert_eq!(player.info.name, "Built in");
        assert!(notes[0].contains("USB"), "{notes:?}");
    }

    #[test]
    fn a_busy_device_falls_back_too() {
        let mock = mock();
        mock.refuse("USB");
        let (player, notes) =
            open_with_settings(&mock, &usb(), &Config::new(), &mut silence).unwrap();
        assert_eq!(player.info.name, "Built in");
        assert!(notes[0].contains("busy"), "{notes:?}");
    }

    #[test]
    fn no_device_at_all_is_an_error() {
        let mock = Mock::default();
        assert!(open_with_settings(&mock, &usb(), &Config::new(), &mut silence).is_err());
    }
}
