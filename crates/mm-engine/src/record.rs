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
//! What plays by while no take is running can be kept too
//! ([`Recorder::set_capture`]): the audio thread puts it in a second ring, the
//! writer thread holds the last of it in memory, and [`Recorder::capture`]
//! writes the latest run of playback to files after the fact.
//!
//! Nothing here depends on a device: tests and tools can feed
//! [`InputProcessor::process`] directly, and [`crate::input`] connects it to cpal.

use std::collections::VecDeque;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use mm_media::{AssetId, AssetStore};
use rtrb::{Consumer, Producer, RingBuffer};

use crate::feed::{feed, return_feed, Feed, Feeds, MonitorFeed, ReturnFeed, MAX_FEEDS};
use crate::live::Transport;

const IDLE: u32 = 0;
const ARMED: u32 = 1;
const RECORDING: u32 = 2;
const STOPPING: u32 = 3;

/// The most device channels a recorder reads, records or monitors.
pub const MAX_CHANNELS: usize = 64;

/// One input in the monitor mix: these device channels, heard at these levels
/// on the left and right of the output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorSource {
    pub channels: RecordChannels,
    pub left: f32,
    pub right: f32,
}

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

    /// The device channels of the left and right side.
    pub fn pair(self) -> (u16, u16) {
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
    /// The most that is kept for [`Recorder::capture`], in seconds.
    pub capture_seconds: f32,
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
            capture_seconds: 120.0,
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
    channel_peaks: [AtomicU32; MAX_CHANNELS],
}

impl Default for InputStats {
    fn default() -> Self {
        Self {
            callbacks: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            dropped_blocks: AtomicU64::new(0),
            monitor_dropped_frames: AtomicU64::new(0),
            device_errors: AtomicU64::new(0),
            take_frames: AtomicU64::new(0),
            peak_bits: AtomicU32::new(0),
            channel_peaks: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }
}

impl InputStats {
    /// Largest absolute sample on one device channel since the last call for
    /// that channel. Zero for a channel the device does not have.
    pub fn take_channel_peak(&self, channel: u16) -> f32 {
        self.channel_peaks
            .get(channel as usize)
            .map_or(0.0, |p| f32::from_bits(p.swap(0, Ordering::Relaxed)))
    }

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
    /// Device channels of the take, in the order they sit in a ring frame.
    map: [AtomicU32; MAX_CHANNELS],
    map_len: AtomicU32,
    /// Device channels kept for capture, a bit each.
    capture: AtomicU64,
    /// Left and right monitor gain of each device channel, as float bits.
    monitor_gains: [[AtomicU32; 2]; MAX_CHANNELS],
    /// Frames in the latest callback, for the feeds.
    block: Arc<AtomicUsize>,
    stats: Arc<InputStats>,
}

/// The most samples kept for capture, whatever the time asked for.
const MAX_CAPTURE_SAMPLES: usize = 16 << 20;

/// One callback's worth of what was kept for capture.
#[derive(Clone, Copy)]
struct Mark {
    /// The timeline frame of its first sample.
    frame: u64,
    frames: usize,
    /// The run of playback it is from ([`Transport::runs`]).
    run: u64,
    /// The channels in each frame.
    mask: u64,
    /// Something before it was lost, so it does not follow on.
    broken: bool,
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
    map: [u16; MAX_CHANNELS],
    map_len: usize,
    ring: Producer<f32>,
    gaps: Producer<Gap>,
    monitor_ring: Producer<f32>,
    feeds: Feeds,
    capture_ring: Producer<f32>,
    marks: Producer<Mark>,
    capture_lost: bool,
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

        let mut peaks = [0.0f32; MAX_CHANNELS];
        let mut peak = 0.0f32;
        for frame in input.chunks_exact(ch) {
            for (i, s) in frame.iter().enumerate() {
                let a = s.abs();
                peak = peak.max(a);
                if let Some(p) = peaks.get_mut(i) {
                    *p = p.max(a);
                }
            }
        }
        let stats = &self.shared.stats;
        stats.note_peak(peak);
        for (held, p) in stats.channel_peaks.iter().zip(peaks).take(ch) {
            held.fetch_max(p.to_bits(), Ordering::Relaxed);
        }

        self.shared.block.store(frames, Ordering::Relaxed);
        self.feeds.update();
        let monitoring = self.shared.monitor.load(Ordering::Relaxed);
        if monitoring {
            self.monitor(input, frames);
        }
        self.feeds.write(input, ch, monitoring);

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
                    self.map_len = (self.shared.map_len.load(Ordering::Relaxed) as usize)
                        .clamp(1, MAX_CHANNELS);
                    for (to, from) in self.map.iter_mut().zip(&self.shared.map) {
                        *to = from.load(Ordering::Relaxed) as u16;
                    }
                    self.take_frames = 0;
                    self.take_dropped = 0;
                    self.gap = None;
                    offset = (begin - timeline) as usize;
                    self.shared.take_start.store(begin, Ordering::Relaxed);
                }
            }
        }

        if state == IDLE && !counting_in {
            self.keep(input, frames, timeline);
        }

        if self.recording {
            self.record(input, offset, frames);
            self.shared
                .stats
                .take_frames
                .store(self.take_frames, Ordering::Relaxed);
        }
    }

    /// Hold on to a block heard while playing, for a capture after the fact.
    fn keep(&mut self, input: &[f32], frames: usize, timeline: u64) {
        let mask = self.shared.capture.load(Ordering::Relaxed);
        let Some(transport) = self.transport.as_ref().filter(|t| t.is_playing()) else {
            return;
        };
        if mask == 0 || frames == 0 {
            return;
        }
        let run = transport.runs();
        let width = mask.count_ones() as usize;
        if self.capture_ring.slots() < frames * width || self.marks.slots() == 0 {
            self.capture_lost = true;
            return;
        }
        let Ok(chunk) = self.capture_ring.write_chunk_uninit(frames * width) else {
            return;
        };
        let mut channels = [0usize; MAX_CHANNELS];
        let mut n = 0;
        for c in 0..self.device_channels.min(MAX_CHANNELS) {
            if mask & (1 << c) != 0 {
                channels[n] = c;
                n += 1;
            }
        }
        if n != width {
            return;
        }
        let ch = self.device_channels;
        chunk.fill_from_iter((0..frames * n).map(|i| input[i / n * ch + channels[i % n]]));
        // After the samples, so they are there when the mark is read.
        let _ = self.marks.push(Mark {
            frame: timeline,
            frames,
            run,
            mask,
            broken: std::mem::take(&mut self.capture_lost),
        });
    }

    fn monitor(&mut self, input: &[f32], frames: usize) {
        // Nobody will ever hear a tap that was dropped.
        if self.monitor_ring.is_abandoned() {
            return;
        }
        let need = frames * 2;
        let Ok(chunk) = self.monitor_ring.write_chunk_uninit(need) else {
            self.shared
                .stats
                .monitor_dropped_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            return;
        };
        let ch = self.device_channels;
        // Read the mix once per callback; most channels are not in it.
        let mut mix = [(0usize, 0.0f32, 0.0f32); MAX_CHANNELS];
        let mut n = 0;
        for (c, [l, r]) in self.shared.monitor_gains.iter().enumerate().take(ch) {
            let l = f32::from_bits(l.load(Ordering::Relaxed));
            let r = f32::from_bits(r.load(Ordering::Relaxed));
            if l != 0.0 || r != 0.0 {
                mix[n] = (c, l, r);
                n += 1;
            }
        }
        chunk.fill_from_iter((0..frames).flat_map(move |f| {
            mix[..n].iter().fold([0.0f32; 2], |[a, b], &(c, l, r)| {
                let s = input[f * ch + c];
                [a + s * l, b + s * r]
            })
        }));
    }

    fn record(&mut self, input: &[f32], from: usize, frames: usize) {
        let n = (frames - from) as u64;
        let samples = (frames - from) * self.map_len;
        let room = self.ring.slots() >= samples && (self.gap.is_none() || self.gaps.slots() > 0);
        if room {
            if let Some(gap) = self.gap.take() {
                let _ = self.gaps.push(gap);
            }
            if let Ok(chunk) = self.ring.write_chunk_uninit(samples) {
                let (map, n) = (self.map, self.map_len);
                let ch = self.device_channels;
                chunk.fill_from_iter(
                    (from * n..frames * n).map(move |i| input[i / n * ch + map[i % n] as usize]),
                );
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
        /// Each file, and where its channels sit in a ring frame.
        files: Vec<(PathBuf, Vec<usize>)>,
        width: usize,
        sample_rate: u32,
        reply: Sender<Result<()>>,
    },
    End(Sender<Result<u64>>),
    /// Write the latest run kept, one file for each entry's channels, and
    /// forget it. The reply is where it starts and how long it is.
    Capture {
        files: Vec<(PathBuf, Vec<u16>)>,
        sample_rate: u32,
        reply: Sender<Result<Option<(u64, u64)>>>,
    },
    Forget,
}

/// Control-thread end: start and stop takes.
pub struct Recorder {
    shared: Arc<Shared>,
    cmd: Option<Sender<Cmd>>,
    writer: Option<JoinHandle<()>>,
    monitor_tap: Option<MonitorTap>,
    feeds: Producer<Feed>,
    ended: Consumer<Feed>,
    sample_rate: u32,
    channels: RecordChannels,
    device_channels: u16,
    dir: PathBuf,
    store: Option<Arc<AssetStore>>,
    takes: u32,
    /// The files of the running take and their channel counts.
    current: Option<Vec<(PathBuf, u16)>>,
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

        if left as usize >= MAX_CHANNELS || right as usize >= MAX_CHANNELS {
            bail!("only the first {MAX_CHANNELS} input channels can be recorded");
        }
        // Room for every channel at once, so a multitrack take gets the full time.
        let widest = (device_channels as usize).clamp(1, MAX_CHANNELS);
        let ring_frames = ((cfg.ring_seconds.max(0.05) * sample_rate as f32) as usize).max(64);
        let (ring, ring_rx) = RingBuffer::<f32>::new(ring_frames * widest);
        let (gaps, gaps_rx) = RingBuffer::<Gap>::new(1024);
        let monitor_frames = (sample_rate as usize / 4).max(64);
        let (monitor_ring, monitor_rx) = RingBuffer::<f32>::new(monitor_frames * 2);

        // The writer empties these every few milliseconds.
        let (capture_ring, capture_rx) = RingBuffer::<f32>::new(sample_rate as usize * widest);
        let (marks, marks_rx) = RingBuffer::<Mark>::new(4096);
        let history = History::new(
            (cfg.capture_seconds.max(0.0) * sample_rate as f32) as usize,
            capture_rx,
            marks_rx,
        );

        let stats = Arc::new(InputStats::default());
        let shared = Arc::new(Shared {
            state: AtomicU32::new(IDLE),
            start_mode: AtomicU32::new(0),
            start_target: AtomicU64::new(0),
            take_start: AtomicU64::new(0),
            take_dropped: AtomicU64::new(0),
            monitor: AtomicBool::new(cfg.monitor),
            map: std::array::from_fn(|_| AtomicU32::new(0)),
            map_len: AtomicU32::new(1),
            capture: AtomicU64::new(0),
            monitor_gains: std::array::from_fn(|_| [AtomicU32::new(0), AtomicU32::new(0)]),
            block: Arc::new(AtomicUsize::new(0)),
            stats,
        });
        shared.monitor_gains[left as usize][0].store(1.0f32.to_bits(), Ordering::Relaxed);
        shared.monitor_gains[right as usize][1].store(1.0f32.to_bits(), Ordering::Relaxed);

        let (feed_tx, feed_rx) = RingBuffer::new(MAX_FEEDS);
        let (ended_tx, ended_rx) = RingBuffer::new(MAX_FEEDS * 2);

        let (tx, rx) = channel();
        let writer = std::thread::Builder::new()
            .name("mm-record-writer".into())
            .spawn(move || writer_loop(ring_rx, gaps_rx, history, rx))
            .context("starting writer thread")?;

        let processor = InputProcessor {
            shared: shared.clone(),
            transport: cfg.transport,
            device_channels: device_channels as usize,
            map: [0; MAX_CHANNELS],
            map_len: 1,
            ring,
            gaps,
            monitor_ring,
            feeds: Feeds::new(feed_rx, ended_tx),
            capture_ring,
            marks,
            capture_lost: false,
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
            feeds: feed_tx,
            ended: ended_rx,
            sample_rate,
            channels,
            device_channels,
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

    /// Channels in each take made with [`start`](Self::start).
    pub fn channels(&self) -> RecordChannels {
        self.channels
    }

    /// Channels the device delivers.
    pub fn device_channels(&self) -> u16 {
        self.device_channels
    }

    /// Replace what monitoring plays: each source's device channels at its
    /// levels, summed. A mono source is heard on both sides. Until this is
    /// called the recorder's own channels are heard. Sources naming channels
    /// the device lacks are left out. Takes effect within a callback.
    pub fn set_monitor_mix(&self, sources: &[MonitorSource]) {
        let mut gains = [[0.0f32; 2]; MAX_CHANNELS];
        let have = (self.device_channels as usize).min(MAX_CHANNELS);
        for s in sources {
            let (l, r) = s.channels.pair();
            if (l as usize) < have && (r as usize) < have {
                gains[l as usize][0] += s.left;
                gains[r as usize][1] += s.right;
            }
        }
        for (held, new) in self.shared.monitor_gains.iter().zip(gains) {
            held[0].store(new[0].to_bits(), Ordering::Relaxed);
            held[1].store(new[1].to_bits(), Ordering::Relaxed);
        }
    }

    /// Keep what comes in on these device channels while playing and not
    /// recording, for [`capture`](Self::capture); none keeps nothing. Changing
    /// the channels drops what was kept. Needs a transport.
    pub fn set_capture(&self, channels: &[u16]) {
        let have = (self.device_channels as usize).min(MAX_CHANNELS);
        let mask = channels
            .iter()
            .filter(|&&c| (c as usize) < have)
            .fold(0u64, |m, &c| m | (1 << c));
        self.shared.capture.store(mask, Ordering::Relaxed);
    }

    /// Drop what was kept for capture.
    pub fn forget_capture(&self) {
        if let Some(cmd) = &self.cmd {
            let _ = cmd.send(Cmd::Forget);
        }
    }

    /// Write what was kept of the latest run of playback as one take per entry
    /// of `tracks`, and forget it. [`Take::start_frame`] is the timeline frame
    /// of its first sample; a run that went round a loop carries straight on.
    /// Empty if nothing was kept. Fails while recording.
    pub fn capture(&mut self, tracks: &[RecordChannels]) -> Result<Vec<Take>> {
        if self.current.is_some() {
            bail!("a take is running");
        }
        if tracks.is_empty() {
            return Ok(Vec::new());
        }
        self.takes += 1;
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let files: Vec<(PathBuf, Vec<u16>)> = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let name = format!("capture-{millis}-{:04}-{}.wav", self.takes, i + 1);
                let channels = match *t {
                    RecordChannels::Mono(c) => vec![c],
                    RecordChannels::Stereo(l, r) => vec![l, r],
                };
                (self.dir.join(name), channels)
            })
            .collect();
        let made: Vec<(PathBuf, u16)> = files
            .iter()
            .map(|(path, channels)| (path.clone(), channels.len() as u16))
            .collect();
        let (reply, done) = channel();
        self.cmd
            .as_ref()
            .ok_or_else(|| anyhow!("recorder closed"))?
            .send(Cmd::Capture {
                files,
                sample_rate: self.sample_rate,
                reply,
            })
            .map_err(|_| anyhow!("writer thread has stopped"))?;
        let kept = done
            .recv()
            .map_err(|_| anyhow!("writer thread has stopped"))??;
        let Some((start_frame, frames)) = kept else {
            return Ok(Vec::new());
        };
        made.into_iter()
            .map(|(path, channels)| {
                let mut take = Take {
                    path,
                    asset: None,
                    start_frame,
                    frames,
                    sample_rate: self.sample_rate,
                    channels,
                    dropped_frames: 0,
                };
                if let Some(store) = &self.store {
                    let id = store.put_file(&take.path)?;
                    let _ = std::fs::remove_file(&take.path);
                    take.path = store.path(&id);
                    take.asset = Some(id);
                }
                Ok(take)
            })
            .collect()
    }

    /// Switch input monitoring on or off. Takes effect at the next callback.
    pub fn set_monitor(&self, on: bool) {
        self.shared.monitor.store(on, Ordering::Relaxed);
    }

    pub fn monitor(&self) -> bool {
        self.shared.monitor.load(Ordering::Relaxed)
    }

    /// These device channels as a graph source, so they can be monitored
    /// through effects: add it to a graph the output plays. It follows
    /// [`set_monitor`](Self::set_monitor), not the monitor mix.
    pub fn monitor_feed(&mut self, channels: RecordChannels) -> Result<MonitorFeed> {
        while self.ended.pop().is_ok() {}
        let (left, right) = channels.pair();
        if left.max(right) >= self.device_channels {
            bail!("the input has {} channels", self.device_channels);
        }
        let (feed, node) = feed(channels, self.shared.block.clone());
        self.feeds
            .push(feed)
            .map_err(|_| anyhow!("too many monitor feeds"))?;
        Ok(node)
    }

    /// These device channels as the return from outboard gear, to be read by
    /// a node of a graph the output plays. It does not follow
    /// [`set_monitor`](Self::set_monitor).
    pub fn return_feed(&mut self, channels: RecordChannels) -> Result<ReturnFeed> {
        while self.ended.pop().is_ok() {}
        let (left, right) = channels.pair();
        if left.max(right) >= self.device_channels {
            bail!("the input has {} channels", self.device_channels);
        }
        let (feed, node) = return_feed(channels, self.shared.block.clone());
        self.feeds
            .push(feed)
            .map_err(|_| anyhow!("too many monitor feeds"))?;
        Ok(node)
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
        self.start_tracks(at, &[self.channels])
    }

    /// Begin one take per entry of `tracks`, each in its own file, all from the
    /// same callbacks: they start on the same frame, have the same length and
    /// share any dropout. Several may read the same device channel.
    pub fn start_tracks(&mut self, at: StartAt, tracks: &[RecordChannels]) -> Result<()> {
        if self.is_active() {
            bail!("already recording");
        }
        if tracks.is_empty() {
            bail!("nothing to record");
        }
        let mut map: Vec<u16> = Vec::new();
        let mut slot = |c: u16| -> Result<usize> {
            if c >= self.device_channels || c as usize >= MAX_CHANNELS {
                bail!(
                    "device has {} input channel(s); cannot record channel {}",
                    self.device_channels,
                    c + 1
                );
            }
            Ok(map.iter().position(|&m| m == c).unwrap_or_else(|| {
                map.push(c);
                map.len() - 1
            }))
        };
        let mut picks = Vec::with_capacity(tracks.len());
        for t in tracks {
            picks.push(match *t {
                RecordChannels::Mono(c) => vec![slot(c)?],
                RecordChannels::Stereo(l, r) => vec![slot(l)?, slot(r)?],
            });
        }
        let cmd = self
            .cmd
            .as_ref()
            .ok_or_else(|| anyhow!("recorder closed"))?;
        self.takes += 1;
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let files: Vec<(PathBuf, Vec<usize>)> = picks
            .into_iter()
            .enumerate()
            .map(|(i, pick)| {
                let part = if i == 0 {
                    String::new()
                } else {
                    format!("-{}", i + 1)
                };
                let name = format!("take-{millis}-{:04}{part}.wav", self.takes);
                (self.dir.join(name), pick)
            })
            .collect();
        let current = files
            .iter()
            .map(|(path, pick)| (path.clone(), pick.len() as u16))
            .collect();
        let (reply, done) = channel();
        cmd.send(Cmd::Begin {
            files,
            width: map.len(),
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
        for (held, c) in self.shared.map.iter().zip(&map) {
            held.store(u32::from(*c), Ordering::Relaxed);
        }
        self.shared
            .map_len
            .store(map.len() as u32, Ordering::Relaxed);
        self.shared.start_mode.store(mode, Ordering::Relaxed);
        self.shared.start_target.store(target, Ordering::Relaxed);
        self.shared.take_dropped.store(0, Ordering::Relaxed);
        self.shared.stats.take_frames.store(0, Ordering::Relaxed);
        self.current = Some(current);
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
        let mut takes = self.stop_tracks()?;
        Ok(takes.swap_remove(0))
    }

    /// [`stop`](Self::stop) for takes begun with
    /// [`start_tracks`](Self::start_tracks), in the order they were asked for.
    pub fn stop_tracks(&mut self) -> Result<Vec<Take>> {
        let files = self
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

        let mut takes = Vec::with_capacity(files.len());
        for (path, channels) in files {
            let mut take = Take {
                path,
                asset: None,
                start_frame: self.shared.take_start.load(Ordering::Relaxed),
                frames: written,
                sample_rate: self.sample_rate,
                channels,
                dropped_frames: self.shared.take_dropped.load(Ordering::Relaxed),
            };
            if let Some(store) = &self.store {
                let id = store.put_file(&take.path)?;
                let _ = std::fs::remove_file(&take.path);
                take.path = store.path(&id);
                take.asset = Some(id);
            }
            takes.push(take);
        }
        Ok(takes)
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

type Wav = hound::WavWriter<BufWriter<File>>;

struct Open {
    /// Each file, and where its channels sit in a ring frame.
    files: Vec<(Wav, Vec<usize>)>,
    width: usize,
    written: u64,
    pending: VecDeque<Gap>,
    error: Option<String>,
    scratch: Vec<f32>,
}

impl Open {
    fn write(&mut self, samples: &[f32]) {
        for (wav, pick) in &mut self.files {
            for frame in samples.chunks_exact(self.width) {
                for &i in pick.iter() {
                    if self.error.is_some() {
                        return;
                    }
                    if let Err(e) = wav.write_sample(frame[i]) {
                        self.error = Some(e.to_string());
                    }
                }
            }
        }
    }

    fn write_silence(&mut self, frames: u64) {
        for (wav, pick) in &mut self.files {
            for _ in 0..frames * pick.len() as u64 {
                if self.error.is_some() {
                    break;
                }
                if let Err(e) = wav.write_sample(0.0f32) {
                    self.error = Some(e.to_string());
                }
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
        let ch = self.width;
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
        // The ring may wrap in the middle of a frame, so join the halves.
        let mut data = std::mem::take(&mut o.scratch);
        data.clear();
        data.extend_from_slice(a);
        data.extend_from_slice(b);
        o.write_data(&data);
        o.scratch = data;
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
    for (wav, _) in o.files {
        wav.finalize().context("finalizing recording")?;
    }
    Ok(frames)
}

/// What the writer thread holds for a capture.
struct History {
    ring: Consumer<f32>,
    marks: Consumer<Mark>,
    blocks: VecDeque<(Mark, Vec<f32>)>,
    frames: usize,
    samples: usize,
    max_frames: usize,
}

impl History {
    fn new(max_frames: usize, ring: Consumer<f32>, marks: Consumer<Mark>) -> Self {
        Self {
            ring,
            marks,
            blocks: VecDeque::new(),
            frames: 0,
            samples: 0,
            max_frames,
        }
    }

    fn clear(&mut self) {
        self.blocks.clear();
        self.frames = 0;
        self.samples = 0;
    }

    fn drain(&mut self) {
        while let Ok(mark) = self.marks.pop() {
            let len = mark.frames * mark.mask.count_ones() as usize;
            let Ok(chunk) = self.ring.read_chunk(len) else {
                return;
            };
            let (a, b) = chunk.as_slices();
            let data = [a, b].concat();
            chunk.commit_all();
            let follows = self
                .blocks
                .back()
                .is_some_and(|(last, _)| last.run == mark.run && last.mask == mark.mask);
            if !follows || mark.broken {
                self.clear();
            }
            self.frames += mark.frames;
            self.samples += data.len();
            self.blocks.push_back((mark, data));
            while self.frames > self.max_frames || self.samples > MAX_CAPTURE_SAMPLES {
                let Some((old, data)) = self.blocks.pop_front() else {
                    break;
                };
                self.frames -= old.frames;
                self.samples -= data.len();
            }
        }
    }

    fn write(
        &mut self,
        files: &[(PathBuf, Vec<u16>)],
        sample_rate: u32,
    ) -> Result<Option<(u64, u64)>> {
        let Some(first) = self.blocks.front().map(|b| b.0) else {
            return Ok(None);
        };
        let mask = first.mask;
        for (path, channels) in files {
            let width = mask.count_ones() as usize;
            let pick = channels
                .iter()
                .map(|&c| {
                    let bit = 1u64.checked_shl(u32::from(c)).unwrap_or(0);
                    (mask & bit != 0)
                        .then(|| (mask & (bit - 1)).count_ones() as usize)
                        .ok_or_else(|| anyhow!("input {} was not being kept", c + 1))
                })
                .collect::<Result<Vec<_>>>()?;
            let spec = hound::WavSpec {
                channels: pick.len() as u16,
                sample_rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut wav = hound::WavWriter::create(path, spec)
                .with_context(|| format!("creating {}", path.display()))?;
            for (_, data) in &self.blocks {
                for frame in data.chunks_exact(width) {
                    for &i in &pick {
                        wav.write_sample(frame[i]).context("writing a capture")?;
                    }
                }
            }
            wav.finalize().context("finalizing a capture")?;
        }
        let kept = (first.frame, self.frames as u64);
        self.clear();
        Ok(Some(kept))
    }
}

fn writer_loop(
    mut ring: Consumer<f32>,
    mut gaps: Consumer<Gap>,
    mut history: History,
    rx: Receiver<Cmd>,
) {
    let mut open: Option<Open> = None;
    loop {
        drain(&mut ring, &mut gaps, &mut open);
        history.drain();
        match rx.recv_timeout(Duration::from_millis(2)) {
            Ok(Cmd::Begin {
                files,
                width,
                sample_rate,
                reply,
            }) => {
                history.drain();
                history.clear();
                let result = files
                    .into_iter()
                    .map(|(path, pick)| {
                        let spec = hound::WavSpec {
                            channels: pick.len() as u16,
                            sample_rate,
                            bits_per_sample: 32,
                            sample_format: hound::SampleFormat::Float,
                        };
                        let wav = hound::WavWriter::create(&path, spec)
                            .with_context(|| format!("creating {}", path.display()))?;
                        Ok((wav, pick))
                    })
                    .collect::<Result<Vec<_>>>();
                let _ = reply.send(result.map(|files| {
                    open = Some(Open {
                        files,
                        width,
                        written: 0,
                        pending: VecDeque::new(),
                        error: None,
                        scratch: Vec::new(),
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
            Ok(Cmd::Capture {
                files,
                sample_rate,
                reply,
            }) => {
                history.drain();
                let _ = reply.send(history.write(&files, sample_rate));
            }
            Ok(Cmd::Forget) => {
                history.drain();
                history.clear();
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
