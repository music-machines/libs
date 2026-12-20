//! MIDI device output, for sending clock and timecode.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Result;

use crate::{find_port, InputPort};

/// An open port that takes MIDI.
pub trait MidiSink: Send {
    /// Send one whole message.
    fn send(&mut self, bytes: &[u8]) -> Result<()>;
}

/// A source of MIDI output ports.
pub trait MidiOutputs: Send {
    /// The ports there are now.
    fn ports(&self) -> Result<Vec<InputPort>>;

    /// Open the port `query` names (see [`find_port`]). Dropping it closes the
    /// port.
    fn connect(&self, query: &str) -> Result<(InputPort, Box<dyn MidiSink>)>;
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What was sent to a mock port: the port's name and the message.
pub type Sent = (String, Vec<u8>);

/// MIDI outputs that exist only in memory. Clones share the log, so keep one to
/// [`take`](MockOutputs::take) from after handing another to the code under
/// test.
#[derive(Clone, Default)]
pub struct MockOutputs {
    ports: Vec<InputPort>,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl MockOutputs {
    pub fn new<S: Into<String>>(names: impl IntoIterator<Item = S>) -> Self {
        let ports = names
            .into_iter()
            .enumerate()
            .map(|(i, name)| InputPort {
                id: format!("mock-out:{i}"),
                name: name.into(),
            })
            .collect();
        Self {
            ports,
            sent: Default::default(),
        }
    }

    /// What has been sent since the last call, oldest first.
    pub fn take(&self) -> Vec<Sent> {
        std::mem::take(&mut lock(&self.sent))
    }
}

struct MockSink {
    name: String,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl MidiSink for MockSink {
    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        lock(&self.sent).push((self.name.clone(), bytes.to_vec()));
        Ok(())
    }
}

impl MidiOutputs for MockOutputs {
    fn ports(&self) -> Result<Vec<InputPort>> {
        Ok(self.ports.clone())
    }

    fn connect(&self, query: &str) -> Result<(InputPort, Box<dyn MidiSink>)> {
        let port = find_port(&self.ports, query)?.clone();
        let sink = MockSink {
            name: port.name.clone(),
            sent: self.sent.clone(),
        };
        Ok((port, Box::new(sink)))
    }
}
