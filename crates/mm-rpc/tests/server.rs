//! Drives the server over in-memory pipes and a unix socket with a toy service.

use std::io::{BufRead, BufReader, Write};

use mm_rpc::{serve_stream, RpcError, Service};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Default)]
struct Counter {
    total: i64,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
enum Request {
    Add { amount: i64 },
    Get,
    Fail,
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Changed { revision: u64 },
}

impl Service for Counter {
    type Request = Request;
    type Response = i64;
    type Event = Event;

    fn handle(&mut self, request: Request) -> Result<i64, RpcError> {
        match request {
            Request::Add { amount } => {
                self.total += amount;
                self.revision += 1;
            }
            Request::Get => {}
            Request::Fail => {
                return Err(RpcError {
                    code: -32002,
                    message: "conflict".into(),
                    data: Some(json!({ "current_revision": self.revision })),
                })
            }
        }
        Ok(self.total)
    }

    fn revision(&self) -> u64 {
        self.revision
    }

    fn changed(&self, revision: u64) -> Event {
        Event::Changed { revision }
    }

    fn poll_events(&mut self, _dt_secs: f32) -> Vec<Event> {
        Vec::new()
    }
}

/// Send `lines`, then close the input and return everything the server wrote.
fn exchange(lines: &[&str]) -> Vec<Value> {
    let (in_read, mut in_write) = std::io::pipe().unwrap();
    let (out_read, out_write) = std::io::pipe().unwrap();
    for line in lines {
        writeln!(in_write, "{line}").unwrap();
    }
    drop(in_write);
    let reader = std::thread::spawn(move || {
        BufReader::new(out_read)
            .lines()
            .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
            .collect()
    });
    serve_stream(Counter::default(), in_read, out_write);
    reader.join().unwrap()
}

#[test]
fn replies_by_id_and_announces_changes_after_the_reply() {
    let out = exchange(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"add","params":{"amount":5}}"#,
        "",
        r#"{"jsonrpc":"2.0","id":2,"method":"get"}"#,
    ]);
    assert_eq!(
        out,
        vec![
            json!({"jsonrpc":"2.0","id":1,"result":5}),
            json!({"jsonrpc":"2.0","method":"event","params":{"type":"changed","revision":1}}),
            json!({"jsonrpc":"2.0","id":2,"result":5}),
        ]
    );
}

#[test]
fn bad_input_gets_standard_error_codes_and_the_server_carries_on() {
    let out = exchange(&[
        "not json",
        r#"{"id":1}"#,
        r#"{"id":2,"method":"nope"}"#,
        r#"{"id":3,"method":"fail"}"#,
        r#"{"id":4,"method":"get"}"#,
    ]);
    let codes: Vec<_> = out.iter().map(|v| v["error"]["code"].as_i64()).collect();
    assert_eq!(
        codes,
        [Some(-32700), Some(-32600), Some(-32602), Some(-32002), None]
    );
    assert_eq!(out[3]["error"]["data"], json!({"current_revision": 0}));
    assert_eq!(out[4]["result"], 0);
}

#[test]
fn a_line_that_is_not_utf8_is_answered_and_the_server_carries_on() {
    let (in_read, mut in_write) = std::io::pipe().unwrap();
    let (out_read, out_write) = std::io::pipe().unwrap();
    in_write
        .write_all(b"\xff\xfe junk\n{\"id\":4,\"method\":\"get\"}\n")
        .unwrap();
    drop(in_write);
    let reader = std::thread::spawn(move || {
        BufReader::new(out_read)
            .lines()
            .map(|l| serde_json::from_str(&l.unwrap()).unwrap())
            .collect::<Vec<Value>>()
    });
    serve_stream(Counter::default(), in_read, out_write);
    let out = reader.join().unwrap();
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(out[0]["error"]["code"], -32700);
    assert_eq!(out[1]["result"], 0);
}

#[test]
fn shutdown_stops_before_later_requests() {
    let out = exchange(&[
        r#"{"id":1,"method":"shutdown"}"#,
        r#"{"id":2,"method":"get"}"#,
    ]);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["id"], 1);
}

#[cfg(unix)]
#[test]
fn unix_socket_serves_clients_and_refuses_a_second_server() {
    use std::os::unix::net::UnixStream;

    let dir = mm_testdir::TestDir::new("mm-rpc");
    let path = dir.join("rpc.sock");
    let server_path = path.clone();
    let server = std::thread::spawn(move || mm_rpc::serve_unix(Counter::default(), &server_path));

    let mut stream = (0..200)
        .find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(10));
            UnixStream::connect(&path).ok()
        })
        .expect("server did not start");
    assert!(mm_rpc::serve_unix(Counter::default(), &path).is_err());

    writeln!(stream, r#"{{"id":7,"method":"shutdown"}}"#).unwrap();
    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&reply).unwrap()["id"], 7);
    server.join().unwrap().unwrap();
    assert!(!path.exists());
}
