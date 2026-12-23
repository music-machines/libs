//! The shared memory between the engine and a host process.
//!
//! Audio is a pair of rings indexed by a frame count that only grows. The engine
//! writes input frames and publishes `written`; the host processes them and
//! publishes `done`, so output frame `k` answers input frame `k`. Events go in
//! a third ring, stamped with the input frame they belong to. MIDI the plugin
//! sends comes back in a fourth, stamped the same way.

use std::fs::OpenOptions;
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use memmap2::{MmapOptions, MmapRaw};

use crate::types::{PluginEvent, MAX_AUX_OUTPUTS};

const MAGIC: u32 = 0x6d6d_706c;
const VERSION: u32 = 5;

pub(crate) const EVENT_CAPACITY: usize = 4096;

#[repr(C)]
pub(crate) struct Header {
    magic: u32,
    version: u32,
    capacity: u32,
    event_capacity: u32,
    /// Frames of input the engine has written.
    pub written: AtomicU64,
    pub ev_write: AtomicU64,
    /// Bumped and woken by the engine after writing.
    pub doorbell: AtomicU32,
    /// Frames the host has processed.
    pub done: AtomicU64,
    pub ev_read: AtomicU64,
    /// Bumped and woken by the host after processing.
    pub done_bell: AtomicU32,
    /// Frames of latency and of tail the plugin reports now. The host writes
    /// them; both can change while the plugin runs.
    pub latency: AtomicU32,
    pub tail: AtomicU32,
    pub out_write: AtomicU64,
    pub out_read: AtomicU64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawEvent {
    pub frame: u64,
    kind: u32,
    a: u32,
    value: f64,
}

impl RawEvent {
    pub fn new(frame: u64, event: PluginEvent) -> Self {
        let bytes = |a: u8, b: u8, c: u8| u32::from_le_bytes([a, b, c, 0]);
        let (kind, a, value) = match event {
            PluginEvent::NoteOn {
                channel,
                key,
                velocity,
            } => (0, bytes(channel, key, velocity), 0.0),
            PluginEvent::NoteOff {
                channel,
                key,
                velocity,
            } => (1, bytes(channel, key, velocity), 0.0),
            PluginEvent::Midi([x, y, z]) => (2, bytes(x, y, z), 0.0),
            PluginEvent::Param { id, value } => (3, id, value),
            PluginEvent::AllNotesOff => (4, 0, 0.0),
            PluginEvent::Tempo {
                bpm,
                playing,
                numerator,
                denominator,
            } => (5, bytes(u8::from(playing), numerator, denominator), bpm),
            PluginEvent::Beats(beats) => (6, 0, beats),
            PluginEvent::Seconds(seconds) => (7, 0, seconds),
            PluginEvent::Bar { number, start } => (8, number as u32, start),
        };
        Self {
            frame,
            kind,
            a,
            value,
        }
    }

    pub fn event(&self) -> Option<PluginEvent> {
        let [x, y, z, _] = self.a.to_le_bytes();
        Some(match self.kind {
            0 => PluginEvent::NoteOn {
                channel: x,
                key: y,
                velocity: z,
            },
            1 => PluginEvent::NoteOff {
                channel: x,
                key: y,
                velocity: z,
            },
            2 => PluginEvent::Midi([x, y, z]),
            3 => PluginEvent::Param {
                id: self.a,
                value: self.value,
            },
            4 => PluginEvent::AllNotesOff,
            5 => PluginEvent::Tempo {
                bpm: self.value,
                playing: x != 0,
                numerator: y,
                denominator: z,
            },
            6 => PluginEvent::Beats(self.value),
            7 => PluginEvent::Seconds(self.value),
            8 => PluginEvent::Bar {
                number: self.a as i32,
                start: self.value,
            },
            _ => return None,
        })
    }
}

/// Which audio array a copy touches.
#[derive(Clone, Copy)]
pub(crate) enum Channel {
    InL,
    InR,
    OutL,
    OutR,
    /// The sidechain input.
    KeyL,
    KeyR,
    /// A side (0 left, 1 right) of an output port after the main one.
    Aux(usize, usize),
}

impl Channel {
    fn index(self) -> usize {
        match self {
            Channel::InL => 0,
            Channel::InR => 1,
            Channel::OutL => 2,
            Channel::OutR => 3,
            Channel::KeyL => 4,
            Channel::KeyR => 5,
            Channel::Aux(port, side) => {
                assert!(port < MAX_AUX_OUTPUTS && side < 2);
                6 + 2 * port + side
            }
        }
    }
}

/// Audio arrays in the mapping, one per [`Channel`]. Those nothing writes take
/// no memory: the file is sparse.
const CHANNELS: usize = 6 + 2 * MAX_AUX_OUTPUTS;

pub(crate) struct Shm {
    map: MmapRaw,
    capacity: usize,
}

fn bytes_for(capacity: usize) -> usize {
    std::mem::size_of::<Header>()
        + capacity * CHANNELS * std::mem::size_of::<f32>()
        + 2 * EVENT_CAPACITY * std::mem::size_of::<RawEvent>()
}

impl Shm {
    /// Create and map a new region. The file stays until the caller removes it,
    /// which it can once the other side has opened it.
    pub fn create(capacity: usize) -> io::Result<(Self, PathBuf)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        assert!(capacity.is_power_of_two() && capacity >= 16);
        let dir = Path::new("/dev/shm");
        let dir = if dir.is_dir() {
            dir.to_path_buf()
        } else {
            std::env::temp_dir()
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = dir.join(format!(
            "mm-plugin-{}-{}-{nanos}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let made = file.set_len(bytes_for(capacity) as u64).and_then(|()| {
            let map = MmapOptions::new().map_raw(&file)?;
            let header = map.as_mut_ptr().cast::<Header>();
            // SAFETY: the mapping is page aligned, zeroed, larger than a header,
            // and nothing else has opened it yet. Zero is valid for every atomic.
            unsafe {
                (*header).magic = MAGIC;
                (*header).version = VERSION;
                (*header).capacity = capacity as u32;
                (*header).event_capacity = EVENT_CAPACITY as u32;
            }
            Ok(map)
        });
        match made {
            Ok(map) => Ok((Self { map, capacity }, path)),
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(e)
            }
        }
    }

    #[cfg(feature = "host")]
    pub fn open(path: &Path) -> io::Result<Self> {
        let bad = |m| io::Error::new(io::ErrorKind::InvalidData, m);
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let map = MmapOptions::new().map_raw(&file)?;
        if map.len() < std::mem::size_of::<Header>() {
            return Err(bad("shared memory too small"));
        }
        // SAFETY: large enough and page aligned; these fields never change.
        let header = unsafe { &*map.as_ptr().cast::<Header>() };
        let capacity = header.capacity as usize;
        if header.magic != MAGIC
            || header.version != VERSION
            || header.event_capacity as usize != EVENT_CAPACITY
            || !capacity.is_power_of_two()
            || map.len() < bytes_for(capacity)
        {
            return Err(bad("shared memory layout mismatch"));
        }
        Ok(Self { map, capacity })
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn header(&self) -> &Header {
        // SAFETY: checked when mapped. The fields that change are atomics.
        unsafe { &*self.map.as_ptr().cast::<Header>() }
    }

    fn audio(&self, channel: Channel) -> *mut f32 {
        // SAFETY: the arrays follow the header inside the mapping.
        unsafe {
            self.map
                .as_mut_ptr()
                .add(std::mem::size_of::<Header>())
                .cast::<f32>()
                .add(channel.index() * self.capacity)
        }
    }

    /// Copy `src` into the ring at frame `at`.
    pub fn write(&self, channel: Channel, at: u64, src: &[f32]) {
        let base = self.audio(channel);
        for (i, &s) in src.iter().enumerate() {
            let slot = (at as usize).wrapping_add(i) & (self.capacity - 1);
            // SAFETY: `slot` is inside the array. The protocol gives these
            // frames to the writer until it publishes its counter.
            unsafe { base.add(slot).write(s) };
        }
    }

    /// Silence `n` frames of the ring from frame `at`.
    pub fn fill(&self, channel: Channel, at: u64, n: usize) {
        let base = self.audio(channel);
        for i in 0..n {
            let slot = (at as usize).wrapping_add(i) & (self.capacity - 1);
            // SAFETY: as in `write`.
            unsafe { base.add(slot).write(0.0) };
        }
    }

    /// Copy the ring from frame `at` into `dst`, with non-finite samples as 0.
    pub fn read(&self, channel: Channel, at: u64, dst: &mut [f32]) {
        let base = self.audio(channel);
        for (i, d) in dst.iter_mut().enumerate() {
            let slot = (at as usize).wrapping_add(i) & (self.capacity - 1);
            // SAFETY: `slot` is inside the array, and the other side published
            // these frames before we read them.
            let s = unsafe { base.add(slot).read() };
            *d = if s.is_finite() { s } else { 0.0 };
        }
    }

    fn event_slot(&self, index: u64) -> *mut RawEvent {
        // SAFETY: the event array follows the audio inside the mapping.
        unsafe {
            self.audio(Channel::InL)
                .add(CHANNELS * self.capacity)
                .cast::<RawEvent>()
                .add(index as usize % EVENT_CAPACITY)
        }
    }

    /// Append an event. False if the ring is full. One producer only.
    pub fn push_event(&self, event: RawEvent) -> bool {
        let header = self.header();
        let write = header.ev_write.load(Ordering::Relaxed);
        let read = header.ev_read.load(Ordering::Acquire);
        if write.wrapping_sub(read) >= EVENT_CAPACITY as u64 {
            return false;
        }
        // SAFETY: the slot is free until `ev_write` is published. The array
        // starts 8-byte aligned: the header is, and the audio is 16n bytes.
        unsafe { self.event_slot(write).write(event) };
        header.ev_write.store(write + 1, Ordering::Release);
        true
    }

    /// The oldest unread event, if any. One consumer only.
    #[cfg(feature = "host")]
    pub fn peek_event(&self) -> Option<RawEvent> {
        let header = self.header();
        let read = header.ev_read.load(Ordering::Relaxed);
        if read == header.ev_write.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: published by the producer.
        Some(unsafe { self.event_slot(read).read() })
    }

    #[cfg(feature = "host")]
    pub fn pop_event(&self) {
        self.header().ev_read.fetch_add(1, Ordering::Release);
    }

    fn out_slot(&self, index: u64) -> *mut RawEvent {
        // SAFETY: the second ring follows the first.
        unsafe {
            self.event_slot(0)
                .add(EVENT_CAPACITY + index as usize % EVENT_CAPACITY)
        }
    }

    /// Append an event from the plugin. False if the ring is full.
    #[cfg(feature = "host")]
    pub fn push_output(&self, event: RawEvent) -> bool {
        let header = self.header();
        let write = header.out_write.load(Ordering::Relaxed);
        let read = header.out_read.load(Ordering::Acquire);
        if write.wrapping_sub(read) >= EVENT_CAPACITY as u64 {
            return false;
        }
        // SAFETY: the slot is free until `out_write` is published.
        unsafe { self.out_slot(write).write(event) };
        header.out_write.store(write + 1, Ordering::Release);
        true
    }

    /// Take the oldest event from the plugin whose frame is before `end`. One
    /// consumer only.
    pub fn pop_output(&self, end: u64) -> Option<RawEvent> {
        let header = self.header();
        let read = header.out_read.load(Ordering::Relaxed);
        if read == header.out_write.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: published by the producer.
        let event = unsafe { self.out_slot(read).read() };
        (event.frame < end).then(|| {
            header.out_read.store(read + 1, Ordering::Release);
            event
        })
    }
}

/// Wake whoever waits on `word`, in any process. Never blocks.
pub(crate) fn wake(word: &AtomicU32) {
    word.fetch_add(1, Ordering::Release);
    #[cfg(target_os = "linux")]
    // SAFETY: a futex wake only reads the address.
    unsafe {
        libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAKE, i32::MAX);
    }
}

/// Sleep until `word` differs from `seen`, someone wakes it, or `timeout`.
pub(crate) fn wait(word: &AtomicU32, seen: u32, timeout: Duration) {
    #[cfg(target_os = "linux")]
    {
        let ts = libc::timespec {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_nsec: timeout.subsec_nanos() as _,
        };
        // SAFETY: `word` and `ts` outlive the call.
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                word.as_ptr(),
                libc::FUTEX_WAIT,
                seen,
                &ts as *const libc::timespec,
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        if word.load(Ordering::Acquire) == seen {
            std::thread::sleep(timeout.min(Duration::from_micros(200)));
        }
    }
}
