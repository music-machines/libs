//! The host process's audio thread: takes blocks from shared memory and runs
//! them through the plugin.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::shm::{self, Channel, RawEvent, Shm};
use crate::types::{Bar, PluginEvent, Transport, MAX_AUX_OUTPUTS};

use super::backend::{Instance, Processor};
use super::mark_audio_thread;

/// Parameter changes on their way from the main thread.
#[derive(Default)]
struct Pending {
    queue: Mutex<Vec<(u32, f64)>>,
    requested: AtomicU64,
    applied: AtomicU64,
    /// The plugin wants a parameter flush.
    flush: AtomicBool,
    /// One of the states below, moved on by both threads.
    control: AtomicU32,
}

const RUN: u32 = 0;
/// The main thread wants processing stopped.
const PAUSE: u32 = 1;
/// The audio thread has stopped it and waits.
const PAUSED: u32 = 2;
/// The main thread wants a block of silence run through the plugin.
const PRIME: u32 = 3;
const PRIMED: u32 = 4;

/// Frames of silence run to let a plugin settle its latency.
const PRIME_FRAMES: usize = 1024;

pub(crate) struct AudioHandle {
    pending: Arc<Pending>,
    shm: Arc<Shm>,
}

impl AudioHandle {
    /// Ask the audio thread for `request` and wait until it answers `reply`.
    fn ask(&self, request: u32, reply: u32) -> Result<()> {
        self.pending.control.store(request, Ordering::Release);
        shm::wake(&self.shm.header().doorbell);
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.pending.control.load(Ordering::Acquire) != reply {
            if Instant::now() > deadline {
                bail!("the plugin's audio thread is not responding");
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        Ok(())
    }

    fn resume(&self) {
        self.pending.control.store(RUN, Ordering::Release);
        shm::wake(&self.shm.header().doorbell);
    }

    /// Whether the engine has yet to send any audio.
    pub fn unused(&self) -> bool {
        self.shm.header().written.load(Ordering::Acquire) == 0
    }

    /// Stop processing, run `f` on this thread, and start again.
    pub fn while_stopped<R>(&self, f: impl FnOnce() -> Result<R>) -> Result<R> {
        self.ask(PAUSE, PAUSED)?;
        let result = f()?;
        self.resume();
        Ok(result)
    }

    /// Run a block of silence through the plugin, then reset it.
    pub fn prime(&self) -> Result<()> {
        self.ask(PRIME, PRIMED)?;
        self.resume();
        Ok(())
    }

    /// Have the audio thread exchange parameter events with the plugin even
    /// if no audio is flowing.
    pub fn flush(&self) {
        self.pending.flush.store(true, Ordering::Release);
        shm::wake(&self.shm.header().doorbell);
    }

    /// Hand a parameter change to the audio thread and wait for it to arrive.
    pub fn set_param(&self, id: u32, value: f64) -> Result<()> {
        let ticket = {
            let mut queue = self.pending.queue.lock().unwrap_or_else(|e| e.into_inner());
            queue.push((id, value));
            self.pending.requested.fetch_add(1, Ordering::AcqRel) + 1
        };
        shm::wake(&self.shm.header().doorbell);
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.pending.applied.load(Ordering::Acquire) < ticket {
            if Instant::now() > deadline {
                bail!("the plugin's audio thread is not responding");
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        Ok(())
    }
}

/// Start processing on a new thread. Returns once the plugin has started.
pub(crate) fn start(
    instance: Arc<dyn Instance>,
    shm: Arc<Shm>,
    max_block: usize,
    sample_rate: f64,
) -> Result<AudioHandle> {
    let pending = Arc::new(Pending::default());
    let (ready_tx, ready) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("plugin-audio".into())
        .spawn({
            let (shm, pending) = (shm.clone(), pending.clone());
            move || {
                mark_audio_thread();
                raise_priority();
                let mut processor = instance.processor(max_block, sample_rate);
                let started = processor.start();
                if ready_tx.send(started).is_ok() && started {
                    Runner::new(processor, shm, pending, max_block, sample_rate).run();
                }
            }
        })?;
    if !ready.recv().context("the audio thread stopped")? {
        bail!("the plugin refused to start processing");
    }
    Ok(AudioHandle { pending, shm })
}

/// Ask for realtime scheduling. Without the privilege this does nothing.
fn raise_priority() {
    // SAFETY: `sched_param` is plain data, and we only change this thread.
    unsafe {
        let mut param: libc::sched_param = std::mem::zeroed();
        param.sched_priority = 10;
        libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param);
    }
}

struct Runner {
    processor: Box<dyn Processor>,
    shm: Arc<Shm>,
    pending: Arc<Pending>,
    max_block: usize,
    /// Held keys per channel, one bit each, for [`PluginEvent::AllNotesOff`].
    held: [u128; 16],
    l: Vec<f32>,
    r: Vec<f32>,
    key_l: Vec<f32>,
    key_r: Vec<f32>,
    sample_rate: f64,
    /// Where the song is at the next block's first frame, once it has been said.
    carried: Option<Transport>,
    /// The last said in this block, and at which frame of it.
    said: Option<(u32, Transport)>,
    /// What is being put together from its three events.
    arriving: Option<Transport>,
}

impl Runner {
    fn new(
        processor: Box<dyn Processor>,
        shm: Arc<Shm>,
        pending: Arc<Pending>,
        max_block: usize,
        sample_rate: f64,
    ) -> Self {
        Self {
            processor,
            held: [0; 16],
            l: vec![0.0; max_block],
            r: vec![0.0; max_block],
            key_l: vec![0.0; max_block],
            key_r: vec![0.0; max_block],
            sample_rate,
            carried: None,
            said: None,
            arriving: None,
            shm,
            pending,
            max_block,
        }
    }

    fn run(mut self) {
        let shm = self.shm.clone();
        let header = shm.header();
        let mut stopped = false;
        loop {
            let seen = header.doorbell.load(Ordering::Acquire);
            match self.pending.control.load(Ordering::Acquire) {
                PAUSE => {
                    self.processor.stop();
                    stopped = true;
                    self.pending.control.store(PAUSED, Ordering::Release);
                    continue;
                }
                PAUSED => {
                    shm::wait(&header.doorbell, seen, Duration::from_millis(1));
                    continue;
                }
                PRIME => {
                    self.prime();
                    self.pending.control.store(PRIMED, Ordering::Release);
                    continue;
                }
                _ => {}
            }
            if stopped {
                // A plugin that refuses now reports it through processing.
                self.processor.start();
                stopped = false;
            }
            let done = header.done.load(Ordering::Relaxed);
            let written = header.written.load(Ordering::Acquire);
            if written > done {
                let n = (written - done).min(self.max_block as u64) as usize;
                self.block(done, n);
                header.done.store(done + n as u64, Ordering::Release);
                shm::wake(&header.done_bell);
                continue;
            }
            let asked = self.pending.flush.swap(false, Ordering::AcqRel);
            if asked || self.has_pending() {
                self.flush();
                continue;
            }
            shm::wait(&header.doorbell, seen, Duration::from_millis(10));
        }
    }

    /// A block of silence that the engine never hears, then a reset so that
    /// nothing of it is left.
    fn prime(&mut self) {
        let n = PRIME_FRAMES.min(self.max_block);
        self.processor.begin();
        let ticket = self.take_pending();
        self.l[..n].fill(0.0);
        self.processor.input(&self.l[..n], &self.l[..n], None);
        self.process(n);
        self.acknowledge(ticket);
        self.processor.reset();
    }

    /// Run the plugin over the input it has been given, and carry the song on
    /// to the next block's first frame.
    fn process(&mut self, n: usize) {
        self.processor.run(n, self.carried);
        if let Some((time, at)) = self.said.take() {
            let frames = (n as u32).saturating_sub(time);
            self.carried = Some(advanced(at, f64::from(frames), self.sample_rate));
        } else if let Some(at) = self.carried {
            self.carried = Some(advanced(at, n as f64, self.sample_rate));
        }
    }

    fn has_pending(&self) -> bool {
        self.pending.requested.load(Ordering::Acquire)
            != self.pending.applied.load(Ordering::Relaxed)
    }

    /// Turn queued parameter changes into events at frame 0. Returns the ticket
    /// to acknowledge once the plugin has seen them.
    fn take_pending(&mut self) -> Option<u64> {
        if !self.has_pending() {
            return None;
        }
        let mut queue = self.pending.queue.lock().unwrap_or_else(|e| e.into_inner());
        for (id, value) in queue.drain(..) {
            self.processor.param(0, id, value);
        }
        Some(self.pending.requested.load(Ordering::Acquire))
    }

    fn acknowledge(&self, ticket: Option<u64>) {
        if let Some(ticket) = ticket {
            self.pending.applied.store(ticket, Ordering::Release);
        }
    }

    /// Apply parameter changes while no audio is flowing.
    fn flush(&mut self) {
        self.processor.begin();
        let ticket = self.take_pending();
        self.processor.flush();
        self.acknowledge(ticket);
    }

    fn note(&mut self, time: u32, on: bool, channel: u8, key: u8, velocity: u8) {
        let channel = channel & 15;
        let key = key & 127;
        let bit = 1u128 << key;
        if on {
            self.held[channel as usize] |= bit;
        } else {
            self.held[channel as usize] &= !bit;
        }
        self.processor.note(time, on, channel, key, velocity);
    }

    fn event(&mut self, time: u32, event: PluginEvent) {
        match event {
            PluginEvent::NoteOn {
                channel,
                key,
                velocity,
            } => self.note(time, true, channel, key, velocity),
            PluginEvent::NoteOff {
                channel,
                key,
                velocity,
            } => self.note(time, false, channel, key, velocity),
            PluginEvent::Midi(data) => self.processor.midi(time, data),
            PluginEvent::Param { id, value } => self.processor.param(time, id, value),
            PluginEvent::Tempo {
                bpm,
                playing,
                numerator,
                denominator,
            } => {
                self.arriving = Some(Transport {
                    playing,
                    tempo: bpm,
                    beats: 0.0,
                    seconds: 0.0,
                    numerator,
                    denominator,
                    bar: None,
                });
            }
            PluginEvent::Bar { number, start } => {
                if let Some(at) = &mut self.arriving {
                    at.bar = Some(Bar { number, start });
                }
            }
            PluginEvent::Beats(beats) => {
                if let Some(at) = &mut self.arriving {
                    at.beats = beats;
                }
            }
            PluginEvent::Seconds(seconds) => {
                if let Some(mut at) = self.arriving.take() {
                    at.seconds = seconds;
                    self.said = Some((time, at));
                    self.processor.transport(time, at);
                }
            }
            PluginEvent::AllNotesOff => {
                for channel in 0..16u8 {
                    let held = self.held[channel as usize];
                    for key in 0..128u8 {
                        if held & (1 << key) != 0 {
                            self.note(time, false, channel, key, 0);
                        }
                    }
                }
            }
        }
    }

    fn block(&mut self, start: u64, n: usize) {
        self.processor.begin();
        let ticket = self.take_pending();
        while let Some(raw) = self.shm.peek_event() {
            if raw.frame >= start + n as u64 {
                break;
            }
            self.shm.pop_event();
            if let Some(event) = raw.event() {
                let time = raw.frame.saturating_sub(start) as u32;
                self.event(time, event);
            }
        }

        self.shm.read(Channel::InL, start, &mut self.l[..n]);
        self.shm.read(Channel::InR, start, &mut self.r[..n]);
        // Silent unless the engine fills them.
        self.shm.read(Channel::KeyL, start, &mut self.key_l[..n]);
        self.shm.read(Channel::KeyR, start, &mut self.key_r[..n]);
        let key = Some((&self.key_l[..n], &self.key_r[..n]));
        self.processor.input(&self.l[..n], &self.r[..n], key);

        self.process(n);
        self.acknowledge(ticket);

        self.processor.output(&mut self.l[..n], &mut self.r[..n]);
        self.shm.write(Channel::OutL, start, &self.l[..n]);
        self.shm.write(Channel::OutR, start, &self.r[..n]);
        for port in 0..self.processor.aux_outputs().min(MAX_AUX_OUTPUTS) {
            self.processor
                .aux_output(port, &mut self.l[..n], &mut self.r[..n]);
            self.shm.write(Channel::Aux(port, 0), start, &self.l[..n]);
            self.shm.write(Channel::Aux(port, 1), start, &self.r[..n]);
        }
        // Before `done` is published, so that the engine finds them.
        let shm = &self.shm;
        self.processor.midi_out(&mut |time, data| {
            let frame = start + u64::from(time).min(n as u64 - 1);
            shm.push_output(RawEvent::new(frame, PluginEvent::Midi(data)));
        });
    }
}

/// The bar `at` is in: its number from 0, and where it starts in quarter notes.
/// Bars of this signature are counted from the one given or the song's start.
pub(super) fn bar_of(at: &Transport) -> (i32, f64) {
    let bar = f64::from(at.numerator.max(1)) * 4.0 / f64::from(at.denominator.max(1));
    let from = at.bar.unwrap_or(Bar {
        number: 0,
        start: 0.0,
    });
    let bars = ((at.beats - from.start) / bar).floor();
    (
        (f64::from(from.number) + bars) as i32,
        from.start + bars * bar,
    )
}

/// The song `frames` after `at`, if it is moving.
fn advanced(at: Transport, frames: f64, sample_rate: f64) -> Transport {
    if !at.playing {
        return at;
    }
    let seconds = frames / sample_rate;
    Transport {
        beats: at.beats + seconds * at.tempo / 60.0,
        seconds: at.seconds + seconds,
        ..at
    }
}
