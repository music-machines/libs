use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Instant;

use anyhow::Result;

use crate::{find_port, Connection, Handler, InputPort, MidiInputs, MidiMessage, Received};

type Shared = Mutex<Handler>;

/// MIDI inputs that exist only in memory. Clones share the ports, so keep one
/// to [`send`](MockInputs::send) with after handing another to the code under
/// test.
#[derive(Clone, Default)]
pub struct MockInputs {
    ports: Vec<InputPort>,
    open: Arc<Mutex<Vec<Listener>>>,
}

/// An open connection: the port's id and its handler.
type Listener = (String, Weak<Shared>);

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MockInputs {
    pub fn new<S: Into<String>>(names: impl IntoIterator<Item = S>) -> Self {
        let ports = names
            .into_iter()
            .enumerate()
            .map(|(i, name)| InputPort {
                id: format!("mock:{i}"),
                name: name.into(),
            })
            .collect();
        Self {
            ports,
            open: Default::default(),
        }
    }

    /// Send raw bytes from the named port to whatever has it open.
    pub fn send(&self, port: &str, bytes: &[u8]) {
        self.send_at(port, bytes, Instant::now());
    }

    /// [`send`](Self::send) with a chosen arrival time.
    pub fn send_at(&self, port: &str, bytes: &[u8], at: Instant) {
        let Ok(port) = find_port(&self.ports, port) else {
            return;
        };
        let Some(msg) = MidiMessage::from_bytes(bytes) else {
            return;
        };
        let handlers: Vec<_> = {
            let mut open = lock(&self.open);
            open.retain(|(_, h)| h.strong_count() > 0);
            open.iter()
                .filter(|(id, _)| *id == port.id)
                .filter_map(|(_, h)| h.upgrade())
                .collect()
        };
        for h in handlers {
            (lock(&h))(Received { at, msg });
        }
    }
}

impl MidiInputs for MockInputs {
    fn ports(&self) -> Result<Vec<InputPort>> {
        Ok(self.ports.clone())
    }

    fn connect(&self, query: &str, handler: Handler) -> Result<Connection> {
        let port = find_port(&self.ports, query)?.clone();
        let handler: Arc<Shared> = Arc::new(Mutex::new(handler));
        lock(&self.open).push((port.id.clone(), Arc::downgrade(&handler)));
        Ok(Connection {
            port,
            _open: Box::new(handler),
        })
    }
}
