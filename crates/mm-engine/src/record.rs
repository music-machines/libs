//! Recording: an allocation-free input callback feeding a disk-writer thread.
//!
//! ```text
//! audio thread (InputProcessor::process)        writer thread               control thread
//! ---------------------------------------       -------------               --------------
//! select channels, meter, monitor tap           drain ring -> WAV file      Recorder::start / stop
//! push frames into a lock-free ring        -->  insert silence for gaps     (state machine in atomics)
//! ring full? drop the block, log a Gap     -->  finalize file on stop  -->  asset store / Take result
//! ```
//!
//! The audio thread never allocates, locks, blocks or touches the disk. Start
//! and stop are an atomic state machine that it acknowledges at its next
//! callback. Samples dropped because the writer fell behind are counted, and the
//! file keeps its timing by getting silence in their place.
//!
//! Nothing here depends on a device: tests and tools can feed
//! [`InputProcessor::process`] directly, and [`crate::input`] connects it to cpal.

use std::collections::VecDeque;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use mm_media::{AssetId, AssetStore};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::live::Transport;

const IDLE: u32 = 0;
const ARMED: u32 = 1;
const RECORDING: u32 = 2;
const STOPPING: u32 = 3;

/// Which device channels end up in the recording. Indices are zero-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordChannels {
    /// One channel, written as a mono file.
    Mono(u16),
    /// Two channels, written as a stereo file. Using the same index twice
    /// duplicates a mono microphone onto both sides.
    Stereo(u16, u16),
}

impl RecordChannels {
    /// Mono for a one-channel device, otherwise the first two channels.
    pub fn auto(device_channels: u16) -> Self {
        if device_channels <= 1 {
            Self::Mono(0)
        } else {
            Self::Stereo(0, 1)
        }
    }

    /// Channels in the written file.
    pub fn count(self) -> u16 {
        match self {
            Self::Mono(_) => 1,
            Self::Stereo(..) => 2,
        }
    }

    fn pair(self) -> (u16, u16) {
        match self {
            Self::Mono(c) => (c, c),
            Self::Stereo(l, r) => (l, r),
        }
    }
}

/// When a recording begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartAt {
    /// At the first frame of the next input callback.
    Now,
    /// On the exact frame where the timeline reaches this position (punch-in).
    /// If the timeline is already past it, recording starts immediately and
    /// [`Take::start_frame`] reports where it really began.
    ///
    /// The timeline is the attached [`Transport`] position, or, without one,
    /// the number of input frames seen since the processor was created.
    Frame(u64),
}

pub struct RecorderConfig {
    /// `None` picks [`RecordChannels::auto`].
    pub channels: Option<RecordChannels>,
    /// Ring buffer between the audio thread and the writer, in seconds.
    pub ring_seconds: f32,
    /// Directory for take files. Created if missing.
    pub dir: PathBuf,
    /// If set, each finished take is moved into this store and gets an id.
    pub store: Option<Arc<AssetStore>>,
    /// Timeline used for [`StartAt::Frame`] and [`Take::start_frame`].
    pub transport: Option<Arc<Transport>>,
    /// Initial state of input monitoring.
    pub monitor: bool,
}

impl RecorderConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            channels: None,
            ring_seconds: 4.0,
            dir: dir.into(),
            store: None,
            transport: None,
            monitor: false,
        }
    }
}

/// A finished recording.
#[derive(Clone, Debug)]
pub struct Take {
    /// The WAV file (32-bit float). Inside the asset store if one was given.
    pub path: PathBuf,
    /// Set when the take was stored.
    pub asset: Option<AssetId>,
    /// Timeline position of the first recorded frame.
    pub start_frame: u64,
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// Frames lost because the writer could not keep up. They were replaced
    /// with silence, so `frames` and the timing are still right.
    pub dropped_frames: u64,
}

/// Counters the audio thread updates and other threads read.
#[derive(Default)]
pub struct InputStats {
    pub callbacks: AtomicU64,
    pub frames: AtomicU64,
    /// Input frames not recorded because the ring buffer was full.
    pub dropped_frames: AtomicU64,
    /// Callback blocks affected by that.
    pub dropped_blocks: AtomicU64,
    /// Frames not monitored because nobody was draining the monitor tap.
    pub monitor_dropped_frames: AtomicU64,
    /// Stream errors reported by the device, which include xruns.
    pub device_errors: AtomicU64,
    /// Frames of the current take (including dropped ones) so far.
    pub take_frames: AtomicU64,
    peak_bits: AtomicU32,
}

impl InputStats {
    /// Largest absolute sample since the last call, over all device channels.
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak_bits.swap(0, Ordering::Relaxed))
    }

    fn note_peak(&self, peak: f32) {
        // Non-negative floats order the same as their bit patterns.
        self.peak_bits.fetch_max(peak.to_bits(), Ordering::Relaxed);
    }
}

struct Shared {
    state: AtomicU32,
    start_mode: AtomicU32, // 0 = now, 1 = frame
    start_target: AtomicU64,
    take_start: AtomicU64,
    take_dropped: AtomicU64,
    monitor: AtomicBool,
    stats: Arc<InputStats>,
}

#[derive(Clone, Copy)]
struct Gap {
    /// Take frame (counting earlier gaps) where the lost frames belong.
    at: u64,
    frames: u64,
}

/// Audio-thread end. Call [`process`](Self::process) from the input callback.
pub struct InputProcessor {
    shared: Arc<Shared>,
    transport: Option<Arc<Transport>>,
    device_channels: usize,
    left: usize,
    right: usize,
    rec_channels: usize,
    ring: Producer<f32>,
    gaps: Producer<Gap>,
    monitor_ring: Producer<f32>,
    clock: u64,
    recording: bool,
    take_frames: u64,
    take_dropped: u64,
    gap: Option<Gap>,
}

impl InputProcessor {
    /// Handle one interleaved input buffer. Does not allocate, lock or block.
    pub fn process(&mut self, input: &[f32]) {
        let ch = self.device_channels;
        let frames = input.len() / ch;
        self.shared.stats.callbacks.fetch_add(1, Ordering::Relaxed);
        self.shared
            .stats
            .frames
            .fetch_add(frames as u64, Ordering::Relaxed);

        let timeline = self.transport.as_ref().map_or(self.clock, |t| t.position());
        self.clock += frames as u64;

        self.shared
            .stats
            .note_peak(input.iter().fold(0.0f32, |m, s| m.max(s.abs())));

        if self.shared.monitor.load(Ordering::Relaxed) {
            self.monitor(input, frames);
        }

        // Acknowledge start and stop requests.
        let mut offset = 0usize;
        let mut state = self.shared.state.load(Ordering::Acquire);
        if self.recording && state != RECORDING {
            // Stop requested, or the controller gave up waiting for us.
            self.finish();
        }
        if state == STOPPING {
            self.shared.state.store(IDLE, Ordering::Release);
            state = IDLE;
        }
        let counting_in = self
            .transport
            .as_ref()
            .is_some_and(|t| t.count_in_remaining() > 0);
        if state == ARMED && !counting_in {
            let target = match self.shared.start_mode.load(Ordering::Relaxed) {
                0 => Some(timeline),
                _ => {
                    let f = self.shared.start_target.load(Ordering::Relaxed);
                    (f < timeline + frames as u64).then_some(f)
                }
            };
            if let Some(at) = target {
                let begin = at.max(timeline);
                if self
                    .shared
                    .state
                    .compare_exchange(ARMED, RECORDING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    self.recording = true;
                    self.take_frames = 0;
                    self.take_dropped = 0;
                    self.gap = None;
                    offset = (begin - timeline) as usize;
                    self.shared.take_start.store(begin, Ordering::Relaxed);
                }
            }
        }

        if self.recording {
            self.record(input, offset, frames);
            self.shared
                .stats
                .take_frames
                .store(self.take_frames, Ordering::Relaxed);
        }
    }

    fn monitor(&mut self, input: &[f32], frames: usize) {
        let need = frames * 2;
        let Ok(chunk) = self.monitor_ring.write_chunk_uninit(need) else {
            self.shared
                .stats
                .monitor_dropped_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            return;
        };
        let (l, r) = (self.left, self.right);
        let ch = self.device_channels;
        chunk.fill_from_iter((0..frames).flat_map(|f| [input[f * ch + l], input[f * ch + r]]));
    }

    fn record(&mut self, input: &[f32], from: usize, frames: usize) {
        let n = (frames - from) as u64;
        let samples = (frames - from) * self.rec_channels;
        let room = self.ring.slots() >= samples && (self.gap.is_none() || self.gaps.slots() > 0);
        if room {
            if let Some(gap) = self.gap.take() {
                let _ = self.gaps.push(gap);
            }
            if let Ok(chunk) = self.ring.write_chunk_uninit(samples) {
                let (l, r, mono) = (self.left, self.right, self.rec_channels == 1);
                let ch = self.device_channels;
                chunk.fill_from_iter((from..frames).flat_map(move |f| {
                    let pair = [input[f * ch + l], input[f * ch + r]];
                    pair.into_iter().take(if mono { 1 } else { 2 })
                }));
            }
        } else {
            let at = self.take_frames;
            match &mut self.gap {
                Some(g) => g.frames += n,
                None => self.gap = Some(Gap { at, frames: n }),
            }
            self.take_dropped += n;
            self.shared
                .take_dropped
                .store(self.take_dropped, Ordering::Relaxed);
            let stats = &self.shared.stats;
            stats.dropped_frames.fetch_add(n, Ordering::Relaxed);
            stats.dropped_blocks.fetch_add(1, Ordering::Relaxed);
        }
        self.take_frames += n;
    }

    /// Close the take on the audio thread: hand over the last gap and totals.
    fn finish(&mut self) {
        if let Some(gap) = self.gap.take() {
            let _ = self.gaps.push(gap);
        }
        self.shared
            .stats
            .take_frames
            .store(self.take_frames, Ordering::Relaxed);
        self.recording = false;
    }
}

/// Reads the monitored input so an output callback can mix it in.
///
/// Monitoring is off by default; [`Recorder::set_monitor`] switches it. The tap
/// always carries a stereo pair taken from the recorded channels.
pub struct MonitorTap {
    ring: Consumer<f32>,
    /// Frames beyond this are skipped so latency cannot build up.
    max_frames: usize,
}

impl MonitorTap {
    /// Add the monitored input to an interleaved output buffer. Real-time safe.
    /// Mono outputs get the average of left and right; outputs with more than
    /// two channels get it on the first two.
    pub fn mix_into(&mut self, out: &mut [f32], out_channels: usize) {
        let want = out.len() / out_channels;
        let have = self.ring.slots() / 2;
        // Keep only the newest frames if the producer ran ahead.
        for _ in 0..have.saturating_sub(want.max(self.max_frames)) * 2 {
            let _ = self.ring.pop();
        }
        for frame in out.chunks_mut(out_channels).take(want) {
            let (Ok(l), Ok(r)) = (self.ring.pop(), self.ring.pop()) else {
                break;
            };
            if out_channels == 1 {
                frame[0] += (l + r) * 0.5;
            } else {
                frame[0] += l;
                frame[1] += r;
            }
        }
    }
}

enum Cmd {
    Begin {
        path: PathBuf,
        channels: u16,
        sample_rate: u32,
        reply: Sender<Result<()>>,
    },
    End(Sender<Result<u64>>),
}

/// Control-thread end: start and stop takes.
pub struct Recorder {
    shared: Arc<Shared>,
    cmd: Option<Sender<Cmd>>,
    writer: Option<JoinHandle<()>>,
    monitor_tap: Option<MonitorTap>,
    sample_rate: u32,
    channels: RecordChannels,
    dir: PathBuf,
    store: Option<Arc<AssetStore>>,
    takes: u32,
    current: Option<PathBuf>,
}

impl Recorder {
    /// Create the control end and the audio-thread end for a device (or a test
    /// source) with the given rate and channel count.
    pub fn new(
        cfg: RecorderConfig,
        sample_rate: u32,
        device_channels: u16,
    ) -> Result<(Recorder, InputProcessor)> {
        let channels = cfg
            .channels
            .unwrap_or_else(|| RecordChannels::auto(device_channels));
        let (left, right) = channels.pair();
        if left >= device_channels || right >= device_channels {
            bail!("device has {device_channels} input channel(s); cannot record {channels:?}");
        }
        if sample_rate == 0 || device_channels == 0 {
            bail!("invalid input format");
        }
        std::fs::create_dir_all(&cfg.dir)
            .with_context(|| format!("creating {}", cfg.dir.display()))?;

        let rec_ch = channels.count() as usize;
        let ring_frames = ((cfg.ring_seconds.max(0.05) * sample_rate as f32) as usize).max(64);
        let (ring, ring_rx) = RingBuffer::<f32>::new(ring_frames * rec_ch);
        let (gaps, gaps_rx) = RingBuffer::<Gap>::new(1024);
        let monitor_frames = (sample_rate as usize / 4).max(64);
        let (monitor_ring, monitor_rx) = RingBuffer::<f32>::new(monitor_frames * 2);

        let stats = Arc::new(InputStats::default());
        let shared = Arc::new(Shared {
            state: AtomicU32::new(IDLE),
            start_mode: AtomicU32::new(0),
            start_target: AtomicU64::new(0),
            take_start: AtomicU64::new(0),
            take_dropped: AtomicU64::new(0),
            monitor: AtomicBool::new(cfg.monitor),
            stats,
        });

        let (tx, rx) = channel();
        let writer = std::thread::Builder::new()
            .name("mm-record-writer".into())
            .spawn(move || writer_loop(ring_rx, gaps_rx, rx))
            .context("starting writer thread")?;

        let processor = InputProcessor {
            shared: shared.clone(),
            transport: cfg.transport,
            device_channels: device_channels as usize,
            left: left as usize,
            right: right as usize,
            rec_channels: rec_ch,
            ring,
            gaps,
            monitor_ring,
            clock: 0,
            recording: false,
            take_frames: 0,
            take_dropped: 0,
            gap: None,
        };
        let recorder = Recorder {
            shared,
            cmd: Some(tx),
            writer: Some(writer),
            monitor_tap: Some(MonitorTap {
                ring: monitor_rx,
                max_frames: monitor_frames / 2,
            }),
            sample_rate,
            channels,
            dir: cfg.dir,
            store: cfg.store,
            takes: 0,
            current: None,
        };
        Ok((recorder, processor))
    }

    pub fn stats(&self) -> Arc<InputStats> {
        self.shared.stats.clone()
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Channels in each take.
    pub fn channels(&self) -> RecordChannels {
        self.channels
    }

    /// Switch input monitoring on or off. Takes effect at the next callback.
    pub fn set_monitor(&self, on: bool) {
        self.shared.monitor.store(on, Ordering::Relaxed);
    }

    pub fn monitor(&self) -> bool {
        self.shared.monitor.load(Ordering::Relaxed)
    }

    /// The monitor tap, to be mixed into an output callback. Returns it once.
    pub fn take_monitor_tap(&mut self) -> Option<MonitorTap> {
        self.monitor_tap.take()
    }

    /// True from [`start`](Self::start) until [`stop`](Self::stop), including
    /// while waiting for a punch-in position.
    pub fn is_active(&self) -> bool {
        self.shared.state.load(Ordering::Acquire) != IDLE
    }

    /// True once frames are actually being captured.
    pub fn is_recording(&self) -> bool {
        self.shared.state.load(Ordering::Acquire) == RECORDING
    }

    /// Begin a take. The audio thread picks it up at its next callback.
    pub fn start(&mut self, at: StartAt) -> Result<()> {
        if self.is_active() {
            bail!("already recording");
        }
        let cmd = self
            .cmd
            .as_ref()
            .ok_or_else(|| anyhow!("recorder closed"))?;
        self.takes += 1;
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = self
            .dir
            .join(format!("take-{millis}-{:04}.wav", self.takes));
        let (reply, done) = channel();
        cmd.send(Cmd::Begin {
            path: path.clone(),
            channels: self.channels.count(),
            sample_rate: self.sample_rate,
            reply,
        })
        .map_err(|_| anyhow!("writer thread has stopped"))?;
        done.recv()
            .map_err(|_| anyhow!("writer thread has stopped"))??;

        let (mode, target) = match at {
            StartAt::Now => (0, 0),
            StartAt::Frame(f) => (1, f),
        };
        self.shared.start_mode.store(mode, Ordering::Relaxed);
        self.shared.start_target.store(target, Ordering::Relaxed);
        self.shared.take_dropped.store(0, Ordering::Relaxed);
        self.shared.stats.take_frames.store(0, Ordering::Relaxed);
        self.current = Some(path);
        self.shared.state.store(ARMED, Ordering::Release);
        Ok(())
    }

    /// End the take, wait for the file to be complete, and return it. A take
    /// that was still waiting for its punch-in position comes back empty.
    ///
    /// The audio thread acknowledges the stop at its next callback, so the
    /// input callback must keep running while this waits. If it does not answer
    /// within a second (a stalled device), the take is closed anyway and may
    /// lack the frames of a trailing drop.
    pub fn stop(&mut self) -> Result<Take> {
        let path = self
            .current
            .take()
            .ok_or_else(|| anyhow!("not recording"))?;
        let state = &self.shared.state;
        loop {
            match state.load(Ordering::Acquire) {
                ARMED => {
                    if state
                        .compare_exchange(ARMED, IDLE, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        break;
                    }
                }
                RECORDING => {
                    let _ = state.compare_exchange(
                        RECORDING,
                        STOPPING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                _ => break,
            }
        }
        // Wait for the audio thread to acknowledge. If the device stalled it
        // will notice the idle state when it resumes.
        let mut waited = 0;
        while state.load(Ordering::Acquire) == STOPPING && waited < 1000 {
            std::thread::sleep(Duration::from_millis(1));
            waited += 1;
        }
        state.store(IDLE, Ordering::Release);

        let stats = &self.shared.stats;
        let frames = stats.take_frames.load(Ordering::Relaxed);
        let (reply, done) = channel();
        self.cmd
            .as_ref()
            .ok_or_else(|| anyhow!("recorder closed"))?
            .send(Cmd::End(reply))
            .map_err(|_| anyhow!("writer thread has stopped"))?;
        let written = done
            .recv()
            .map_err(|_| anyhow!("writer thread has stopped"))??;
        debug_assert!(written == frames || waited >= 1000);

        let mut take = Take {
            path,
            asset: None,
            start_frame: self.shared.take_start.load(Ordering::Relaxed),
            frames: written,
            sample_rate: self.sample_rate,
            channels: self.channels.count(),
            dropped_frames: self.shared.take_dropped.load(Ordering::Relaxed),
        };
        if let Some(store) = &self.store {
            let id = store.put_file(&take.path)?;
            let _ = std::fs::remove_file(&take.path);
            take.path = store.path(&id);
            take.asset = Some(id);
        }
        Ok(take)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.shared.state.store(IDLE, Ordering::Release);
        self.cmd = None; // the writer finalizes any open file and exits
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
    }
}

struct Open {
    wav: hound::WavWriter<BufWriter<File>>,
    channels: usize,
    written: u64,
    pending: VecDeque<Gap>,
    error: Option<String>,
}

impl Open {
    fn write(&mut self, samples: &[f32]) {
        if self.error.is_some() {
            return;
        }
        for &s in samples {
            if let Err(e) = self.wav.write_sample(s) {
                self.error = Some(e.to_string());
                return;
            }
        }
    }

    fn write_silence(&mut self, frames: u64) {
        for _ in 0..frames * self.channels as u64 {
            if self.error.is_some() {
                return;
            }
            if let Err(e) = self.wav.write_sample(0.0f32) {
                self.error = Some(e.to_string());
            }
        }
        self.written += frames;
    }

    /// Write silence for every gap that is due at the current position.
    fn flush_due_gaps(&mut self) {
        while let Some(g) = self.pending.front().copied() {
            if g.at > self.written {
                break;
            }
            self.pending.pop_front();
            self.write_silence(g.frames);
        }
    }

    fn write_data(&mut self, mut data: &[f32]) {
        let ch = self.channels;
        while !data.is_empty() {
            self.flush_due_gaps();
            let mut frames = (data.len() / ch) as u64;
            if let Some(g) = self.pending.front() {
                frames = frames.min(g.at - self.written);
            }
            let (now, rest) = data.split_at(frames as usize * ch);
            self.write(now);
            self.written += frames;
            data = rest;
        }
        self.flush_due_gaps();
    }
}

fn drain(ring: &mut Consumer<f32>, gaps: &mut Consumer<Gap>, open: &mut Option<Open>) {
    // Count the samples first, then the gaps: every gap that precedes any of
    // those samples was pushed before them, so it is already visible.
    let avail = ring.slots();
    while let Ok(g) = gaps.pop() {
        if let Some(o) = open {
            o.pending.push_back(g);
        }
    }
    if avail == 0 {
        return;
    }
    let Ok(chunk) = ring.read_chunk(avail) else {
        return;
    };
    let (a, b) = chunk.as_slices();
    if let Some(o) = open {
        o.write_data(a);
        o.write_data(b);
    }
    chunk.commit_all();
}

fn finalize(mut o: Open) -> Result<u64> {
    // Anything still pending is a gap at the very end of the take.
    while let Some(g) = o.pending.pop_front() {
        o.write_silence(g.frames);
    }
    if let Some(e) = o.error {
        bail!("writing recording: {e}");
    }
    let frames = o.written;
    o.wav.finalize().context("finalizing recording")?;
    Ok(frames)
}

fn writer_loop(mut ring: Consumer<f32>, mut gaps: Consumer<Gap>, rx: Receiver<Cmd>) {
    let mut open: Option<Open> = None;
    loop {
        drain(&mut ring, &mut gaps, &mut open);
        match rx.recv_timeout(Duration::from_millis(2)) {
            Ok(Cmd::Begin {
                path,
                channels,
                sample_rate,
                reply,
            }) => {
                let spec = hound::WavSpec {
                    channels,
                    sample_rate,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                };
                let result = hound::WavWriter::create(&path, spec)
                    .with_context(|| format!("creating {}", path.display()));
                let _ = reply.send(result.map(|wav| {
                    open = Some(Open {
                        wav,
                        channels: channels as usize,
                        written: 0,
                        pending: VecDeque::new(),
                        error: None,
                    });
                }));
            }
            Ok(Cmd::End(reply)) => {
                drain(&mut ring, &mut gaps, &mut open);
                let result = match open.take() {
                    Some(o) => finalize(o),
                    None => Err(anyhow!("no take open")),
                };
                let _ = reply.send(result);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                drain(&mut ring, &mut gaps, &mut open);
                if let Some(o) = open.take() {
                    let _ = finalize(o);
                }
                return;
            }
        }
    }
}
