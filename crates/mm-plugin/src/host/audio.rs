//! The host process's audio thread: takes blocks from shared memory and runs
//! them through the plugin.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::events::*;
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use clap_sys::process::{clap_process, CLAP_PROCESS_ERROR};

use crate::shm::{self, Channel, Shm};
use crate::types::{Bar, PluginEvent, Transport};

use super::instance::{mark_audio_thread, Instance};

/// Parameter changes on their way from the main thread.
#[derive(Default)]
struct Pending {
    queue: Mutex<Vec<(u32, f64)>>,
    requested: AtomicU64,
    applied: AtomicU64,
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
    instance: Arc<Instance>,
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
                // SAFETY: the plugin is active and this is its audio thread.
                let started = unsafe {
                    let plugin = instance.raw();
                    (*plugin).start_processing.is_none_or(|f| f(plugin))
                };
                if ready_tx.send(started).is_ok() && started {
                    Runner::new(instance, shm, pending, max_block, sample_rate).run();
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

enum Event {
    Transport(clap_event_transport),
    Note(clap_event_note),
    Midi(clap_event_midi),
    Param(clap_event_param_value),
}

impl Event {
    fn header(&self) -> *const clap_event_header {
        match self {
            Event::Transport(e) => &e.header,
            Event::Note(e) => &e.header,
            Event::Midi(e) => &e.header,
            Event::Param(e) => &e.header,
        }
    }
}

fn header<T>(time: u32, type_: u16) -> clap_event_header {
    clap_event_header {
        size: std::mem::size_of::<T>() as u32,
        time,
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_,
        flags: 0,
    }
}

fn param_event(time: u32, id: u32, value: f64) -> Event {
    Event::Param(clap_event_param_value {
        header: header::<clap_event_param_value>(time, CLAP_EVENT_PARAM_VALUE),
        param_id: id,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    })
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

fn transport_event(time: u32, at: Transport) -> clap_event_transport {
    let beats = |x: f64| (x * CLAP_BEATTIME_FACTOR as f64).round() as i64;
    let mut flags = CLAP_TRANSPORT_HAS_TEMPO
        | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
        | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE
        | CLAP_TRANSPORT_HAS_TIME_SIGNATURE;
    if at.playing {
        flags |= CLAP_TRANSPORT_IS_PLAYING;
    }
    // Bars of this signature, counted from the one given or the song's start.
    let bar = f64::from(at.numerator.max(1)) * 4.0 / f64::from(at.denominator.max(1));
    let from = at.bar.unwrap_or(Bar {
        number: 0,
        start: 0.0,
    });
    let bars = ((at.beats - from.start) / bar).floor();
    let (number, start) = (f64::from(from.number) + bars, from.start + bars * bar);
    clap_event_transport {
        header: header::<clap_event_transport>(time, CLAP_EVENT_TRANSPORT),
        flags,
        song_pos_beats: beats(at.beats),
        song_pos_seconds: (at.seconds * CLAP_SECTIME_FACTOR as f64).round() as i64,
        tempo: at.tempo,
        tempo_inc: 0.0,
        loop_start_beats: 0,
        loop_end_beats: 0,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: beats(start),
        bar_number: number as i32,
        tsig_num: u16::from(at.numerator),
        tsig_denom: u16::from(at.denominator),
    }
}

/// The buffers for one direction's ports.
struct Ports {
    /// Sample storage, per port and channel, reached through `pointers`.
    _data: Vec<Vec<Vec<f32>>>,
    /// Channel pointers into `data`, per port.
    pointers: Vec<Vec<*mut f32>>,
    buffers: Vec<clap_audio_buffer>,
}

impl Ports {
    fn new(channels: &[u32], max_block: usize) -> Self {
        let mut data: Vec<Vec<Vec<f32>>> = channels
            .iter()
            .map(|&n| (0..n).map(|_| vec![0.0; max_block]).collect())
            .collect();
        let mut pointers: Vec<Vec<*mut f32>> = data
            .iter_mut()
            .map(|port| port.iter_mut().map(|c| c.as_mut_ptr()).collect())
            .collect();
        let buffers = pointers
            .iter_mut()
            .map(|port| clap_audio_buffer {
                data32: port.as_mut_ptr(),
                data64: std::ptr::null_mut(),
                channel_count: port.len() as u32,
                latency: 0,
                constant_mask: 0,
            })
            .collect();
        Self {
            _data: data,
            pointers,
            buffers,
        }
    }

    /// Silence every channel, through the same pointers the plugin uses.
    fn clear(&mut self, n: usize) {
        for port in &self.pointers {
            for &channel in port {
                // SAFETY: each channel holds `max_block >= n` samples.
                unsafe { std::ptr::write_bytes(channel, 0, n) };
            }
        }
    }

    /// Channel `c` of the main port, if there is one.
    fn main(&mut self, c: usize, n: usize) -> Option<&mut [f32]> {
        self.channel(0, c, n)
    }

    fn channel(&mut self, port: usize, c: usize, n: usize) -> Option<&mut [f32]> {
        let pointer = *self.pointers.get(port)?.get(c)?;
        // SAFETY: each channel holds `max_block >= n` samples, and the plugin is
        // not running while the slice is alive.
        Some(unsafe { std::slice::from_raw_parts_mut(pointer, n) })
    }
}

struct Runner {
    instance: Arc<Instance>,
    shm: Arc<Shm>,
    pending: Arc<Pending>,
    max_block: usize,
    inputs: Ports,
    outputs: Ports,
    events: Vec<Event>,
    /// Held keys per channel, one bit each, for [`PluginEvent::AllNotesOff`].
    held: [u128; 16],
    l: Vec<f32>,
    r: Vec<f32>,
    steady_time: i64,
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
        instance: Arc<Instance>,
        shm: Arc<Shm>,
        pending: Arc<Pending>,
        max_block: usize,
        sample_rate: f64,
    ) -> Self {
        Self {
            inputs: Ports::new(&instance.inputs, max_block),
            outputs: Ports::new(&instance.outputs, max_block),
            events: Vec::with_capacity(shm::EVENT_CAPACITY),
            held: [0; 16],
            l: vec![0.0; max_block],
            r: vec![0.0; max_block],
            steady_time: 0,
            sample_rate,
            carried: None,
            said: None,
            arriving: None,
            instance,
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
                    self.stop_processing();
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
                // SAFETY: active again, on the audio thread. A plugin that
                // refuses now reports it through `process`.
                unsafe {
                    let plugin = self.instance.raw();
                    if let Some(start) = (*plugin).start_processing {
                        start(plugin);
                    }
                }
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
            if self.has_pending() {
                self.flush();
                continue;
            }
            shm::wait(&header.doorbell, seen, Duration::from_millis(10));
        }
    }

    fn stop_processing(&self) {
        let plugin = self.instance.raw();
        // SAFETY: started, on the audio thread.
        unsafe {
            if let Some(stop) = (*plugin).stop_processing {
                stop(plugin);
            }
        }
    }

    /// A block of silence that the engine never hears, then a reset so that
    /// nothing of it is left.
    fn prime(&mut self) {
        let n = PRIME_FRAMES.min(self.max_block);
        self.events.clear();
        let ticket = self.take_pending();
        self.inputs.clear(n);
        self.process(n);
        self.acknowledge(ticket);
        let plugin = self.instance.raw();
        // SAFETY: active, on the audio thread.
        unsafe {
            if let Some(reset) = (*plugin).reset {
                reset(plugin);
            }
        }
    }

    /// Run the plugin over the first `n` frames of the input buffers with the
    /// queued events.
    fn process(&mut self, n: usize) {
        self.outputs.clear(n);
        let input = input_events(&self.events);
        let output = output_events();
        // What holds at this block's first frame: said for it, or carried over.
        // Later changes are among the events.
        let said = self.events.iter().find_map(|e| match e {
            Event::Transport(t) if t.header.time == 0 => Some(*t),
            _ => None,
        });
        let start = said.or_else(|| self.carried.map(|at| transport_event(0, at)));
        let process = clap_process {
            steady_time: self.steady_time,
            frames_count: n as u32,
            transport: start.as_ref().map_or(std::ptr::null(), |t| t),
            audio_inputs: self.inputs.buffers.as_ptr(),
            audio_outputs: self.outputs.buffers.as_mut_ptr(),
            audio_inputs_count: self.inputs.buffers.len() as u32,
            audio_outputs_count: self.outputs.buffers.len() as u32,
            in_events: &input,
            out_events: &output,
        };
        let plugin = self.instance.raw();
        // SAFETY: active and started, on the audio thread; every pointer in
        // `process` is valid for `n` frames for the duration of the call.
        let status = unsafe {
            (*plugin)
                .process
                .map_or(CLAP_PROCESS_ERROR, |f| f(plugin, &process))
        };
        self.steady_time += n as i64;
        // Carry the song on to the next block's first frame.
        if let Some((time, at)) = self.said.take() {
            let frames = (n as u32).saturating_sub(time);
            self.carried = Some(advanced(at, f64::from(frames), self.sample_rate));
        } else if let Some(at) = self.carried {
            self.carried = Some(advanced(at, n as f64, self.sample_rate));
        }
        if status == CLAP_PROCESS_ERROR {
            self.outputs.clear(n);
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
        self.events
            .extend(queue.drain(..).map(|(id, value)| param_event(0, id, value)));
        Some(self.pending.requested.load(Ordering::Acquire))
    }

    fn acknowledge(&self, ticket: Option<u64>) {
        if let Some(ticket) = ticket {
            self.pending.applied.store(ticket, Ordering::Release);
        }
    }

    /// Apply parameter changes while no audio is flowing.
    fn flush(&mut self) {
        self.events.clear();
        let ticket = self.take_pending();
        let input = input_events(&self.events);
        let output = output_events();
        // SAFETY: null or the plugin's extension.
        if let Some(flush) = unsafe { self.instance.params_ext().as_ref() }.and_then(|p| p.flush) {
            // SAFETY: active plugin, audio thread, not processing.
            unsafe { flush(self.instance.raw(), &input, &output) };
        }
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
        if self.instance.notes.clap {
            let kind = if on {
                CLAP_EVENT_NOTE_ON
            } else {
                CLAP_EVENT_NOTE_OFF
            };
            self.events.push(Event::Note(clap_event_note {
                header: header::<clap_event_note>(time, kind),
                note_id: -1,
                port_index: 0,
                channel: i16::from(channel),
                key: i16::from(key),
                velocity: f64::from(velocity) / 127.0,
            }));
        } else if self.instance.notes.midi {
            let status = if on { 0x90 } else { 0x80 };
            self.midi(time, [status | channel, key, velocity]);
        }
    }

    fn midi(&mut self, time: u32, data: [u8; 3]) {
        if self.instance.notes.midi {
            self.events.push(Event::Midi(clap_event_midi {
                header: header::<clap_event_midi>(time, CLAP_EVENT_MIDI),
                port_index: 0,
                data,
            }));
        }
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
            PluginEvent::Midi(data) => self.midi(time, data),
            PluginEvent::Param { id, value } => self.events.push(param_event(time, id, value)),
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
                    self.events
                        .push(Event::Transport(transport_event(time, at)));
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
        self.events.clear();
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
        self.inputs.clear(n);
        let mono = self.instance.inputs.first() == Some(&1);
        if let Some(left) = self.inputs.main(0, n) {
            if mono {
                for (i, s) in left.iter_mut().enumerate() {
                    *s = 0.5 * (self.l[i] + self.r[i]);
                }
            } else {
                left.copy_from_slice(&self.l[..n]);
            }
        }
        if let Some(right) = self.inputs.main(1, n) {
            right.copy_from_slice(&self.r[..n]);
        }
        if let Some(&channels) = self.instance.inputs.get(1) {
            self.shm.read(Channel::KeyL, start, &mut self.l[..n]);
            self.shm.read(Channel::KeyR, start, &mut self.r[..n]);
            if let Some(left) = self.inputs.channel(1, 0, n) {
                if channels == 1 {
                    for (i, s) in left.iter_mut().enumerate() {
                        *s = 0.5 * (self.l[i] + self.r[i]);
                    }
                } else {
                    left.copy_from_slice(&self.l[..n]);
                }
            }
            if let Some(right) = self.inputs.channel(1, 1, n) {
                right.copy_from_slice(&self.r[..n]);
            }
        }

        self.process(n);
        self.acknowledge(ticket);

        self.l[..n].fill(0.0);
        if let Some(left) = self.outputs.main(0, n) {
            self.l[..n].copy_from_slice(left);
        }
        match self.outputs.main(1, n) {
            Some(right) => self.r[..n].copy_from_slice(right),
            None => self.r[..n].copy_from_slice(&self.l[..n]),
        }
        self.shm.write(Channel::OutL, start, &self.l[..n]);
        self.shm.write(Channel::OutR, start, &self.r[..n]);
    }
}

fn input_events(events: &Vec<Event>) -> clap_input_events {
    clap_input_events {
        ctx: (events as *const Vec<Event>).cast_mut().cast::<c_void>(),
        size: Some(events_size),
        get: Some(events_get),
    }
}

/// Events the plugin sends back are accepted and dropped: there is no plugin
/// window, so parameters are read when asked for.
fn output_events() -> clap_output_events {
    clap_output_events {
        ctx: std::ptr::null_mut(),
        try_push: Some(events_push),
    }
}

unsafe extern "C" fn events_size(list: *const clap_input_events) -> u32 {
    // SAFETY: `ctx` is the vector given to `input_events`.
    unsafe { (*(*list).ctx.cast::<Vec<Event>>()).len() as u32 }
}

unsafe extern "C" fn events_get(
    list: *const clap_input_events,
    index: u32,
) -> *const clap_event_header {
    // SAFETY: as above; the vector is not changed during the call.
    unsafe {
        (&(*(*list).ctx.cast::<Vec<Event>>()))
            .get(index as usize)
            .map_or(std::ptr::null(), Event::header)
    }
}

unsafe extern "C" fn events_push(
    _: *const clap_output_events,
    _: *const clap_event_header,
) -> bool {
    true
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    fn told(beats: f64, bar: Option<Bar>) -> (i32, f64) {
        let event = transport_event(
            0,
            Transport {
                playing: true,
                tempo: 120.0,
                beats,
                seconds: 0.0,
                numerator: 7,
                denominator: 8,
                bar,
            },
        );
        (
            event.bar_number,
            event.bar_start as f64 / CLAP_BEATTIME_FACTOR as f64,
        )
    }

    #[test]
    fn bars_count_from_the_start_or_from_the_bar_given() {
        assert_eq!(told(7.25, None), (2, 7.0));
        // Two bars of 4/4 came first, so bar 2 starts at 8 quarters.
        let bar = Some(Bar {
            number: 2,
            start: 8.0,
        });
        assert_eq!(told(8.5, bar), (2, 8.0));
        assert_eq!(told(15.25, bar), (4, 15.0));
    }
}
