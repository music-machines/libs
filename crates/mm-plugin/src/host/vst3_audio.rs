//! The VST3 audio thread's side: buses, events and `process`.

// The traits' own argument names.
#![allow(non_snake_case)]
// The generated constants' integer types differ between platforms.
#![allow(clippy::unnecessary_cast)]

use std::sync::Arc;

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper};

use crate::types::Transport;

use super::audio::bar_of;
use super::backend::Processor;
use super::vst3::{Vst3, CONTROLLERS};
use super::vst3_com::{Changes, Events};

/// Silence run to hand over parameter changes while no audio is flowing.
const FLUSH_FRAMES: usize = 32;

/// The buffers for one direction's buses.
struct Buses {
    /// Sample storage, per bus and channel, reached through `pointers`.
    _data: Vec<Vec<Vec<f32>>>,
    /// Channel pointers into `data`, per bus.
    pointers: Vec<Vec<*mut f32>>,
    buffers: Vec<AudioBusBuffers>,
}

impl Buses {
    fn new(channels: &[u32], max_block: usize) -> Self {
        let mut data: Vec<Vec<Vec<f32>>> = channels
            .iter()
            .map(|&n| (0..n).map(|_| vec![0.0; max_block]).collect())
            .collect();
        let mut pointers: Vec<Vec<*mut f32>> = data
            .iter_mut()
            .map(|bus| bus.iter_mut().map(|c| c.as_mut_ptr()).collect())
            .collect();
        let buffers = pointers
            .iter_mut()
            .map(|bus| AudioBusBuffers {
                numChannels: bus.len() as int32,
                silenceFlags: 0,
                __field0: AudioBusBuffers__type0 {
                    channelBuffers32: bus.as_mut_ptr(),
                },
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
        for bus in &self.pointers {
            for &channel in bus {
                // SAFETY: each channel holds `max_block >= n` samples.
                unsafe { std::ptr::write_bytes(channel, 0, n) };
            }
        }
        for buffer in &mut self.buffers {
            buffer.silenceFlags = 0;
        }
    }

    fn channel(&mut self, bus: usize, c: usize, n: usize) -> Option<&mut [f32]> {
        let pointer = *self.pointers.get(bus)?.get(c)?;
        // SAFETY: each channel holds `max_block >= n` samples, and the plugin is
        // not running while the slice is alive.
        Some(unsafe { std::slice::from_raw_parts_mut(pointer, n) })
    }
}

/// A list the plugin is handed, and the pointer it is handed as.
struct Shared<T: vst3::Class, I: vst3::Interface> {
    object: ComWrapper<T>,
    pointer: ComPtr<I>,
}

macro_rules! shared {
    ($t:ty, $i:ty) => {
        impl Default for Shared<$t, $i> {
            fn default() -> Self {
                let object = ComWrapper::new(<$t>::default());
                let pointer = object.to_com_ptr::<$i>().expect("it implements this");
                Self { object, pointer }
            }
        }
    };
}
shared!(Changes, IParameterChanges);
shared!(Events, IEventList);

pub(super) struct Vst3Processor {
    instance: Arc<Vst3>,
    max_block: usize,
    inputs: Buses,
    outputs: Buses,
    changes: Shared<Changes, IParameterChanges>,
    changed: Shared<Changes, IParameterChanges>,
    events: Shared<Events, IEventList>,
    sent: Shared<Events, IEventList>,
    /// What was said about the song at frame 0 of this block.
    said: Option<Transport>,
    steady_time: i64,
}

impl Vst3Processor {
    pub fn new(instance: Arc<Vst3>, max_block: usize) -> Self {
        Self {
            inputs: Buses::new(&instance.inputs, max_block),
            outputs: Buses::new(&instance.outputs, max_block),
            changes: Shared::<Changes, IParameterChanges>::default(),
            changed: Shared::<Changes, IParameterChanges>::default(),
            events: Shared::<Events, IEventList>::default(),
            sent: Shared::<Events, IEventList>::default(),
            said: None,
            steady_time: 0,
            instance,
            max_block,
        }
    }

    fn context(&self, at: Option<Transport>) -> ProcessContext {
        use ProcessContext_::StatesAndFlags_ as Flags;
        // SAFETY: plain numbers, for which zero means "not given".
        let mut context: ProcessContext = unsafe { std::mem::zeroed() };
        context.sampleRate = self.instance.sample_rate;
        context.continousTimeSamples = self.steady_time;
        let mut state = Flags::kContTimeValid as u32;
        if let Some(at) = at {
            state |= Flags::kTempoValid as u32
                | Flags::kTimeSigValid as u32
                | Flags::kProjectTimeMusicValid as u32
                | Flags::kBarPositionValid as u32;
            if at.playing {
                state |= Flags::kPlaying as u32;
            }
            context.projectTimeSamples = (at.seconds * self.instance.sample_rate).round() as i64;
            context.projectTimeMusic = at.beats;
            context.barPositionMusic = bar_of(&at).1;
            context.tempo = at.tempo;
            context.timeSigNumerator = i32::from(at.numerator);
            context.timeSigDenominator = i32::from(at.denominator);
        }
        context.state = state;
        context
    }

    fn event(&mut self, time: u32, kind: u16, body: Event__type0) {
        self.events.object.list.borrow_mut().push(Event {
            busIndex: 0,
            sampleOffset: time as int32,
            ppqPosition: 0.0,
            flags: 0,
            r#type: kind,
            __field0: body,
        });
    }

    fn call(&mut self, n: usize, at: Option<Transport>) {
        let mut context = self.context(at);
        let mut data = ProcessData {
            processMode: self.instance.mode(),
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as int32,
            numSamples: n as int32,
            numInputs: self.inputs.buffers.len() as int32,
            numOutputs: self.outputs.buffers.len() as int32,
            inputs: self.inputs.buffers.as_mut_ptr(),
            outputs: self.outputs.buffers.as_mut_ptr(),
            inputParameterChanges: self.changes.pointer.as_ptr(),
            outputParameterChanges: self.changed.pointer.as_ptr(),
            inputEvents: self.events.pointer.as_ptr(),
            outputEvents: self.sent.pointer.as_ptr(),
            processContext: &mut context,
        };
        // SAFETY: active and processing, on the audio thread; every pointer in
        // `data` is valid for `n` frames for the duration of the call.
        let result = unsafe { self.instance.processor.process(&mut data) };
        if result != kResultOk && result != kResultTrue {
            self.outputs.clear(n);
        }
        // The controller learns both what was set here and what the plugin
        // changed itself.
        let mut any = false;
        self.changes.object.last_values(|_, _| any = true);
        self.changed.object.last_values(|_, _| any = true);
        if any {
            let mut echoed = self
                .instance
                .echoed
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for list in [&self.changes.object, &self.changed.object] {
                list.last_values(|id, value| {
                    echoed.insert(id, value);
                });
            }
        }
    }
}

impl Processor for Vst3Processor {
    fn start(&mut self) -> bool {
        // SAFETY: the plugin is active and this is its audio thread. Many answer
        // "not implemented", which is fine.
        unsafe { self.instance.processor.setProcessing(1) };
        true
    }

    fn stop(&mut self) {
        // SAFETY: as above.
        unsafe { self.instance.processor.setProcessing(0) };
    }

    fn reset(&mut self) {
        self.stop();
        self.start();
    }

    fn begin(&mut self) {
        self.changes.object.clear();
        self.changed.object.clear();
        self.events.object.list.borrow_mut().clear();
        self.sent.object.list.borrow_mut().clear();
        self.said = None;
    }

    fn param(&mut self, time: u32, id: u32, value: f64) {
        if let Some(meta) = self.instance.params.get(&id) {
            self.changes
                .object
                .add(id, time as int32, meta.normalised(value));
        }
    }

    fn note(&mut self, time: u32, on: bool, channel: u8, key: u8, velocity: u8) {
        if !self.instance.notes {
            return;
        }
        let (channel, pitch) = (i16::from(channel), i16::from(key));
        let velocity = f32::from(velocity) / 127.0;
        if on {
            let noteOn = NoteOnEvent {
                channel,
                pitch,
                tuning: 0.0,
                velocity,
                length: 0,
                noteId: -1,
            };
            let kind = Event_::EventTypes_::kNoteOnEvent as u16;
            self.event(time, kind, Event__type0 { noteOn });
        } else {
            let noteOff = NoteOffEvent {
                channel,
                pitch,
                velocity,
                noteId: -1,
                tuning: 0.0,
            };
            let kind = Event_::EventTypes_::kNoteOffEvent as u16;
            self.event(time, kind, Event__type0 { noteOff });
        }
    }

    /// VST3 has no MIDI: controllers move the parameters the plugin maps them
    /// to, and a program change its program parameter.
    fn midi(&mut self, time: u32, data: [u8; 3]) {
        if !self.instance.notes {
            return;
        }
        let [status, a, b] = data;
        let channel = usize::from(status & 15);
        let seven = |v: u8| f64::from(v & 127) / 127.0;
        let (number, value) = match status & 0xf0 {
            0xb0 => (usize::from(a & 127), seven(b)),
            0xd0 => (128, seven(a)),
            0xe0 => {
                let bend = u16::from(a & 127) | (u16::from(b & 127) << 7);
                (129, f64::from(bend) / 16383.0)
            }
            0xa0 => {
                let polyPressure = PolyPressureEvent {
                    channel: channel as i16,
                    pitch: i16::from(a & 127),
                    pressure: seven(b) as f32,
                    noteId: -1,
                };
                let kind = Event_::EventTypes_::kPolyPressureEvent as u16;
                return self.event(time, kind, Event__type0 { polyPressure });
            }
            0xc0 => {
                let Some(id) = self.instance.program else {
                    return;
                };
                let steps = self.instance.params.get(&id).map_or(0, |m| m.steps);
                if steps > 0 {
                    let value = (f64::from(a) / f64::from(steps)).min(1.0);
                    self.changes.object.add(id, time as int32, value);
                }
                return;
            }
            _ => return,
        };
        if let Some(&Some(id)) = self.instance.midi_map.get(channel * CONTROLLERS + number) {
            self.changes.object.add(id, time as int32, value);
        }
    }

    fn transport(&mut self, time: u32, at: Transport) {
        if time == 0 {
            self.said = Some(at);
        }
    }

    fn input(&mut self, l: &[f32], r: &[f32], key: Option<(&[f32], &[f32])>) {
        let n = l.len().min(self.max_block);
        self.inputs.clear(n);
        fill(&mut self.inputs, 0, l, r, n);
        if let Some((l, r)) = key {
            fill(&mut self.inputs, 1, l, r, n);
        }
    }

    fn run(&mut self, n: usize, carried: Option<Transport>) {
        self.outputs.clear(n);
        self.call(n, self.said.or(carried));
        self.steady_time += n as i64;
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
        for event in self.sent.object.list.borrow().iter() {
            let time = event.sampleOffset.max(0) as u32;
            let kind = u32::from(event.r#type);
            // SAFETY: the type says which member the plugin wrote.
            unsafe {
                if kind == Event_::EventTypes_::kNoteOnEvent as u32 {
                    let on = event.__field0.noteOn;
                    let velocity = (on.velocity * 127.0).round().clamp(1.0, 127.0) as u8;
                    let status = 0x90 | (on.channel as u8 & 15);
                    f(time, [status, on.pitch as u8 & 127, velocity]);
                } else if kind == Event_::EventTypes_::kNoteOffEvent as u32 {
                    let off = event.__field0.noteOff;
                    let velocity = (off.velocity * 127.0).round().clamp(0.0, 127.0) as u8;
                    let status = 0x80 | (off.channel as u8 & 15);
                    f(time, [status, off.pitch as u8 & 127, velocity]);
                } else if kind == Event_::EventTypes_::kLegacyMIDICCOutEvent as u32 {
                    let out = event.__field0.midiCCOut;
                    let channel = out.channel as u8 & 15;
                    let (value, high) = (out.value as u8 & 127, out.value2 as u8 & 127);
                    match out.controlNumber {
                        n @ 0..=127 => f(time, [0xb0 | channel, n, value]),
                        // Aftertouch and pitch bend have numbers of their own.
                        128 => f(time, [0xd0 | channel, value, 0]),
                        129 => f(time, [0xe0 | channel, value, high]),
                        _ => {}
                    }
                }
            }
        }
    }

    /// VST3 allows a call with no samples for this, but some plugins return
    /// from one before reading the changes: a little silence reaches them all.
    fn flush(&mut self) {
        let n = FLUSH_FRAMES.min(self.max_block);
        self.inputs.clear(n);
        self.outputs.clear(n);
        self.call(n, None);
    }
}

/// Read `bus` as stereo.
fn stereo(buses: &mut Buses, bus: usize, l: &mut [f32], r: &mut [f32]) {
    let n = l.len();
    l.fill(0.0);
    if let Some(left) = buses.channel(bus, 0, n) {
        l.copy_from_slice(left);
    }
    match buses.channel(bus, 1, n) {
        Some(right) => r.copy_from_slice(right),
        None => r.copy_from_slice(l),
    }
}

/// Put a stereo signal into `bus`, averaged if the bus is mono.
fn fill(buses: &mut Buses, bus: usize, l: &[f32], r: &[f32], n: usize) {
    let mono = buses.pointers.get(bus).is_some_and(|b| b.len() == 1);
    if let Some(left) = buses.channel(bus, 0, n) {
        if mono {
            for (i, s) in left.iter_mut().enumerate() {
                *s = 0.5 * (l[i] + r[i]);
            }
        } else {
            left.copy_from_slice(&l[..n]);
        }
    }
    if let Some(right) = buses.channel(bus, 1, n) {
        right.copy_from_slice(&r[..n]);
    }
}
