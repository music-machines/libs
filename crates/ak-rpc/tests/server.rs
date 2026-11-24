//! Drive the server over a real unix socket with a silent engine.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use daw_app::App;
use serde_json::{json, Value};

struct Client {
    out: UnixStream,
    input: BufReader<UnixStream>,
    events: Vec<Value>,
}

impl Client {
    fn connect(path: &PathBuf) -> Self {
        let t0 = Instant::now();
        loop {
            match UnixStream::connect(path) {
                Ok(s) => {
                    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    return Self {
                        input: BufReader::new(s.try_clone().unwrap()),
                        out: s,
                        events: vec![],
                    };
                }
                Err(e) if t0.elapsed() < Duration::from_secs(5) => {
                    let _ = e;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("cannot connect: {e}"),
            }
        }
    }

    fn next_line(&mut self) -> Value {
        let mut s = String::new();
        self.input.read_line(&mut s).unwrap();
        serde_json::from_str(&s).unwrap()
    }

    /// Send a request and return its reply, setting aside notifications.
    fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        let req = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(self.out, "{req}").unwrap();
        loop {
            let v = self.next_line();
            if v.get("method") == Some(&json!("event")) {
                self.events.push(v["params"].clone());
            } else {
                assert_eq!(v["id"], json!(id));
                return v;
            }
        }
    }

    fn wait_event(&mut self, ty: &str) -> Value {
        if let Some(i) = self.events.iter().position(|e| e["type"] == ty) {
            return self.events.remove(i);
        }
        loop {
            let v = self.next_line();
            if v.get("method") == Some(&json!("event")) && v["params"]["type"] == ty {
                return v["params"].clone();
            }
        }
    }
}

fn wav(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("daw-srv-{}-{name}", std::process::id()));
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&path, spec).unwrap();
    for i in 0..48_000 {
        w.write_sample((i as f32 * 0.05).sin() * 0.5).unwrap();
    }
    w.finalize().unwrap();
    path
}

fn start(name: &str) -> (PathBuf, std::thread::JoinHandle<()>) {
    let sock = std::env::temp_dir().join(format!("daw-test-{}-{name}.sock", std::process::id()));
    let s = sock.clone();
    let h = std::thread::spawn(move || {
        daw_server::serve_unix(App::silent(48_000), &s).unwrap();
    });
    (sock, h)
}

#[test]
fn two_clients_share_one_project_and_see_each_others_changes() {
    let (sock, server) = start("share");
    let mut a = Client::connect(&sock);
    let mut b = Client::connect(&sock);

    let hello = a.call(1, "hello", json!(null));
    assert_eq!(hello["result"]["protocol"], 1);

    let f = wav("a.wav");
    let r = a.call(2, "add_audio", json!({"path": f, "start_beat": 0.0}));
    assert_eq!(r["result"]["type"], "ok");

    // b learns about it from the event, then reads the same state.
    let changed = b.wait_event("changed");
    let state = b.call(1, "get_state", json!(null));
    assert_eq!(state["result"]["state"]["revision"], changed["revision"]);
    assert_eq!(
        state["result"]["state"]["project"]["tracks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Meters and transport are pushed without being asked for.
    b.wait_event("meters");

    b.call(2, "shutdown", json!(null));
    server.join().unwrap();
    assert!(!sock.exists(), "socket file is removed on shutdown");
}

#[test]
fn errors_use_json_rpc_codes_and_do_not_stop_the_server() {
    let (sock, server) = start("err");
    let mut c = Client::connect(&sock);

    let bad_method = c.call(1, "no_such_method", json!({}));
    assert_eq!(bad_method["error"]["code"], -32602);
    let bad_args = c.call(2, "move_region", json!({"track": 1}));
    assert_eq!(bad_args["error"]["code"], -32602);
    let failed = c.call(
        3,
        "move_region",
        json!({"track": 9, "region": 9, "start_beat": 0.0}),
    );
    assert_eq!(failed["error"]["code"], -32000);

    writeln!(c.out, "not json").unwrap();
    assert_eq!(c.next_line()["error"]["code"], -32700);

    let ok = c.call(4, "get_state", json!(null));
    assert!(ok.get("result").is_some());
    c.call(5, "shutdown", json!(null));
    server.join().unwrap();
}

#[test]
fn a_recorded_script_renders_the_same_audio_every_time() {
    let f = wav("replay.wav");
    let script = |c: &mut Client, out: &PathBuf| {
        c.call(1, "set_tempo", json!({"bpm": 100.0}));
        c.call(2, "add_audio", json!({"path": f, "start_beat": 1.0}));
        let st = c.call(3, "get_state", json!(null));
        let t = &st["result"]["state"]["project"]["tracks"][0];
        let (tid, rid) = (t["id"].clone(), t["regions"][0]["id"].clone());
        c.call(4, "select", json!({"track": tid, "region": rid}));
        c.call(5, "split_selected", json!({"beat": 2.0}));
        c.call(6, "set_track_gain", json!({"track": tid, "gain": 0.5}));
        let r = c.call(7, "render", json!({"path": out}));
        assert_eq!(r["result"]["type"], "ok", "{r}");
        c.call(8, "shutdown", json!(null));
    };

    let mut renders = vec![];
    for n in 0..2 {
        let (sock, server) = start(&format!("replay{n}"));
        let out = std::env::temp_dir().join(format!("daw-srv-{}-out{n}.wav", std::process::id()));
        script(&mut Client::connect(&sock), &out);
        server.join().unwrap();
        renders.push(std::fs::read(&out).unwrap());
    }
    assert!(renders[0].len() > 44, "wrote audio");
    assert_eq!(renders[0], renders[1]);
}

#[test]
fn apply_reports_conflicts_and_invalid_edits_with_their_own_codes() {
    let (sock, server) = start("apply");
    let mut c = Client::connect(&sock);
    let f = wav("apply.wav");
    c.call(1, "add_audio", json!({"path": f, "start_beat": 0.0}));
    let st = c.call(2, "get_state", json!(null));
    let rev = st["result"]["state"]["revision"].as_u64().unwrap();
    let tid = st["result"]["state"]["project"]["tracks"][0]["id"].clone();

    let ok = c.call(
        3,
        "apply",
        json!({"label": "quiet", "expected_revision": rev,
               "commands": [{"SetTrackGain": {"id": tid, "gain": 0.4}}]}),
    );
    assert_eq!(ok["result"]["type"], "applied");
    assert_eq!(ok["result"]["revision"], rev + 1);

    // The same expected revision is now stale.
    let stale = c.call(
        4,
        "apply",
        json!({"label": "x", "expected_revision": rev,
               "commands": [{"SetTrackGain": {"id": tid, "gain": 0.9}}]}),
    );
    assert_eq!(stale["error"]["code"], -32002);
    assert_eq!(stale["error"]["data"]["current_revision"], rev + 1);

    let invalid = c.call(
        5,
        "apply",
        json!({"label": "x", "commands": [{"SetTrackGain": {"id": tid, "gain": -5.0}}]}),
    );
    assert_eq!(invalid["error"]["code"], -32003);

    c.call(6, "shutdown", json!(null));
    server.join().unwrap();
}
