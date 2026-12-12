//! The host process: loads one CLAP plugin and serves it to the engine.
//!
//! Call [`run`] from a `main`. The control channel is the process's standard
//! input and output, which are moved out of the plugin's reach first; anything a
//! plugin prints goes to standard error.

mod audio;
mod instance;

use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use crate::shm::Shm;
use crate::wire::{read_frame, write_frame, Request, Response};

use audio::AudioHandle;
use instance::{Instance, Library};

/// Run the host with `args`, not including the program name: `serve`, or
/// `scan <file.clap>`.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let mut args = args.into_iter();
    let mode = args.next();
    let result = match (mode.as_deref().and_then(|m| m.to_str()), args.next()) {
        (Some("serve"), None) => serve(),
        (Some("scan"), Some(path)) => scan(Path::new(&path)),
        _ => Err(anyhow!("usage: serve | scan <file.clap>")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mm-plugin-host: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Keep private copies of stdin and stdout, then point the originals at
/// `/dev/null` and stderr.
fn take_stdio() -> Result<(File, File)> {
    let null = File::open("/dev/null")?;
    // SAFETY: plain descriptor duplication; the new descriptors are owned by the
    // returned files and nothing else.
    unsafe {
        let input = libc::dup(0);
        let output = libc::dup(1);
        if input < 0 || output < 0 {
            bail!("cannot duplicate stdio");
        }
        libc::fcntl(input, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(output, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::dup2(std::os::fd::AsRawFd::as_raw_fd(&null), 0);
        libc::dup2(2, 1);
        Ok((File::from_raw_fd(input), File::from_raw_fd(output)))
    }
}

/// Leave without running destructors: plugin code may be stuck or broken.
fn exit_now() -> ! {
    // SAFETY: always sound; it only ends the process.
    unsafe { libc::_exit(0) }
}

fn scan(path: &Path) -> Result<()> {
    let (_, mut out) = take_stdio()?;
    instance::mark_main_thread();
    let library = Library::open(path)?;
    let found = library.descriptors();
    out.write_all(&serde_json::to_vec(&found)?)?;
    out.flush()?;
    exit_now()
}

struct Loaded {
    instance: Arc<Instance>,
    audio: AudioHandle,
}

fn serve() -> Result<()> {
    let (mut input, mut output) = take_stdio()?;
    instance::mark_main_thread();

    // Reading on its own thread means the engine going away is noticed even
    // while a plugin call is stuck.
    let (tx, requests) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("control-reader".into())
        .spawn(move || loop {
            match read_frame::<Request>(&mut input) {
                Ok(frame) => {
                    if tx.send(frame).is_err() {
                        break;
                    }
                }
                Err(_) => exit_now(),
            }
        })?;

    let mut loaded: Option<Loaded> = None;
    loop {
        match requests.recv_timeout(Duration::from_millis(10)) {
            Ok((request, blob)) => {
                let (response, out_blob) = handle(&mut loaded, request, blob)
                    .unwrap_or_else(|e| (Response::Error(format!("{e:#}")), Vec::new()));
                write_frame(&mut output, &response, &out_blob)?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => exit_now(),
        }
        if let Some(loaded) = &loaded {
            loaded.instance.run_main_thread_callback();
        }
    }
}

fn handle(
    loaded: &mut Option<Loaded>,
    request: Request,
    blob: Vec<u8>,
) -> Result<(Response, Vec<u8>)> {
    let ok = |response| Ok((response, Vec::new()));
    if let Request::Load {
        path,
        id,
        sample_rate,
        max_block,
        shm,
    } = request
    {
        if loaded.is_some() {
            bail!("already loaded");
        }
        let shm = Shm::open(&shm).context("opening shared memory")?;
        let instance = Arc::new(Instance::load(&path, &id, sample_rate, max_block)?);
        let info = instance.info.clone();
        let audio = audio::start(instance.clone(), shm, max_block as usize)?;
        *loaded = Some(Loaded { instance, audio });
        return ok(Response::Loaded(info));
    }
    let Some(loaded) = loaded else {
        bail!("no plugin loaded");
    };
    match request {
        Request::Load { .. } => unreachable!("handled above"),
        Request::Params => ok(Response::Params(loaded.instance.params())),
        Request::SetParam { id, value } => {
            loaded.audio.set_param(id, value)?;
            ok(Response::Ok)
        }
        Request::SaveState => Ok((Response::Ok, loaded.instance.save_state()?)),
        Request::LoadState => {
            loaded.instance.load_state(&blob)?;
            ok(Response::Ok)
        }
        Request::Latency => ok(Response::Latency(loaded.instance.latency())),
    }
}
