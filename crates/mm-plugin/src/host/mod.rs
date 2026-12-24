//! The host process: loads one CLAP, LV2 or VST3 plugin and serves it to the engine.
//!
//! Call [`run`] from a `main`. The control channel is the process's standard
//! input and output, which are moved out of the plugin's reach first; anything a
//! plugin prints goes to standard error.

mod audio;
mod backend;
mod clap;
mod clap_audio;
mod clap_gui;
mod lv2;
mod lv2_abi;
mod lv2_audio;
mod lv2_ttl;
mod lv2_ui;
mod runloop;
mod vst3;
mod vst3_audio;
mod vst3_com;
mod vst3_gui;

use std::cell::Cell;
use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::os::fd::FromRawFd;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use crate::shm::Shm;
use crate::types::GuiState;
use crate::wire::{read_frame, write_frame, Request, Response};

use audio::AudioHandle;
use backend::Instance;

thread_local! {
    static IS_MAIN: Cell<bool> = const { Cell::new(false) };
    static IS_AUDIO: Cell<bool> = const { Cell::new(false) };
}

fn mark_audio_thread() {
    IS_AUDIO.set(true);
}

/// Whether `path` is an LV2 bundle rather than a `.clap` file.
fn is_lv2(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "lv2")
}

/// Whether `path` is a VST3 bundle.
fn is_vst3(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "vst3")
}

/// Run the host with `args`, not including the program name: `serve`, or
/// `scan <file.clap, bundle.lv2 or bundle.vst3>`.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let mut args = args.into_iter();
    let mode = args.next();
    // Some plugins start a Qt application as they load, which aborts without a
    // display unless told to draw nowhere. Where there is an X11 display, their
    // windows are to be embedded in the engine's, which takes X11.
    let shows = mode.as_deref() == Some("serve".as_ref())
        && std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty());
    std::env::set_var("QT_QPA_PLATFORM", if shows { "xcb" } else { "offscreen" });
    let result = match (mode.as_deref().and_then(|m| m.to_str()), args.next()) {
        (Some("serve"), None) => serve(),
        (Some("scan"), Some(path)) => scan(Path::new(&path)),
        _ => Err(anyhow!(
            "usage: serve | scan <file.clap | bundle.lv2 | bundle.vst3>"
        )),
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
    IS_MAIN.set(true);
    let found = (|| {
        anyhow::Ok(if is_lv2(path) {
            lv2_ttl::Bundle::open(path)?.descriptors()?
        } else if is_vst3(path) {
            vst3::Module::open(path)?.descriptors()
        } else {
            clap::Library::open(path)?.descriptors()
        })
    })();
    let found = match found {
        Ok(found) => found,
        // Why, for the caller to show: a missing library is common.
        Err(e) => {
            out.write_all(format!("{e:#}").as_bytes())?;
            out.flush()?;
            return Err(e);
        }
    };
    out.write_all(&serde_json::to_vec(&found)?)?;
    out.flush()?;
    exit_now()
}

struct Loaded {
    instance: Arc<dyn Instance>,
    audio: AudioHandle,
    shm: Arc<Shm>,
    restarted: Instant,
    /// The plugin's window, as the engine will be told of it.
    gui: GuiState,
}

/// A plugin that asks to restart again and again is not restarted more often.
const RESTART_INTERVAL: Duration = Duration::from_millis(50);

impl Loaded {
    /// Do what the plugin asked for: its callback, then a restart, then new
    /// latency and tail figures for the engine.
    fn attend(&mut self) -> Result<()> {
        self.attend_gui()?;
        self.instance.run_main_thread_callback();
        if self.restarted.elapsed() >= RESTART_INTERVAL && self.instance.take_restart_request() {
            self.audio.while_stopped(|| self.instance.reactivate())?;
            self.restarted = Instant::now();
            self.publish();
        }
        if self.instance.take_timing_change() {
            self.publish();
        }
        Ok(())
    }

    fn attend_gui(&mut self) -> Result<()> {
        self.instance.gui_idle();
        let events = self.instance.gui_events();
        for (id, value) in events.params {
            self.instance.param_set(id, value);
            self.audio.set_param(id, value)?;
        }
        if events.flush {
            self.audio.flush();
        }
        if events.resize.is_some() {
            self.gui.resize = events.resize;
        }
        if events.closed && self.gui.open {
            self.instance.gui_close();
            self.gui = GuiState {
                closed: true,
                ..GuiState::default()
            };
        }
        Ok(())
    }

    fn publish(&self) {
        let header = self.shm.header();
        header
            .latency
            .store(self.instance.latency(), Ordering::Release);
        header.tail.store(self.instance.tail(), Ordering::Release);
    }

    /// Before any audio has been sent, run silence through the plugin until it
    /// stops asking for restarts, so that the latency and tail the engine
    /// reads are the ones it will hear.
    fn settle(&mut self) -> Result<()> {
        if !self.audio.unused() {
            return Ok(());
        }
        for _ in 0..3 {
            self.audio.prime()?;
            self.instance.run_main_thread_callback();
            if !self.instance.take_restart_request() {
                break;
            }
            self.audio.while_stopped(|| self.instance.reactivate())?;
        }
        self.instance.take_timing_change();
        self.publish();
        Ok(())
    }
}

fn serve() -> Result<()> {
    let (mut input, mut output) = take_stdio()?;
    IS_MAIN.set(true);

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
        if let Some(loaded) = &mut loaded {
            // A plugin that will not come back from a restart is no use.
            loaded.attend()?;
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
        offline,
    } = request
    {
        if loaded.is_some() {
            bail!("already loaded");
        }
        let shm = Arc::new(Shm::open(&shm).context("opening shared memory")?);
        let instance: Arc<dyn Instance> = if is_lv2(&path) {
            Arc::new(lv2::Lv2::load(&path, &id, sample_rate, max_block, offline)?)
        } else if is_vst3(&path) {
            Arc::new(vst3::Vst3::load(
                &path,
                &id,
                sample_rate,
                max_block,
                offline,
            )?)
        } else {
            Arc::new(clap::Clap::load(&path, &id, sample_rate, max_block)?)
        };
        let mut info = instance.info();
        let audio = audio::start(
            instance.clone(),
            shm.clone(),
            max_block as usize,
            sample_rate,
        )?;
        let new = loaded.insert(Loaded {
            instance,
            audio,
            shm,
            restarted: Instant::now(),
            gui: GuiState::default(),
        });
        new.settle()?;
        info.latency = new.instance.latency();
        info.tail = new.instance.tail();
        return ok(Response::Loaded(info));
    }
    let Some(loaded) = loaded else {
        bail!("no plugin loaded");
    };
    match request {
        Request::Load { .. } => unreachable!("handled above"),
        Request::Params => ok(Response::Params(loaded.instance.params())),
        Request::SetParam { id, value } => {
            loaded.instance.param_set(id, value);
            loaded.audio.set_param(id, value)?;
            ok(Response::Ok)
        }
        Request::SaveState => Ok((Response::Ok, loaded.instance.save_state()?)),
        Request::LoadState => {
            if loaded.instance.restores_while_stopped() {
                loaded
                    .audio
                    .while_stopped(|| loaded.instance.load_state(&blob))?;
            } else {
                loaded.instance.load_state(&blob)?;
            }
            ok(Response::Ok)
        }
        Request::Settle => {
            loaded.settle()?;
            ok(Response::Ok)
        }
        Request::Latency => ok(Response::Latency(loaded.instance.latency())),
        Request::GuiOpen { parent } => {
            if loaded.gui.open {
                bail!("the window is already open");
            }
            let size = loaded.instance.gui_open(parent)?;
            loaded.gui = GuiState {
                open: true,
                ..GuiState::default()
            };
            ok(Response::Gui(size))
        }
        Request::GuiResize { width, height } => {
            if !loaded.gui.open {
                bail!("the window is not open");
            }
            ok(Response::Gui(loaded.instance.gui_resize(width, height)?))
        }
        Request::GuiClose => {
            if std::mem::take(&mut loaded.gui).open {
                loaded.instance.gui_close();
            }
            ok(Response::Ok)
        }
        Request::GuiPoll => {
            let state = loaded.gui;
            loaded.gui.resize = None;
            loaded.gui.closed = false;
            ok(Response::GuiState(state))
        }
    }
}
