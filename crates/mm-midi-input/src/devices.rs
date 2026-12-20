use std::time::Instant;

use anyhow::{anyhow, Result};
use midir::{Ignore, MidiInput, MidiInputPort, MidiOutput, MidiOutputConnection};

use crate::{find_port, Connection, InputPort, MidiInputs, MidiOutputs, MidiSink, RawHandler};

/// The system's MIDI inputs: ALSA sequencer ports on Linux, CoreMIDI on macOS.
#[derive(Clone, Debug)]
pub struct Devices {
    client: String,
}

impl Devices {
    /// `client` is the name other programs see the application under.
    pub fn new(client: impl Into<String>) -> Self {
        Self {
            client: client.into(),
        }
    }

    fn open(&self) -> Result<MidiInput> {
        let mut input = MidiInput::new(&self.client)
            .map_err(|e| anyhow!("MIDI is not available on this system: {e}"))?;
        // Clock and timecode are wanted; the keep-alive is not.
        input.ignore(Ignore::ActiveSense);
        Ok(input)
    }
}

fn list(input: &MidiInput) -> Vec<(InputPort, MidiInputPort)> {
    input
        .ports()
        .into_iter()
        .filter_map(|p| {
            // A port can go away between listing and naming it.
            let name = input.port_name(&p).ok()?;
            Some((InputPort { id: p.id(), name }, p))
        })
        .collect()
}

impl MidiInputs for Devices {
    fn ports(&self) -> Result<Vec<InputPort>> {
        Ok(list(&self.open()?).into_iter().map(|(p, _)| p).collect())
    }

    fn connect_raw(&self, query: &str, mut handler: RawHandler) -> Result<Connection> {
        let input = self.open()?;
        let (ports, raw): (Vec<_>, Vec<_>) = list(&input).into_iter().unzip();
        let port = find_port(&ports, query)?.clone();
        let index = ports
            .iter()
            .position(|p| p.id == port.id)
            .expect("found in this list");
        let open = input
            .connect(
                &raw[index],
                "input",
                // Stamped on arrival: midir's own timestamps count from a
                // different, unspecified moment on every backend.
                move |_, bytes, _| handler(Instant::now(), bytes),
                (),
            )
            .map_err(|e| anyhow!("cannot open MIDI input '{}': {e}", port.name))?;
        Ok(Connection {
            port,
            _open: Box::new(open),
        })
    }
}

/// The system's MIDI outputs.
#[derive(Clone, Debug)]
pub struct OutputDevices {
    client: String,
}

impl OutputDevices {
    /// `client` is the name other programs see the application under.
    pub fn new(client: impl Into<String>) -> Self {
        Self {
            client: client.into(),
        }
    }

    fn open(&self) -> Result<MidiOutput> {
        MidiOutput::new(&self.client)
            .map_err(|e| anyhow!("MIDI is not available on this system: {e}"))
    }
}

struct Port(MidiOutputConnection);

impl MidiSink for Port {
    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.0
            .send(bytes)
            .map_err(|e| anyhow!("cannot send MIDI: {e}"))
    }
}

impl MidiOutputs for OutputDevices {
    fn ports(&self) -> Result<Vec<InputPort>> {
        let output = self.open()?;
        let ports = output.ports().into_iter().filter_map(|p| {
            let name = output.port_name(&p).ok()?;
            Some(InputPort { id: p.id(), name })
        });
        Ok(ports.collect())
    }

    fn connect(&self, query: &str) -> Result<(InputPort, Box<dyn MidiSink>)> {
        let output = self.open()?;
        let (ports, raw): (Vec<_>, Vec<_>) = output
            .ports()
            .into_iter()
            .filter_map(|p| {
                let name = output.port_name(&p).ok()?;
                Some((InputPort { id: p.id(), name }, p))
            })
            .unzip();
        let port = find_port(&ports, query)?.clone();
        let index = ports
            .iter()
            .position(|p| p.id == port.id)
            .expect("found in this list");
        let open = output
            .connect(&raw[index], "output")
            .map_err(|e| anyhow!("cannot open MIDI output '{}': {e}", port.name))?;
        Ok((port, Box::new(Port(open))))
    }
}
