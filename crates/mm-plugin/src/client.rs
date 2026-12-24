//! The engine side of a hosted plugin.

use std::cell::UnsafeCell;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};

use crate::shm::{self, Channel, RawEvent, Shm};
use crate::types::{
    GuiSize, GuiState, ParamInfo, PluginEvent, PluginInfo, Status, Transport, MAX_AUX_OUTPUTS,
};
use crate::wire::{read_frame, write_frame, Request, Response};

/// Longest plugin latency we delay the dry signal by.
const MAX_PLUGIN_LATENCY: u32 = 1 << 21;

/// How to start a host process.
#[derive(Clone, Debug)]
pub struct HostCommand {
    pub program: PathBuf,
    /// Arguments placed before the host's own, for an executable that runs the
    /// host as a subcommand.
    pub args: Vec<OsString>,
}

impl HostCommand {
    /// Run `program`, such as the `mm-plugin-host` binary.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// For a live audio callback: processing never waits. Plugin audio arrives
    /// `latency` frames late, and a block the host has not finished is replaced
    /// by the dry signal. `latency` must be at least the callback size.
    Realtime { latency: usize },
    /// For rendering: processing waits for the host, so the boundary adds no
    /// latency. Never use this on an audio callback.
    Offline { timeout: Duration },
}

#[derive(Clone, Debug)]
pub struct Config {
    pub sample_rate: f64,
    /// Largest block the host process is asked to process.
    pub max_block: usize,
    pub mode: Mode,
    /// How long loading may take.
    pub load_timeout: Duration,
    /// How long a control request such as saving state may take.
    pub request_timeout: Duration,
    /// How long the host may make no progress on pending audio before it is
    /// killed.
    pub hang_timeout: Duration,
}

impl Config {
    pub fn realtime(sample_rate: f64, max_block: usize) -> Self {
        Self {
            sample_rate,
            max_block,
            mode: Mode::Realtime { latency: max_block },
            load_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(5),
            hang_timeout: Duration::from_secs(2),
        }
    }

    pub fn offline(sample_rate: f64, max_block: usize) -> Self {
        Self {
            mode: Mode::Offline {
                timeout: Duration::from_secs(10),
            },
            ..Self::realtime(sample_rate, max_block)
        }
    }
}

const RUNNING: u8 = 0;
const CRASHED: u8 = 1;
const HUNG: u8 = 2;
const STOPPED: u8 = 3;

/// State only the thread holding `busy` touches.
struct AudioState {
    /// Frames processed so far.
    pos: u64,
    /// Frames of the latest block, for the taps of its other outputs.
    last: usize,
    /// Whether the plugin's output was used for the latest block.
    heard: bool,
    /// Ring of the input, for the dry signal.
    dry_l: Vec<f32>,
    dry_r: Vec<f32>,
}

struct Shared {
    shm: Shm,
    status: AtomicU8,
    bypass: AtomicBool,
    late_blocks: AtomicU64,
    dropped_events: AtomicU64,
    busy: AtomicBool,
    state: UnsafeCell<AudioState>,
    max_block: usize,
    /// Whether the plugin has a sidechain input to fill.
    sidechain: bool,
    /// Frames of delay added by crossing processes.
    pipeline: usize,
    offline: Option<Duration>,
}

// SAFETY: `state` is only reached while holding `busy`; the rest is atomics and
// shared memory accessed under the protocol in `shm`.
unsafe impl Sync for Shared {}

impl Shared {
    fn status(&self) -> Status {
        match self.status.load(Ordering::Acquire) {
            RUNNING => Status::Running,
            CRASHED => Status::Crashed,
            HUNG => Status::Hung,
            _ => Status::Stopped,
        }
    }

    /// What the plugin reports now.
    fn plugin_latency(&self) -> usize {
        let frames = self.shm.header().latency.load(Ordering::Acquire);
        frames.min(MAX_PLUGIN_LATENCY) as usize
    }

    /// Leave `Running`. The first reason wins.
    fn fail(&self, status: u8) {
        if self
            .status
            .compare_exchange(RUNNING, status, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            // Release an offline render waiting for output.
            shm::wake(&self.shm.header().done_bell);
        }
    }

    /// Run `f` with the audio state, unless another thread is using it.
    fn with_state<R>(&self, f: impl FnOnce(&mut AudioState) -> R) -> Option<R> {
        if self.busy.swap(true, Ordering::Acquire) {
            return None;
        }
        // SAFETY: `busy` was false and is now ours.
        let result = f(unsafe { &mut *self.state.get() });
        self.busy.store(false, Ordering::Release);
        Some(result)
    }

    fn process_block(
        &self,
        state: &mut AudioState,
        in_l: &[f32],
        in_r: &[f32],
        key: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        let n = out_l.len();
        let start = state.pos;
        let end = start + n as u64;
        state.pos = end;

        let mask = state.dry_l.len() - 1;
        for i in 0..n {
            let slot = (start as usize).wrapping_add(i) & mask;
            state.dry_l[slot] = in_l[i];
            state.dry_r[slot] = in_r[i];
        }

        let header = self.shm.header();
        let mut wet = self.status.load(Ordering::Acquire) == RUNNING;
        if wet {
            let done = header.done.load(Ordering::Acquire);
            if end.saturating_sub(done) > self.shm.capacity() as u64 {
                // Writing would overwrite input the host has not read.
                self.fail(HUNG);
                wet = false;
            } else {
                self.shm.write(Channel::InL, start, in_l);
                self.shm.write(Channel::InR, start, in_r);
                if self.sidechain {
                    match key {
                        Some((l, r)) => {
                            self.shm.write(Channel::KeyL, start, l);
                            self.shm.write(Channel::KeyR, start, r);
                        }
                        None => {
                            self.shm.fill(Channel::KeyL, start, n);
                            self.shm.fill(Channel::KeyR, start, n);
                        }
                    }
                }
                header.written.store(end, Ordering::Release);
                shm::wake(&header.doorbell);
            }
        }

        // Frames before the pipeline has filled are silent.
        let silent = (self.pipeline as u64).saturating_sub(start).min(n as u64) as usize;
        let need = end.saturating_sub(self.pipeline as u64);
        if wet {
            if let Some(timeout) = self.offline {
                self.wait_for(need, timeout);
                wet = self.status.load(Ordering::Acquire) == RUNNING;
            }
        }
        let ready = wet && header.done.load(Ordering::Acquire) >= need;
        if wet && !ready {
            self.late_blocks.fetch_add(1, Ordering::Relaxed);
        }

        state.heard = ready && !self.bypass.load(Ordering::Relaxed);
        if state.heard {
            out_l[..silent].fill(0.0);
            out_r[..silent].fill(0.0);
            if silent < n {
                let from = start + silent as u64 - self.pipeline as u64;
                self.shm.read(Channel::OutL, from, &mut out_l[silent..]);
                self.shm.read(Channel::OutR, from, &mut out_r[silent..]);
            }
        } else {
            // A plugin that lengthens its latency further than the ring holds
            // gets a dry signal that is early.
            let delay = (self.pipeline + self.plugin_latency()).min(mask + 1 - n) as u64;
            for i in 0..n {
                let (l, r) = match (start + i as u64).checked_sub(delay) {
                    Some(k) => (
                        state.dry_l[k as usize & mask],
                        state.dry_r[k as usize & mask],
                    ),
                    None => (0.0, 0.0),
                };
                out_l[i] = l;
                out_r[i] = r;
            }
        }
    }

    /// Offline only: block until the host has processed `frames`.
    fn wait_for(&self, frames: u64, timeout: Duration) {
        let header = self.shm.header();
        let deadline = Instant::now() + timeout;
        loop {
            let seen = header.done_bell.load(Ordering::Acquire);
            if header.done.load(Ordering::Acquire) >= frames
                || self.status.load(Ordering::Acquire) != RUNNING
            {
                return;
            }
            if Instant::now() >= deadline {
                self.fail(HUNG);
                return;
            }
            shm::wait(&header.done_bell, seen, Duration::from_millis(10));
        }
    }
}

/// The audio side of a plugin. Every method is real-time safe (except that
/// [`Mode::Offline`] processing waits). Clones share one stream, so a new render
/// graph can carry on where the old one stopped; only one thread may process at
/// a time, and a second one gets the input passed through.
#[derive(Clone)]
pub struct PluginProcessor {
    shared: Arc<Shared>,
}

impl PluginProcessor {
    /// Process one stereo block. All four slices must have the same length.
    pub fn process(&self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        self.run(in_l, in_r, None, out_l, out_r);
    }

    /// [`Self::process`] with a signal for the plugin's sidechain input, the
    /// same length as the rest. A plugin without one ignores it.
    pub fn process_keyed(
        &self,
        in_l: &[f32],
        in_r: &[f32],
        key_l: &[f32],
        key_r: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        assert!(key_l.len() == out_l.len() && key_r.len() == out_l.len());
        self.run(in_l, in_r, Some((key_l, key_r)), out_l, out_r);
    }

    fn run(
        &self,
        in_l: &[f32],
        in_r: &[f32],
        key: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        let n = out_l.len();
        assert!(in_l.len() == n && in_r.len() == n && out_r.len() == n);
        let shared = &*self.shared;
        let ran = shared.with_state(|state| {
            let step = shared.max_block;
            let mut at = 0;
            while at < n {
                let end = n.min(at + step);
                shared.process_block(
                    state,
                    &in_l[at..end],
                    &in_r[at..end],
                    key.map(|(l, r)| (&l[at..end], &r[at..end])),
                    &mut out_l[at..end],
                    &mut out_r[at..end],
                );
                at = end;
            }
            state.last = n;
        });
        if ran.is_none() {
            out_l.copy_from_slice(in_l);
            out_r.copy_from_slice(in_r);
        }
    }

    /// Output port `port` after the main one (an index into
    /// [`PluginInfo::aux_outputs`]) for the latest `out_l.len()` frames given
    /// to [`Self::process`], however many calls that took. Silent for frames
    /// the plugin has not answered, and while it is bypassed. Real-time safe;
    /// call it after processing, from the same thread.
    pub fn read_output(&self, port: usize, out_l: &mut [f32], out_r: &mut [f32]) {
        out_l.fill(0.0);
        out_r.fill(0.0);
        let shared = &*self.shared;
        if port >= MAX_AUX_OUTPUTS || shared.bypass.load(Ordering::Relaxed) {
            return;
        }
        let n = out_l.len().min(out_r.len());
        shared.with_state(|state| {
            if shared.status() != Status::Running {
                return;
            }
            // Output frame `k` answers input frame `k`, `pipeline` later.
            let pipeline = shared.pipeline as u64;
            let end = state.pos.saturating_sub(pipeline);
            let from = state.pos.saturating_sub(pipeline + n as u64);
            let silent = n - (end - from) as usize;
            let done = shared.shm.header().done.load(Ordering::Acquire);
            let have = done.min(end).saturating_sub(from) as usize;
            let shm = &shared.shm;
            shm.read(
                Channel::Aux(port, 0),
                from,
                &mut out_l[silent..silent + have],
            );
            shm.read(
                Channel::Aux(port, 1),
                from,
                &mut out_r[silent..silent + have],
            );
        });
    }

    /// Hand `f` the MIDI the plugin has sent for the latest block given to
    /// [`Self::process`], each with its frame in that block's output. What
    /// arrives late is given at frame 0 of the next call, so that no note is
    /// left on. Real-time safe; call it after processing, from the same thread.
    pub fn take_midi(&self, mut f: impl FnMut(usize, [u8; 3])) {
        let shared = &*self.shared;
        shared.with_state(|state| {
            let pipeline = shared.pipeline as u64;
            let start = state.pos.saturating_sub(state.last as u64);
            while let Some(raw) = shared.shm.pop_output(state.pos.saturating_sub(pipeline)) {
                if let Some(PluginEvent::Midi(data)) = raw.event() {
                    let at = (raw.frame + pipeline).saturating_sub(start);
                    f((at as usize).min(state.last.saturating_sub(1)), data);
                }
            }
        });
    }

    /// Whether the latest block came from the plugin rather than standing in
    /// for it. False once it has crashed or hung, or is bypassed or late.
    pub fn heard(&self) -> bool {
        self.shared.with_state(|state| state.heard) == Some(true)
    }

    /// Queue an event `offset` frames after the start of the next block. Events
    /// must be queued in frame order.
    pub fn push_event(&self, offset: usize, event: PluginEvent) {
        let shared = &*self.shared;
        if shared.status.load(Ordering::Acquire) != RUNNING {
            return;
        }
        let pushed = shared.with_state(|state| {
            shared
                .shm
                .push_event(RawEvent::new(state.pos + offset as u64, event))
        });
        if pushed != Some(true) {
            shared.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Say where the song is, `offset` frames after the start of the next
    /// block. The plugin is told this from that frame on and works out the
    /// frames that follow from the tempo, until the next call. Queued in frame
    /// order with the other events.
    pub fn push_transport(&self, offset: usize, at: &Transport) {
        self.push_event(
            offset,
            PluginEvent::Tempo {
                bpm: at.tempo,
                playing: at.playing,
                numerator: at.numerator,
                denominator: at.denominator,
            },
        );
        self.push_event(offset, PluginEvent::Beats(at.beats));
        if let Some(bar) = at.bar {
            self.push_event(
                offset,
                PluginEvent::Bar {
                    number: bar.number,
                    start: bar.start,
                },
            );
        }
        self.push_event(offset, PluginEvent::Seconds(at.seconds));
    }

    /// Pass the dry signal, delayed by [`Self::latency`], while still feeding
    /// the plugin.
    pub fn set_bypass(&self, bypass: bool) {
        self.shared.bypass.store(bypass, Ordering::Relaxed);
    }

    /// Total frames of delay from input to output: the process boundary plus
    /// what the plugin reports.
    pub fn latency(&self) -> usize {
        self.shared.pipeline + self.shared.plugin_latency()
    }

    /// Frames the plugin says it goes on sounding after its input stops;
    /// `u32::MAX` means for ever. Real-time safe, as is [`Self::latency`];
    /// both can change while the plugin runs.
    pub fn tail(&self) -> u32 {
        self.shared.shm.header().tail.load(Ordering::Acquire)
    }

    pub fn status(&self) -> Status {
        self.shared.status()
    }

    /// Blocks replaced by the dry signal because the host was not done.
    pub fn late_blocks(&self) -> u64 {
        self.shared.late_blocks.load(Ordering::Relaxed)
    }

    pub fn dropped_events(&self) -> u64 {
        self.shared.dropped_events.load(Ordering::Relaxed)
    }
}

struct Control {
    stdin: ChildStdin,
    replies: Receiver<io::Result<(Response, Vec<u8>)>>,
}

/// What the supervisor thread and the control thread share.
struct Process {
    child: Mutex<Child>,
    /// When the request in flight counts as hung.
    deadline: Mutex<Option<Instant>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Process {
    fn spawn(command: &HostCommand) -> Result<(Arc<Self>, Control)> {
        let mut child = command
            .command()
            .arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting {}", command.program.display()))?;
        let stdin = child.stdin.take().context("no stdin")?;
        let mut stdout = child.stdout.take().context("no stdout")?;
        let (tx, replies) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("mm-plugin-replies".into())
            .spawn(move || loop {
                let frame = read_frame::<Response>(&mut stdout);
                let failed = frame.is_err();
                if tx.send(frame).is_err() || failed {
                    break;
                }
            })?;
        let process = Arc::new(Self {
            child: Mutex::new(child),
            deadline: Mutex::new(None),
        });
        Ok((process, Control { stdin, replies }))
    }

    fn kill(&self) {
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn exchange(
    control: &mut Control,
    request: &Request,
    blob: &[u8],
    timeout: Duration,
) -> std::result::Result<(Response, Vec<u8>), u8> {
    if write_frame(&mut control.stdin, request, blob).is_err() {
        return Err(CRASHED);
    }
    // The supervisor kills a hung host at `timeout`; this is the backstop.
    match control
        .replies
        .recv_timeout(timeout + Duration::from_secs(1))
    {
        Ok(Ok(reply)) => Ok(reply),
        Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => Err(CRASHED),
        Err(RecvTimeoutError::Timeout) => Err(HUNG),
    }
}

/// A plugin running in its own process. Dropping it kills the process; clones of
/// its [`PluginProcessor`] then pass the dry signal.
///
/// These methods block, so call them from an ordinary thread.
pub struct Plugin {
    control: Mutex<Control>,
    process: Arc<Process>,
    processor: PluginProcessor,
    info: PluginInfo,
    request_timeout: Duration,
    stop: Arc<AtomicBool>,
    supervisor: Option<JoinHandle<()>>,
    pid: u32,
}

impl Plugin {
    /// Start a host process and load plugin `id` from the `.clap` file `path`.
    pub fn load(command: &HostCommand, path: &Path, id: &str, config: &Config) -> Result<Self> {
        if config.max_block == 0 || config.max_block > 1 << 20 {
            bail!("unsupported block size {}", config.max_block);
        }
        let (pipeline, offline) = match config.mode {
            Mode::Realtime { latency } => {
                if latency > 1 << 20 {
                    bail!("unsupported latency {latency}");
                }
                (latency, None)
            }
            Mode::Offline { timeout } => (0, Some(timeout)),
        };
        let capacity = ((pipeline + config.max_block) * 4)
            .max(1 << 16)
            .next_power_of_two();
        let (shm, shm_path) = Shm::create(capacity).context("creating shared memory")?;

        let loaded = (|| {
            let (process, mut control) = Process::spawn(command)?;
            let request = Request::Load {
                path: path.to_path_buf(),
                id: id.to_string(),
                sample_rate: config.sample_rate,
                max_block: config.max_block as u32,
                shm: shm_path.clone(),
                offline: offline.is_some(),
            };
            // No supervisor yet, so the timeout here is ours alone.
            let reply = match write_frame(&mut control.stdin, &request, &[]) {
                Ok(()) => control.replies.recv_timeout(config.load_timeout),
                Err(e) => Ok(Err(e)),
            };
            match reply {
                Ok(Ok((Response::Loaded(info), _))) => Ok((process, control, info)),
                other => {
                    process.kill();
                    Err(match other {
                        Ok(Ok((Response::Error(e), _))) => anyhow!("{e}"),
                        Err(RecvTimeoutError::Timeout) => anyhow!("plugin hung while loading"),
                        _ => anyhow!("plugin host exited while loading"),
                    })
                }
            }
        })();
        // The host has the region mapped by now, or never will.
        let _ = std::fs::remove_file(&shm_path);
        let (process, control, info): (Arc<Process>, Control, PluginInfo) = loaded?;

        let plugin_latency = info.latency.min(MAX_PLUGIN_LATENCY) as usize;
        // Room for the latency to grow while running.
        let dry = (pipeline + plugin_latency + config.max_block)
            .max(1 << 16)
            .next_power_of_two();
        let shared = Arc::new(Shared {
            shm,
            status: AtomicU8::new(RUNNING),
            bypass: AtomicBool::new(false),
            late_blocks: AtomicU64::new(0),
            dropped_events: AtomicU64::new(0),
            busy: AtomicBool::new(false),
            state: UnsafeCell::new(AudioState {
                pos: 0,
                last: 0,
                heard: false,
                dry_l: vec![0.0; dry],
                dry_r: vec![0.0; dry],
            }),
            max_block: config.max_block,
            sidechain: info.sidechain_inputs > 0,
            pipeline,
            offline,
        });
        let pid = lock(&process.child).id();
        let stop = Arc::new(AtomicBool::new(false));
        let supervisor = std::thread::Builder::new()
            .name("mm-plugin-supervisor".into())
            .spawn({
                let (shared, process, stop) = (shared.clone(), process.clone(), stop.clone());
                let hang_timeout = config.hang_timeout;
                move || supervise(&shared, &process, &stop, hang_timeout)
            })?;
        Ok(Self {
            control: Mutex::new(control),
            process,
            processor: PluginProcessor { shared },
            info,
            request_timeout: config.request_timeout,
            stop,
            supervisor: Some(supervisor),
            pid,
        })
    }

    pub fn processor(&self) -> PluginProcessor {
        self.processor.clone()
    }

    pub fn info(&self) -> &PluginInfo {
        &self.info
    }

    pub fn status(&self) -> Status {
        self.processor.status()
    }

    /// The host process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    fn request(&self, request: Request, blob: &[u8]) -> Result<(Response, Vec<u8>)> {
        let mut control = lock(&self.control);
        if self.status() != Status::Running {
            bail!("the plugin host is not running ({:?})", self.status());
        }
        *lock(&self.process.deadline) = Some(Instant::now() + self.request_timeout);
        let reply = exchange(&mut control, &request, blob, self.request_timeout);
        *lock(&self.process.deadline) = None;
        match reply {
            Ok((Response::Error(e), _)) => bail!("{e}"),
            Ok(reply) => Ok(reply),
            Err(status) => {
                // A crash and a kill by the supervisor look alike from here;
                // the supervisor has already recorded a hang.
                self.processor.shared.fail(status);
                self.process.kill();
                bail!("the plugin host is not running ({:?})", self.status())
            }
        }
    }

    pub fn params(&self) -> Result<Vec<ParamInfo>> {
        match self.request(Request::Params, &[])?.0 {
            Response::Params(params) => Ok(params),
            other => bail!("unexpected reply {other:?}"),
        }
    }

    /// Set a parameter. It has reached the plugin when this returns.
    pub fn set_param(&self, id: u32, value: f64) -> Result<()> {
        self.request(Request::SetParam { id, value }, &[])?;
        Ok(())
    }

    pub fn save_state(&self) -> Result<Vec<u8>> {
        Ok(self.request(Request::SaveState, &[])?.1)
    }

    pub fn load_state(&self, state: &[u8]) -> Result<()> {
        self.request(Request::LoadState, state)?;
        Ok(())
    }

    /// Bring the latency and tail up to date after [`Self::load_state`] or
    /// [`Self::set_param`], by running silence through the plugin and then
    /// resetting it. Does nothing once audio has been sent: a running plugin
    /// reports changes by itself. Call it once, after all the restoring: a
    /// plugin's free-running oscillators may remember the silence, so the same
    /// calls give the same render.
    pub fn settle(&self) -> Result<()> {
        self.request(Request::Settle, &[])?;
        Ok(())
    }

    /// Put the plugin's window inside the X11 window `parent`, and give the
    /// size it wants to be. The caller owns `parent` and keeps it until
    /// [`Self::close_gui`].
    pub fn open_gui(&self, parent: u64) -> Result<GuiSize> {
        self.gui_size(Request::GuiOpen { parent })
    }

    /// Say that the parent window has a new size; gives the size the plugin
    /// took.
    pub fn resize_gui(&self, width: u32, height: u32) -> Result<GuiSize> {
        self.gui_size(Request::GuiResize { width, height })
    }

    pub fn close_gui(&self) -> Result<()> {
        self.request(Request::GuiClose, &[])?;
        Ok(())
    }

    /// What the window has done since the last call.
    pub fn poll_gui(&self) -> Result<GuiState> {
        match self.request(Request::GuiPoll, &[])?.0 {
            Response::GuiState(state) => Ok(state),
            other => bail!("unexpected reply {other:?}"),
        }
    }

    fn gui_size(&self, request: Request) -> Result<GuiSize> {
        match self.request(request, &[])?.0 {
            Response::Gui(size) => Ok(size),
            other => bail!("unexpected reply {other:?}"),
        }
    }

    /// Total latency in frames; see [`PluginProcessor::latency`].
    pub fn latency(&self) -> usize {
        self.processor.latency()
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.processor.shared.fail(STOPPED);
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.supervisor.take() {
            let _ = thread.join();
        }
        self.process.kill();
    }
}

/// Watch for the host exiting, or making no progress on pending work.
fn supervise(shared: &Shared, process: &Process, stop: &AtomicBool, hang_timeout: Duration) {
    let header = shared.shm.header();
    let mut last_done = 0;
    let mut since = Instant::now();
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(5));
        if !matches!(lock(&process.child).try_wait(), Ok(None)) {
            shared.fail(CRASHED);
            return;
        }
        let now = Instant::now();
        let done = header.done.load(Ordering::Acquire);
        if header.written.load(Ordering::Acquire) <= done || done != last_done {
            last_done = done;
            since = now;
        }
        let stuck = now.duration_since(since) > hang_timeout;
        let overdue = lock(&process.deadline).is_some_and(|d| now > d);
        if stuck || overdue {
            shared.fail(HUNG);
        }
        if shared.status() != Status::Running {
            process.kill();
            return;
        }
    }
}
