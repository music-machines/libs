//! The LV2 audio thread's side: port buffers, event sequences and `run`.
//!
//! Control ports take one value per run, so a block is run in pieces that start
//! at each parameter change: changes land on their frame.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::types::{Bar, Transport};

use super::backend::Processor;
use super::lv2::{load_f32, store_f32, Kind, Lv2};
use super::lv2_abi::urid;

/// The most latency a plugin is believed to have.
const MAX_LATENCY: f32 = (1 << 21) as f32;

enum Event {
    Param { time: u32, port: usize, value: f32 },
    Midi { time: u32, data: [u8; 3] },
    Transport { time: u32, at: Transport },
}

impl Event {
    fn time(&self) -> u32 {
        match *self {
            Event::Param { time, .. }
            | Event::Midi { time, .. }
            | Event::Transport { time, .. } => time,
        }
    }
}

enum Buffer {
    /// Audio or CV, `max_block` samples.
    Samples(Vec<f32>),
    /// Connected by the instance.
    Control,
    /// An atom sequence, in words so that it is aligned.
    Events(Vec<u64>),
    None,
}

struct Urids {
    sequence: u32,
    chunk: u32,
    object: u32,
    midi: u32,
    position: u32,
    int: u32,
    long: u32,
    float: u32,
    double: u32,
    frame: u32,
    speed: u32,
    bar: u32,
    bar_beat: u32,
    beat: u32,
    beat_unit: u32,
    beats_per_bar: u32,
    beats_per_minute: u32,
}

impl Urids {
    fn new() -> Self {
        let atom = |n: &str| urid(&format!("http://lv2plug.in/ns/ext/atom#{n}"));
        let time = |n: &str| urid(&format!("http://lv2plug.in/ns/ext/time#{n}"));
        Self {
            sequence: atom("Sequence"),
            chunk: atom("Chunk"),
            object: atom("Object"),
            midi: urid("http://lv2plug.in/ns/ext/midi#MidiEvent"),
            position: time("Position"),
            int: atom("Int"),
            long: atom("Long"),
            float: atom("Float"),
            double: atom("Double"),
            frame: time("frame"),
            speed: time("speed"),
            bar: time("bar"),
            bar_beat: time("barBeat"),
            beat: time("beat"),
            beat_unit: time("beatUnit"),
            beats_per_bar: time("beatsPerBar"),
            beats_per_minute: time("beatsPerMinute"),
        }
    }
}

/// Writes an atom sequence into a port's buffer.
struct Sequence<'a> {
    words: &'a mut [u64],
    /// Words used, header included.
    used: usize,
}

impl<'a> Sequence<'a> {
    /// The atom header and the sequence's unit and pad.
    const HEAD: usize = 2;

    fn new(words: &'a mut [u64], type_: u32) -> Self {
        words[0] = pair(8, type_);
        words[1] = 0;
        Self {
            words,
            used: Self::HEAD,
        }
    }

    /// Append an event at `time` with a body of `size` bytes of `type_`.
    fn push(&mut self, time: u32, type_: u32, size: u32, body: &[u64]) {
        let need = 2 + body.len();
        if self.used + need > self.words.len() {
            return;
        }
        self.words[self.used] = u64::from(time);
        self.words[self.used + 1] = pair(size, type_);
        self.words[self.used + 2..self.used + need].copy_from_slice(body);
        self.used += need;
        let size = (self.used - 1) as u32 * 8;
        self.words[0] = (self.words[0] & !u64::from(u32::MAX)) | u64::from(size);
    }
}

/// Two 32-bit fields as they lie in memory.
fn pair(first: u32, second: u32) -> u64 {
    let mut bytes = [0; 8];
    bytes[..4].copy_from_slice(&first.to_ne_bytes());
    bytes[4..].copy_from_slice(&second.to_ne_bytes());
    u64::from_ne_bytes(bytes)
}

/// The body of a `time:Position` object, in whole words.
fn position(u: &Urids, at: Transport, sample_rate: f64) -> Vec<u64> {
    let unit = f64::from(at.denominator.max(1));
    let per_bar = f64::from(at.numerator.max(1));
    // LV2 counts in the signature's beats, the engine in quarter notes.
    let to_beats = |quarters: f64| quarters * unit / 4.0;
    let from = at.bar.unwrap_or(Bar {
        number: 0,
        start: 0.0,
    });
    let length = per_bar * 4.0 / unit;
    let bars = ((at.beats - from.start) / length).floor();
    let bar = i64::from(from.number) + bars as i64;
    let bar_beat = to_beats(at.beats - (from.start + bars * length));

    let mut out = vec![pair(0, u.position)];
    let mut property = |key: u32, type_: u32, size: u32, bits: u64| {
        out.extend([pair(key, 0), pair(size, type_), bits]);
    };
    let float = |v: f64| pair((v as f32).to_bits(), 0);
    let frame = (at.seconds * sample_rate).round() as i64;
    property(u.frame, u.long, 8, frame as u64);
    property(u.speed, u.float, 4, float(f64::from(u8::from(at.playing))));
    property(u.bar, u.long, 8, bar as u64);
    property(u.bar_beat, u.float, 4, float(bar_beat));
    property(u.beat, u.double, 8, to_beats(at.beats).to_bits());
    property(u.beat_unit, u.int, 4, pair(u32::from(at.denominator), 0));
    property(u.beats_per_bar, u.float, 4, float(per_bar));
    property(u.beats_per_minute, u.float, 4, float(at.tempo));
    out
}

pub(super) struct Lv2Processor {
    instance: Arc<Lv2>,
    buffers: Vec<Buffer>,
    events: Vec<Event>,
    urids: Urids,
    /// The block's input and output: main pair, then sidechain.
    input: [Vec<f32>; 4],
    output: [Vec<f32>; 2],
    /// The MIDI the plugin sent in the last run.
    sent: Vec<(u32, [u8; 3])>,
    max_block: usize,
    sample_rate: f64,
}

impl Lv2Processor {
    pub fn new(instance: Arc<Lv2>, max_block: usize) -> Self {
        let buffers = instance
            .ports
            .iter()
            .map(|p| match p.kind {
                Kind::Audio => Buffer::Samples(vec![0.0; max_block]),
                Kind::Cv => {
                    let value = if p.input { p.default } else { 0.0 };
                    Buffer::Samples(vec![value; max_block])
                }
                Kind::Control => Buffer::Control,
                Kind::Events => Buffer::Events(vec![0; p.capacity / 8]),
                Kind::Other => Buffer::None,
            })
            .collect();
        let mut processor = Self {
            buffers,
            events: Vec::new(),
            urids: Urids::new(),
            input: std::array::from_fn(|_| vec![0.0; max_block]),
            output: std::array::from_fn(|_| vec![0.0; max_block]),
            sent: Vec::with_capacity(crate::shm::EVENT_CAPACITY),
            max_block,
            sample_rate: instance.sample_rate,
            instance,
        };
        for index in 0..processor.buffers.len() {
            processor.connect(index, 0);
        }
        processor
    }

    /// Point port `index` at its buffer, `offset` samples in.
    fn connect(&mut self, index: usize, offset: usize) {
        let pointer: *mut c_void = match &mut self.buffers[index] {
            // SAFETY: `offset` is below `max_block`.
            Buffer::Samples(s) => unsafe { s.as_mut_ptr().add(offset).cast() },
            Buffer::Control => return,
            Buffer::Events(words) => words.as_mut_ptr().cast(),
            Buffer::None => std::ptr::null_mut(),
        };
        // SAFETY: the buffer outlives the plugin's use of it: both live as long
        // as this processor.
        unsafe {
            if let Some(connect) = (*self.instance.descriptor).connect_port {
                connect(self.instance.handle, index as u32, pointer);
            }
        }
    }

    fn respond(&mut self) {
        let interface = self.instance.worker_interface;
        // SAFETY: null or the plugin's interface.
        let Some(interface) = (unsafe { interface.as_ref() }) else {
            return;
        };
        while let Some(response) = self.instance.worker.take_response() {
            if let Some(f) = interface.work_response {
                // SAFETY: on the audio thread, between runs.
                unsafe {
                    f(
                        self.instance.handle,
                        response.len() as u32,
                        response.as_ptr().cast(),
                    )
                };
            }
        }
    }

    /// Run frames `from..to` of the block.
    fn run_piece(&mut self, from: usize, to: usize, carried: Option<Transport>) {
        let offline = self.instance.offline;
        if offline {
            // Renders then come out the same every time.
            self.instance.worker.wait_idle();
        }
        for event in &self.events {
            if let Event::Param { time, port, value } = *event {
                if time as usize == from || (from == 0 && time == 0) {
                    store_f32(&self.instance.values[port], value);
                }
            }
        }
        self.respond();

        let said = self
            .events
            .iter()
            .any(|e| matches!(e, Event::Transport { time: 0, .. }));
        for index in 0..self.buffers.len() {
            let port = &self.instance.ports[index];
            let (input, midi, takes_position) = (port.input, port.midi, port.position);
            let is_midi = self.instance.layout.midi_in == Some(index as u32);
            let is_position = self.instance.layout.position_in == Some(index as u32);
            match &mut self.buffers[index] {
                Buffer::Control if input => {
                    let value = load_f32(&self.instance.values[index]);
                    self.instance.set_control(index, value);
                }
                Buffer::Events(words) if !input => {
                    let room = words.len() as u32 * 8 - 8;
                    words[0] = pair(room, self.urids.chunk);
                }
                Buffer::Events(words) => {
                    let mut sequence = Sequence::new(words, self.urids.sequence);
                    let u = &self.urids;
                    let at = |sequence: &mut Sequence, time: u32, at: Transport| {
                        let body = position(u, at, self.sample_rate);
                        let size = body.len() as u32 * 8;
                        sequence.push(time, u.object, size, &body);
                    };
                    if let Some(carried) = carried.filter(|_| from == 0 && !said) {
                        if is_position && takes_position {
                            at(&mut sequence, 0, carried);
                        }
                    }
                    for event in &self.events {
                        let time = event.time() as usize;
                        if time < from || time >= to {
                            continue;
                        }
                        let time = (time - from) as u32;
                        match *event {
                            Event::Midi { data, .. } if is_midi && midi => {
                                let size = match data[0] & 0xf0 {
                                    0xc0 | 0xd0 => 2,
                                    _ => 3,
                                };
                                let mut body = [0; 8];
                                body[..size].copy_from_slice(&data[..size]);
                                sequence.push(
                                    time,
                                    u.midi,
                                    size as u32,
                                    &[u64::from_ne_bytes(body)],
                                );
                            }
                            Event::Transport { at: song, .. } if is_position => {
                                at(&mut sequence, time, song);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        // Audio ports start at this piece.
        for index in 0..self.buffers.len() {
            if matches!(self.buffers[index], Buffer::Samples(_)) {
                self.connect(index, from);
            }
        }
        // SAFETY: every port is connected and holds `to - from` frames.
        unsafe {
            if let Some(run) = (*self.instance.descriptor).run {
                run(self.instance.handle, (to - from) as u32);
            }
        }
        if offline {
            self.instance.worker.wait_idle();
        }
        self.respond();
        self.collect_midi(from);
        // SAFETY: null or the plugin's interface.
        if let Some(end) =
            unsafe { self.instance.worker_interface.as_ref() }.and_then(|w| w.end_run)
        {
            // SAFETY: on the audio thread, after the responses.
            unsafe { end(self.instance.handle) };
        }
        self.read_back();
    }

    /// Keep the MIDI of the output sequence, for a piece starting at `from`.
    fn collect_midi(&mut self, from: usize) {
        let Some(port) = self.instance.layout.midi_out else {
            return;
        };
        let Some(Buffer::Events(words)) = self.buffers.get(port as usize) else {
            return;
        };
        // The atom header: the body's size, then its type.
        let split = |word: u64| {
            let b = word.to_ne_bytes();
            (
                u32::from_ne_bytes([b[0], b[1], b[2], b[3]]),
                u32::from_ne_bytes([b[4], b[5], b[6], b[7]]),
            )
        };
        let (size, type_) = split(words[0]);
        if type_ != self.urids.sequence {
            return;
        }
        // The body starts with the sequence's unit and pad.
        let end = (1 + (size as usize).div_ceil(8)).min(words.len());
        let mut at = 2;
        while at + 2 <= end {
            let time = words[at] as i64;
            let (length, kind) = split(words[at + 1]);
            let next = at + 2 + (length as usize).div_ceil(8);
            if next > end {
                break;
            }
            if kind == self.urids.midi && (1..=3).contains(&length) {
                let b = words[at + 2].to_ne_bytes();
                let mut data = [0; 3];
                data[..length as usize].copy_from_slice(&b[..length as usize]);
                // Channel messages only.
                let time = from as i64 + time.max(0);
                if (0x80..0xf0).contains(&data[0]) && self.sent.len() < self.sent.capacity() {
                    self.sent.push((time as u32, data));
                }
            }
            at = next;
        }
    }

    /// Note what the run left in the control ports.
    fn read_back(&mut self) {
        for (index, port) in self.instance.ports.iter().enumerate() {
            if port.kind != Kind::Control {
                continue;
            }
            let value = self.instance.control(index);
            if port.trigger && port.input {
                store_f32(&self.instance.values[index], port.default);
            } else if !port.input {
                store_f32(&self.instance.values[index], value);
                if port.latency && value.is_finite() {
                    let frames = value.clamp(0.0, MAX_LATENCY).round() as u32;
                    if self.instance.latency.swap(frames, Ordering::AcqRel) != frames {
                        self.instance.timing_changed.store(true, Ordering::Release);
                    }
                }
            }
        }
    }

    /// Change a port's value at `time`.
    fn set(&mut self, time: u32, port: usize, value: f32) {
        self.events.push(Event::Param { time, port, value });
    }
}

impl Processor for Lv2Processor {
    fn start(&mut self) -> bool {
        true
    }

    fn stop(&mut self) {}

    fn reset(&mut self) {
        self.instance.deactivate();
        self.instance.activate();
    }

    fn begin(&mut self) {
        self.events.clear();
    }

    fn param(&mut self, time: u32, id: u32, value: f64) {
        if let Some(port) = self.instance.param_port(id) {
            let value = (value as f32).clamp(port.min, port.max);
            if value.is_finite() {
                let index = port.index as usize;
                self.set(time, index, value);
            }
        }
    }

    fn note(&mut self, time: u32, on: bool, channel: u8, key: u8, velocity: u8) {
        let status = if on { 0x90 } else { 0x80 };
        self.midi(time, [status | channel, key, velocity]);
    }

    fn midi(&mut self, time: u32, data: [u8; 3]) {
        self.events.push(Event::Midi { time, data });
    }

    fn transport(&mut self, time: u32, at: Transport) {
        self.events.push(Event::Transport { time, at });
    }

    fn input(&mut self, l: &[f32], r: &[f32], key: Option<(&[f32], &[f32])>) {
        let n = l.len().min(self.max_block);
        self.input[0][..n].copy_from_slice(&l[..n]);
        self.input[1][..n].copy_from_slice(&r[..n]);
        let (key_l, key_r) = self.input.split_at_mut(3);
        match key {
            Some((l, r)) => {
                key_l[2][..n].copy_from_slice(&l[..n]);
                key_r[0][..n].copy_from_slice(&r[..n]);
            }
            None => {
                key_l[2][..n].fill(0.0);
                key_r[0][..n].fill(0.0);
            }
        }
    }

    fn run(&mut self, n: usize, carried: Option<Transport>) {
        let layout = &self.instance.layout;
        let mut feed = |ports: &[u32], from: usize| {
            for (channel, &port) in ports.iter().enumerate() {
                if let Buffer::Samples(s) = &mut self.buffers[port as usize] {
                    if ports.len() == 1 {
                        for i in 0..n {
                            s[i] = 0.5 * (self.input[from][i] + self.input[from + 1][i]);
                        }
                    } else {
                        s[..n].copy_from_slice(&self.input[from + channel][..n]);
                    }
                }
            }
        };
        feed(&layout.inputs, 0);
        feed(&layout.sidechain, 2);

        self.sent.clear();
        let mut from = 0;
        while from < n {
            let to = self
                .events
                .iter()
                .filter_map(|e| match *e {
                    Event::Param { time, .. } if time as usize > from => Some(time as usize),
                    _ => None,
                })
                .min()
                .map_or(n, |t| t.min(n));
            self.run_piece(from, to, carried);
            from = to;
        }

        let outputs = &self.instance.layout.outputs;
        for (channel, out) in self.output.iter_mut().enumerate() {
            // A mono output is heard on both sides.
            let port = outputs.get(channel).or(outputs.first());
            match port.map(|&p| &self.buffers[p as usize]) {
                Some(Buffer::Samples(s)) => out[..n].copy_from_slice(&s[..n]),
                _ => out[..n].fill(0.0),
            }
        }
    }

    fn output(&mut self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len();
        l.copy_from_slice(&self.output[0][..n]);
        r.copy_from_slice(&self.output[1][..n]);
    }

    fn aux_outputs(&self) -> usize {
        self.instance.layout.aux.len()
    }

    fn aux_output(&mut self, port: usize, l: &mut [f32], r: &mut [f32]) {
        let n = l.len();
        let ports = self.instance.layout.aux.get(port);
        for (side, out) in [l, r].into_iter().enumerate() {
            let index = ports.and_then(|p| p.get(side).or(p.first()));
            match index.map(|&p| &self.buffers[p as usize]) {
                Some(Buffer::Samples(s)) => out.copy_from_slice(&s[..n]),
                _ => out.fill(0.0),
            }
        }
    }

    fn midi_out(&mut self, f: &mut dyn FnMut(u32, [u8; 3])) {
        for &(time, data) in &self.sent {
            f(time, data);
        }
    }

    fn flush(&mut self) {
        // The port buffers too: a plugin may read them when saving its state.
        for event in &self.events {
            if let Event::Param { port, value, .. } = *event {
                store_f32(&self.instance.values[port], value);
                self.instance.set_control(port, value);
            }
        }
    }
}
