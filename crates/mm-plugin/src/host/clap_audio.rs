//! The CLAP audio thread's side: buffers, events and `process`.

use std::ffi::c_void;
use std::sync::Arc;

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::events::*;
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use clap_sys::process::{clap_process, CLAP_PROCESS_ERROR};

use crate::shm;
use crate::types::Transport;

use super::audio::bar_of;
use super::backend::Processor;
use super::clap::Clap;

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

fn transport_event(time: u32, at: Transport) -> clap_event_transport {
    let beats = |x: f64| (x * CLAP_BEATTIME_FACTOR as f64).round() as i64;
    let mut flags = CLAP_TRANSPORT_HAS_TEMPO
        | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
        | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE
        | CLAP_TRANSPORT_HAS_TIME_SIGNATURE;
    if at.playing {
        flags |= CLAP_TRANSPORT_IS_PLAYING;
    }
    let (number, start) = bar_of(&at);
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
        bar_number: number,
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

    fn channel(&mut self, port: usize, c: usize, n: usize) -> Option<&mut [f32]> {
        let pointer = *self.pointers.get(port)?.get(c)?;
        // SAFETY: each channel holds `max_block >= n` samples, and the plugin is
        // not running while the slice is alive.
        Some(unsafe { std::slice::from_raw_parts_mut(pointer, n) })
    }
}

pub(super) struct ClapProcessor {
    instance: Arc<Clap>,
    max_block: usize,
    inputs: Ports,
    outputs: Ports,
    events: Vec<Event>,
    /// The MIDI the plugin sent in the last run.
    sent: Vec<(u32, [u8; 3])>,
    steady_time: i64,
}

impl ClapProcessor {
    pub fn new(instance: Arc<Clap>, max_block: usize) -> Self {
        Self {
            inputs: Ports::new(&instance.inputs, max_block),
            outputs: Ports::new(&instance.outputs, max_block),
            events: Vec::with_capacity(shm::EVENT_CAPACITY),
            sent: Vec::with_capacity(shm::EVENT_CAPACITY),
            steady_time: 0,
            instance,
            max_block,
        }
    }
}

impl Processor for ClapProcessor {
    fn start(&mut self) -> bool {
        let plugin = self.instance.raw();
        // SAFETY: the plugin is active and this is its audio thread.
        unsafe { (*plugin).start_processing.is_none_or(|f| f(plugin)) }
    }

    fn stop(&mut self) {
        let plugin = self.instance.raw();
        // SAFETY: started, on the audio thread.
        unsafe {
            if let Some(stop) = (*plugin).stop_processing {
                stop(plugin);
            }
        }
    }

    fn reset(&mut self) {
        let plugin = self.instance.raw();
        // SAFETY: active, on the audio thread.
        unsafe {
            if let Some(reset) = (*plugin).reset {
                reset(plugin);
            }
        }
    }

    fn begin(&mut self) {
        self.events.clear();
    }

    fn param(&mut self, time: u32, id: u32, value: f64) {
        self.events.push(param_event(time, id, value));
    }

    fn note(&mut self, time: u32, on: bool, channel: u8, key: u8, velocity: u8) {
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

    fn transport(&mut self, time: u32, at: Transport) {
        self.events
            .push(Event::Transport(transport_event(time, at)));
    }

    fn input(&mut self, l: &[f32], r: &[f32], key: Option<(&[f32], &[f32])>) {
        let n = l.len().min(self.max_block);
        self.inputs.clear(n);
        fill(&mut self.inputs, 0, l, r, n);
        if let Some((l, r)) = key {
            fill(&mut self.inputs, 1, l, r, n);
        }
    }

    /// Run the plugin over the first `n` frames of the input buffers with the
    /// queued events.
    fn run(&mut self, n: usize, carried: Option<Transport>) {
        self.outputs.clear(n);
        let input = input_events(&self.events);
        self.sent.clear();
        let output = clap_output_events {
            ctx: (&mut self.sent as *mut Vec<(u32, [u8; 3])>).cast(),
            try_push: Some(events_push),
        };
        // What holds at this block's first frame: said for it, or carried over.
        // Later changes are among the events.
        let said = self.events.iter().find_map(|e| match e {
            Event::Transport(t) if t.header.time == 0 => Some(*t),
            _ => None,
        });
        let start = said.or_else(|| carried.map(|at| transport_event(0, at)));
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
        if status == CLAP_PROCESS_ERROR {
            self.outputs.clear(n);
        }
    }

    fn output(&mut self, l: &mut [f32], r: &mut [f32]) {
        stereo(&mut self.outputs, 0, l, r);
    }

    fn aux_outputs(&self) -> usize {
        self.outputs.buffers.len().saturating_sub(1)
    }

    fn aux_output(&mut self, port: usize, l: &mut [f32], r: &mut [f32]) {
        stereo(&mut self.outputs, port + 1, l, r);
    }

    fn midi_out(&mut self, f: &mut dyn FnMut(u32, [u8; 3])) {
        for &(time, data) in &self.sent {
            f(time, data);
        }
    }

    fn flush(&mut self) {
        let input = input_events(&self.events);
        let output = output_events();
        // SAFETY: null or the plugin's extension.
        if let Some(flush) = unsafe { self.instance.params_ext().as_ref() }.and_then(|p| p.flush) {
            // SAFETY: active plugin, audio thread, not processing.
            unsafe { flush(self.instance.raw(), &input, &output) };
        }
    }
}

/// Read `port` as stereo.
fn stereo(ports: &mut Ports, port: usize, l: &mut [f32], r: &mut [f32]) {
    let n = l.len();
    l.fill(0.0);
    if let Some(left) = ports.channel(port, 0, n) {
        l.copy_from_slice(left);
    }
    match ports.channel(port, 1, n) {
        Some(right) => r.copy_from_slice(right),
        None => r.copy_from_slice(l),
    }
}

/// Put a stereo signal into `port`, averaged if the port is mono.
fn fill(ports: &mut Ports, port: usize, l: &[f32], r: &[f32], n: usize) {
    let mono = ports.pointers.get(port).is_some_and(|p| p.len() == 1);
    if let Some(left) = ports.channel(port, 0, n) {
        if mono {
            for (i, s) in left.iter_mut().enumerate() {
                *s = 0.5 * (l[i] + r[i]);
            }
        } else {
            left.copy_from_slice(&l[..n]);
        }
    }
    if let Some(right) = ports.channel(port, 1, n) {
        right.copy_from_slice(&r[..n]);
    }
}

fn input_events(events: &Vec<Event>) -> clap_input_events {
    clap_input_events {
        ctx: (events as *const Vec<Event>).cast_mut().cast::<c_void>(),
        size: Some(events_size),
        get: Some(events_get),
    }
}

/// Where events go unread: there is no plugin window, so parameters are read
/// when asked for.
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

/// Keeps the notes and MIDI, as channel messages; the rest is accepted and
/// dropped.
unsafe extern "C" fn events_push(
    list: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    // SAFETY: `ctx` is null or the vector given for this run, and the header
    // says what the event is.
    unsafe {
        let Some(sent) = (*list).ctx.cast::<Vec<(u32, [u8; 3])>>().as_mut() else {
            return true;
        };
        let Some(header) = event.as_ref() else {
            return false;
        };
        if header.space_id != CLAP_CORE_EVENT_SPACE_ID || sent.len() >= sent.capacity() {
            return true;
        }
        match header.type_ {
            CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF => {
                let note = &*event.cast::<clap_event_note>();
                if !(0..128).contains(&note.key) {
                    return true;
                }
                let channel = note.channel.max(0) as u8 & 15;
                let on = header.type_ == CLAP_EVENT_NOTE_ON;
                let velocity = (note.velocity * 127.0).round().clamp(0.0, 127.0) as u8;
                // A note on of velocity 0 would be a note off in MIDI.
                let (status, velocity) = match on {
                    true => (0x90, velocity.max(1)),
                    false => (0x80, velocity),
                };
                sent.push((header.time, [status | channel, note.key as u8, velocity]));
            }
            CLAP_EVENT_MIDI => {
                let midi = &*event.cast::<clap_event_midi>();
                sent.push((header.time, midi.data));
            }
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    use crate::types::Bar;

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
