//! MIDI device input: list the ports, open one, and receive each message with
//! the time it arrived.
//!
//! [`MidiInputs`] is the source of ports. [`Devices`] is the real one (through
//! `midir`, behind the `devices` feature, not on wasm32); [`MockInputs`] is one
//! made in memory, for tests and demos with no hardware.
//!
//! The handler runs on the MIDI backend's thread, never the audio thread. To
//! play an instrument, push the message into a lock-free queue such as
//! `mm_midi::MidiNode::take_live_sender`.

mod mock;
mod output;

#[cfg(all(feature = "devices", not(target_arch = "wasm32")))]
mod devices;

use std::any::Any;
use std::time::Instant;

use anyhow::{anyhow, bail, Result};
pub use mm_midi::MidiMessage;

#[cfg(all(feature = "devices", not(target_arch = "wasm32")))]
pub use devices::Devices;
#[cfg(all(feature = "devices", not(target_arch = "wasm32")))]
pub use devices::OutputDevices;
pub use mock::MockInputs;
pub use output::{MidiOutputs, MidiSink, MockOutputs, Sent};

/// A port that sends MIDI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputPort {
    /// The backend's identifier. It may change when a device is replugged.
    pub id: String,
    pub name: String,
}

/// A message and when it arrived.
#[derive(Clone, Copy, Debug)]
pub struct Received {
    pub at: Instant,
    pub msg: MidiMessage,
}

/// Called for every message from an open port.
pub type Handler = Box<dyn FnMut(Received) + Send>;

/// Called for every message from an open port, as its bytes and when it arrived.
pub type RawHandler = Box<dyn FnMut(Instant, &[u8]) + Send>;

/// An open port. Dropping it closes the port; no handler call starts after that.
pub struct Connection {
    port: InputPort,
    _open: Box<dyn Any + Send>,
}

impl Connection {
    pub fn port(&self) -> &InputPort {
        &self.port
    }
}

/// A source of MIDI input ports.
pub trait MidiInputs: Send {
    /// The ports there are now.
    fn ports(&self) -> Result<Vec<InputPort>>;

    /// Open the port `query` names (see [`find_port`]), for every message it
    /// sends, clock and timecode among them.
    fn connect_raw(&self, query: &str, handler: RawHandler) -> Result<Connection>;

    /// Open the port `query` names for its channel messages. Those that
    /// [`MidiMessage`] cannot hold are dropped.
    fn connect(&self, query: &str, mut handler: Handler) -> Result<Connection> {
        self.connect_raw(
            query,
            Box::new(move |at, bytes| {
                if let Some(msg) = MidiMessage::from_bytes(bytes) {
                    handler(Received { at, msg });
                }
            }),
        )
    }
}

/// The port whose id or name is `query`, or else the only one whose name
/// contains it, ignoring case.
pub fn find_port<'a>(ports: &'a [InputPort], query: &str) -> Result<&'a InputPort> {
    if let Some(p) = ports
        .iter()
        .find(|p| p.id == query)
        .or_else(|| ports.iter().find(|p| p.name == query))
    {
        return Ok(p);
    }
    let wanted = query.to_lowercase();
    let mut matches = ports
        .iter()
        .filter(|p| !wanted.is_empty() && p.name.to_lowercase().contains(&wanted));
    let first = matches
        .next()
        .ok_or_else(|| anyhow!("no MIDI input matches '{query}'"))?;
    if matches.next().is_some() {
        bail!("more than one MIDI input matches '{query}'");
    }
    Ok(first)
}

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
