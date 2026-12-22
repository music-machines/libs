//! Headless JSON-RPC 2.0 server around any [`Service`].
//!
//! Framing is one JSON object per line. Clients send requests such as
//! `{"jsonrpc":"2.0","id":1,"method":"move","params":{...}}` and get a
//! `result` or `error` back with the same id. Every client also receives
//! notifications `{"jsonrpc":"2.0","method":"event","params":<Event>}`: the
//! service's "changed" event whenever its revision moves, and whatever
//! [`Service::poll_events`] returns about 30 times a second.
//!
//! A service need not be `Send` (it may own an audio stream), so one thread (the
//! caller's) owns it and handles every request in order. Reader threads only
//! forward lines. The method `shutdown` stops the server.

use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

/// What an application exposes over the wire.
pub trait Service {
    /// Deserialized from `{"method": ..., "params": ...}`, so this is normally
    /// an enum tagged `#[serde(tag = "method", content = "params")]`.
    type Request: DeserializeOwned;
    type Response: Serialize;
    type Event: Serialize;

    fn handle(&mut self, request: Self::Request) -> Result<Self::Response, RpcError>;
    /// A counter that moves whenever clients should refetch state.
    fn revision(&self) -> u64;
    /// The event broadcast after a request moves the revision.
    fn changed(&self, revision: u64) -> Self::Event;
    /// Periodic events; `dt_secs` is the time since the previous call.
    fn poll_events(&mut self, dt_secs: f32) -> Vec<Self::Event>;
}

/// An error reply.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    /// The operation failed, with no more specific code.
    pub const FAILED: i32 = -32000;

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            code: Self::FAILED,
            message: message.into(),
            data: None,
        }
    }
}

const TICK: Duration = Duration::from_millis(33);

type Out = Box<dyn Write + Send>;

enum Msg {
    Connect(usize, Out),
    Line(usize, String),
    Disconnect(usize),
}

struct Client {
    id: usize,
    out: Out,
}

fn send(c: &mut Client, v: &Value) -> bool {
    writeln!(c.out, "{v}").and_then(|_| c.out.flush()).is_ok()
}

fn error(id: Value, code: i32, message: String) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

/// Turn one request line into a reply. Returns `(reply, stop)`.
fn handle_line<S: Service>(app: &mut S, line: &str) -> (Option<Value>, bool) {
    let v: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return (
                Some(error(Value::Null, -32700, format!("parse error: {e}"))),
                false,
            )
        }
    };
    let id = v.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = v.get("method").and_then(Value::as_str) else {
        return (Some(error(id, -32600, "missing method".into())), false);
    };
    if method == "shutdown" {
        return (
            Some(json!({"jsonrpc":"2.0","id":id,"result":{"type":"ok"}})),
            true,
        );
    }
    let mut obj = json!({ "method": method });
    if let Some(p) = v.get("params") {
        obj["params"] = p.clone();
    }
    let req: S::Request = match serde_json::from_value(obj) {
        Ok(r) => r,
        Err(e) => {
            return (
                Some(error(id, -32602, format!("invalid request: {e}"))),
                false,
            )
        }
    };
    let reply = match app.handle(req) {
        Ok(r) => json!({"jsonrpc":"2.0","id":id,"result":r}),
        Err(e) => {
            let mut v = error(id, e.code, e.message);
            if let Some(data) = e.data {
                v["error"]["data"] = data;
            }
            v
        }
    };
    (Some(reply), false)
}

fn notify(e: &impl Serialize) -> Value {
    json!({"jsonrpc":"2.0","method":"event","params":e})
}

fn broadcast(clients: &mut Vec<Client>, v: &Value) {
    clients.retain_mut(|c| send(c, v));
}

/// The server loop. Returns when a client sends `shutdown` or, if `exit_when_idle`,
/// when the last client disconnects.
fn run<S: Service>(mut app: S, rx: Receiver<Msg>, exit_when_idle: bool) {
    let mut clients: Vec<Client> = Vec::new();
    let mut seen_connect = false;
    let mut revision = app.revision();
    let mut last_tick = Instant::now();
    loop {
        match rx.recv_timeout(TICK) {
            Ok(Msg::Connect(id, out)) => {
                seen_connect = true;
                clients.push(Client { id, out });
            }
            Ok(Msg::Disconnect(id)) => {
                clients.retain(|c| c.id != id);
                if exit_when_idle && seen_connect && clients.is_empty() {
                    return;
                }
            }
            Ok(Msg::Line(id, line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                let (reply, stop) = handle_line(&mut app, &line);
                if let (Some(reply), Some(c)) = (reply, clients.iter_mut().find(|c| c.id == id)) {
                    send(c, &reply);
                }
                if stop {
                    return;
                }
                if app.revision() != revision {
                    revision = app.revision();
                    broadcast(&mut clients, &notify(&app.changed(revision)));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if last_tick.elapsed() >= TICK {
            let dt = last_tick.elapsed().as_secs_f32();
            last_tick = Instant::now();
            let events = app.poll_events(dt);
            if !clients.is_empty() {
                for e in &events {
                    broadcast(&mut clients, &notify(e));
                }
            }
        }
    }
}

fn spawn_reader(id: usize, input: impl std::io::Read + Send + 'static, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        for line in BufReader::new(input).split(b'\n') {
            let Ok(line) = line else { break };
            // Bytes that are no text get a parse error like any other bad line.
            let line = String::from_utf8(line).unwrap_or_else(|_| "invalid UTF-8".into());
            if tx.send(Msg::Line(id, line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Msg::Disconnect(id));
    });
}

/// Serve one client over the given streams until it disconnects or sends `shutdown`.
pub fn serve_stream<S: Service>(
    app: S,
    input: impl std::io::Read + Send + 'static,
    output: impl Write + Send + 'static,
) {
    let (tx, rx) = mpsc::channel();
    tx.send(Msg::Connect(0, Box::new(output))).unwrap();
    spawn_reader(0, input, tx);
    run(app, rx, true);
}

/// Serve stdin/stdout. Logs must go to stderr.
pub fn serve_stdio<S: Service>(app: S) {
    serve_stream(app, std::io::stdin(), std::io::stdout());
}

/// Serve many clients on a unix socket until one sends `shutdown`.
#[cfg(unix)]
pub fn serve_unix<S: Service>(app: S, path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::net::{UnixListener, UnixStream};
    if path.exists() {
        if UnixStream::connect(path).is_ok() {
            anyhow::bail!("a server is already running on {}", path.display());
        }
        std::fs::remove_file(path)?; // stale socket from a crashed server
    }
    let listener = UnixListener::bind(path)?;
    let (tx, rx) = mpsc::channel();
    let accept_tx = tx.clone();
    std::thread::spawn(move || {
        for (id, conn) in listener.incoming().flatten().enumerate() {
            let Ok(write_half) = conn.try_clone() else {
                continue;
            };
            if accept_tx
                .send(Msg::Connect(id, Box::new(write_half)))
                .is_err()
            {
                return;
            }
            spawn_reader(id, conn, accept_tx.clone());
        }
    });
    drop(tx);
    run(app, rx, false);
    let _ = std::fs::remove_file(path);
    Ok(())
}

/// Default socket path: `$XDG_RUNTIME_DIR/<name>.sock`, else the temp dir.
pub fn default_socket(name: &str) -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("{name}.sock"))
}

// Compiles the README's Rust examples as part of `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
