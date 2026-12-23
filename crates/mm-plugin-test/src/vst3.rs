//! The VST3 side of the test plugins. [`crate::vst3_bundle`] puts the library
//! into a bundle folder.

#![allow(non_snake_case, clippy::missing_safety_doc)]
// The generated constants' integer types differ between platforms.
#![allow(clippy::unnecessary_cast)]

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{uid, Class, ComPtr, ComRef, ComWrapper, Interface};

use crate::{DELAY_FRAMES, MAX_DELAY_FRAMES, MULTI_PORTS, PORT_COUNT, TRANSPOSE};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Processor of a gain effect whose controller is a separate object.
    Gain,
    Sine,
    Delay,
    Late,
    Clock,
    Key,
    Ports,
    Multi,
    Transpose,
}

/// Word 4 of each class id is its number here plus one.
const KINDS: [(Kind, &str, &str); 9] = [
    (Kind::Gain, "Test Gain", "Fx"),
    (Kind::Sine, "Test Sine", "Instrument|Synth"),
    (Kind::Delay, "Test Delay", "Fx|Delay"),
    (Kind::Late, "Test Late", "Fx|Delay"),
    (Kind::Clock, "Test Clock", "Fx"),
    (Kind::Key, "Test Key", "Fx"),
    (Kind::Ports, "Test Ports", "Instrument|Sampler"),
    (Kind::Multi, "Test Multi", "Instrument|Sampler"),
    (Kind::Transpose, "Test Transpose", "Fx"),
];
const CONTROLLER: u32 = 100;

fn class(number: u32) -> TUID {
    uid(0x6D6D0001, 0x74657374, 0, number)
}

/// Parameter ids.
const GAIN: ParamID = 0;
const FAULT: ParamID = 1;
/// Read-only: whether the processor's message reached the controller.
const HEARD: ParamID = 2;
const DELAY: ParamID = 3;
const VOLUME: ParamID = 10;
/// Moved by pitch bend only, so not a setting.
const BEND: ParamID = 11;

struct Param {
    id: ParamID,
    name: &'static str,
    units: &'static str,
    steps: i32,
    default: f64,
    flags: i32,
}

fn params_of(kind: Kind) -> Vec<Param> {
    let auto = ParameterInfo_::ParameterFlags_::kCanAutomate as i32;
    let fixed = ParameterInfo_::ParameterFlags_::kIsReadOnly as i32;
    let param = |id, name, units, steps, default, flags| Param {
        id,
        name,
        units,
        steps,
        default,
        flags,
    };
    match kind {
        Kind::Gain => vec![
            param(GAIN, "Gain", "x", 0, 0.5, auto),
            param(FAULT, "Fault", "", 2, 0.0, auto),
            param(HEARD, "Heard", "", 1, 0.0, fixed),
        ],
        Kind::Sine => vec![
            param(VOLUME, "Volume", "", 0, 1.0, auto),
            param(BEND, "Bend", "", 0, 0.5, 0),
        ],
        Kind::Late => vec![param(
            DELAY,
            "Delay",
            "samples",
            MAX_DELAY_FRAMES as i32 - 1,
            (DELAY_FRAMES - 1) as f64 / (MAX_DELAY_FRAMES - 1) as f64,
            auto,
        )],
        _ => Vec::new(),
    }
}

fn copy_text(text: &str, out: &mut [c_char]) {
    let n = text.len().min(out.len() - 1);
    for (to, from) in out.iter_mut().zip(text.bytes().take(n)) {
        *to = from as c_char;
    }
    out[n] = 0;
}

fn copy_wide(text: &str, out: &mut [u16]) {
    let mut n = 0;
    for (to, from) in out.iter_mut().zip(text.encode_utf16().take(127)) {
        *to = from;
        n += 1;
    }
    out[n] = 0;
}

unsafe fn write(stream: *mut IBStream, bytes: &[u8]) -> tresult {
    let Some(stream) = ComRef::from_raw(stream) else {
        return kInvalidArgument;
    };
    let mut done = 0;
    stream.write(
        bytes.as_ptr() as *mut c_void,
        bytes.len() as int32,
        &mut done,
    )
}

unsafe fn read_value(stream: *mut IBStream) -> Option<f64> {
    let stream = ComRef::from_raw(stream)?;
    let mut bytes = [0u8; 8];
    let mut done = 0;
    stream.read(bytes.as_mut_ptr().cast(), 8, &mut done);
    (done == 8).then(|| f64::from_le_bytes(bytes))
}

/// A normalised value shared between threads.
struct Value(AtomicU64);

impl Value {
    fn new(v: f64) -> Self {
        Self(AtomicU64::new(v.to_bits()))
    }

    fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Acquire))
    }

    fn set(&self, v: f64) {
        self.0.store(v.to_bits(), Ordering::Release);
    }
}

/// What the audio thread keeps.
#[derive(Default)]
struct Audio {
    line: Vec<[f32; 2]>,
    at: usize,
    /// Held keys, their velocities and phases.
    voices: Vec<(i16, f32, f64)>,
}

/// A whole plugin in one object, or (for [`Kind::Gain`]) its processor.
struct Component {
    kind: Kind,
    params: Vec<Param>,
    values: Vec<Value>,
    audio: RefCell<Audio>,
    rate: Cell<f64>,
    latency: AtomicU32,
    host: Cell<*mut FUnknown>,
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
}

impl Component {
    fn new(kind: Kind) -> Self {
        let params = params_of(kind);
        Self {
            kind,
            values: params.iter().map(|p| Value::new(p.default)).collect(),
            params,
            audio: RefCell::default(),
            rate: Cell::new(48_000.0),
            latency: AtomicU32::new(match kind {
                Kind::Delay => DELAY_FRAMES as u32,
                _ => 0,
            }),
            host: Cell::new(std::ptr::null_mut()),
            handler: RefCell::new(None),
        }
    }

    fn value(&self, id: ParamID) -> f64 {
        let at = self.params.iter().position(|p| p.id == id);
        at.map_or(0.0, |i| self.values[i].get())
    }

    fn set(&self, id: ParamID, v: f64) {
        if let Some(i) = self.params.iter().position(|p| p.id == id) {
            self.values[i].set(v);
        }
    }

    fn delay(&self) -> usize {
        match self.kind {
            Kind::Delay => DELAY_FRAMES,
            _ => 1 + (self.value(DELAY) * (MAX_DELAY_FRAMES - 1) as f64).round() as usize,
        }
    }

    fn audio_buses(&self, dir: BusDirection) -> i32 {
        let input = dir == BusDirections_::kInput as BusDirection;
        match (self.kind, input) {
            (Kind::Sine, true) => 0,
            (Kind::Key, true) => 2,
            (Kind::Ports, false) => PORT_COUNT as i32,
            (Kind::Multi, false) => MULTI_PORTS as i32,
            (Kind::Multi, true) | (Kind::Transpose, _) => 0,
            _ => 1,
        }
    }
}

impl IPluginBaseTrait for Component {
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        self.host.set(context);
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IComponentTrait for Component {
    unsafe fn getControllerClassId(&self, classId: *mut TUID) -> tresult {
        if self.kind != Kind::Gain {
            return kNotImplemented;
        }
        *classId = class(CONTROLLER);
        kResultOk
    }

    unsafe fn setIoMode(&self, _: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, media: MediaType, dir: BusDirection) -> int32 {
        if media == MediaTypes_::kAudio as MediaType {
            self.audio_buses(dir)
        } else {
            let input = dir == BusDirections_::kInput as BusDirection;
            i32::from(match self.kind {
                Kind::Sine | Kind::Ports | Kind::Multi => input,
                Kind::Transpose => true,
                _ => false,
            })
        }
    }

    unsafe fn getBusInfo(
        &self,
        media: MediaType,
        dir: BusDirection,
        index: int32,
        bus: *mut BusInfo,
    ) -> tresult {
        if index < 0 || index >= self.getBusCount(media, dir) {
            return kInvalidArgument;
        }
        let bus = &mut *bus;
        bus.mediaType = media;
        bus.direction = dir;
        bus.channelCount = 2;
        let name = match (self.kind, index) {
            (Kind::Ports | Kind::Multi, n) if dir == BusDirections_::kOutput as BusDirection => {
                format!("Out {}", n + 1)
            }
            (_, 0) => "Main".to_string(),
            _ => "Sidechain".to_string(),
        };
        copy_wide(&name, &mut bus.name);
        bus.busType = if index == 0 {
            BusTypes_::kMain as BusType
        } else {
            BusTypes_::kAux as BusType
        };
        bus.flags = u32::from(index == 0);
        kResultOk
    }

    unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(&self, _: MediaType, _: BusDirection, _: int32, _: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        if state != 0 {
            let mut audio = self.audio.borrow_mut();
            audio.line = vec![[0.0; 2]; MAX_DELAY_FRAMES + 1];
            audio.at = 0;
            audio.voices.reserve(128);
        }
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        let Some(first) = read_value(state) else {
            return kResultFalse;
        };
        match self.kind {
            Kind::Gain => self.set(GAIN, first),
            Kind::Sine => self.set(VOLUME, first),
            Kind::Late => self.set(DELAY, first),
            _ => {}
        }
        kResultOk
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let first = match self.kind {
            Kind::Gain => self.value(GAIN),
            Kind::Sine => self.value(VOLUME),
            Kind::Late => self.value(DELAY),
            _ => 0.0,
        };
        write(state, &first.to_le_bytes())
    }
}

impl IAudioProcessorTrait for Component {
    unsafe fn setBusArrangements(
        &self,
        _: *mut SpeakerArrangement,
        _: int32,
        _: *mut SpeakerArrangement,
        _: int32,
    ) -> tresult {
        kResultOk
    }

    unsafe fn getBusArrangement(
        &self,
        _: BusDirection,
        _: int32,
        arr: *mut SpeakerArrangement,
    ) -> tresult {
        *arr = 0b11;
        kResultOk
    }

    unsafe fn canProcessSampleSize(&self, size: int32) -> tresult {
        if size == SymbolicSampleSizes_::kSample32 as int32 {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn getLatencySamples(&self) -> uint32 {
        self.latency.load(Ordering::Acquire)
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        self.rate.set((*setup).sampleRate);
        kResultOk
    }

    unsafe fn setProcessing(&self, state: TBool) -> tresult {
        if state == 0 {
            let mut audio = self.audio.borrow_mut();
            audio.line.fill([0.0; 2]);
            audio.voices.clear();
        }
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let data = &mut *data;
        let n = data.numSamples.max(0) as usize;
        // As some real plugins do: nothing is read from an empty call.
        if n == 0 {
            return kResultOk;
        }
        // Parameter changes: the last of each is enough for all but the
        // gain, which is applied on its frame.
        let mut steps: Vec<(usize, f64)> = Vec::new();
        let mut gain = self.value(GAIN);
        if let Some(changes) = ComRef::from_raw(data.inputParameterChanges) {
            for i in 0..changes.getParameterCount() {
                let Some(queue) = ComRef::from_raw(changes.getParameterData(i)) else {
                    continue;
                };
                let id = queue.getParameterId();
                for p in 0..queue.getPointCount() {
                    let (mut offset, mut value) = (0, 0.0);
                    queue.getPoint(p, &mut offset, &mut value);
                    self.set(id, value);
                    if id == GAIN {
                        steps.push((offset as usize, value));
                    }
                    if id == FAULT && value > 0.25 {
                        if value > 0.75 {
                            loop {
                                std::thread::sleep(std::time::Duration::from_secs(1));
                            }
                        }
                        std::process::abort();
                    }
                }
            }
        }
        if self.kind == Kind::Late {
            let wanted = self.delay() as u32;
            if self.latency.swap(wanted, Ordering::AcqRel) != wanted {
                if let Some(handler) = self.handler.borrow().as_ref() {
                    handler.restartComponent(RestartFlags_::kLatencyChanged as int32);
                }
            }
        }
        if self.kind == Kind::Transpose {
            transpose(data.inputEvents, data.outputEvents);
            return kResultOk;
        }
        let channel = |buses: *mut AudioBusBuffers, bus: usize, c: usize| -> &mut [f32] {
            let buffers = (*buses.add(bus)).__field0.channelBuffers32;
            std::slice::from_raw_parts_mut(*buffers.add(c), n)
        };
        let audio = &mut *self.audio.borrow_mut();
        let events = ComRef::from_raw(data.inputEvents);
        let mut notes: Vec<Event> = Vec::new();
        if let Some(events) = events {
            for i in 0..events.getEventCount() {
                let mut event: Event = std::mem::zeroed();
                if events.getEvent(i, &mut event) == kResultOk {
                    notes.push(event);
                }
            }
        }
        match self.kind {
            Kind::Gain => {
                for i in 0..n {
                    for &(at, v) in &steps {
                        if at == i {
                            gain = v;
                        }
                    }
                    for c in 0..2 {
                        channel(data.outputs, 0, c)[i] =
                            channel(data.inputs, 0, c)[i] * (2.0 * gain) as f32;
                    }
                }
            }
            Kind::Sine => {
                let bend = (self.value(BEND) - 0.5) * 4.0;
                let volume = self.value(VOLUME) as f32;
                let mut next = 0;
                for i in 0..n {
                    while next < notes.len() && notes[next].sampleOffset as usize <= i {
                        hold(&mut audio.voices, &notes[next]);
                        next += 1;
                    }
                    let mut sum = 0.0;
                    for (key, velocity, phase) in &mut audio.voices {
                        sum += 0.25 * *velocity * (*phase * std::f64::consts::TAU).sin() as f32;
                        let hz = 440.0 * ((f64::from(*key) - 69.0 + bend) / 12.0).exp2();
                        *phase = (*phase + hz / self.rate.get()).fract();
                    }
                    for c in 0..2 {
                        channel(data.outputs, 0, c)[i] = sum * volume;
                    }
                }
            }
            Kind::Delay | Kind::Late => {
                let delay = self.delay();
                let len = audio.line.len();
                for i in 0..n {
                    let at = audio.at;
                    audio.line[at] = [channel(data.inputs, 0, 0)[i], channel(data.inputs, 0, 1)[i]];
                    let from = audio.line[(at + len - delay) % len];
                    audio.at = (at + 1) % len;
                    channel(data.outputs, 0, 0)[i] = from[0];
                    channel(data.outputs, 0, 1)[i] = from[1];
                }
            }
            Kind::Clock => {
                use ProcessContext_::StatesAndFlags_ as Flags;
                if let Some(at) = data.processContext.as_ref() {
                    let playing = at.state & Flags::kPlaying as u32 != 0;
                    let sign = if playing { 1.0 } else { -1.0 };
                    if at.state & Flags::kTempoValid as u32 != 0 {
                        for i in 0..n {
                            let beats = at.projectTimeMusic
                                + i as f64 / self.rate.get() * at.tempo / 60.0
                                    * f64::from(u8::from(playing));
                            channel(data.outputs, 0, 0)[i] = (sign * at.tempo / 1000.0) as f32;
                            channel(data.outputs, 0, 1)[i] = (beats / 1000.0) as f32;
                        }
                    }
                }
            }
            Kind::Key => {
                for c in 0..2 {
                    for i in 0..n {
                        channel(data.outputs, 0, c)[i] =
                            channel(data.inputs, 0, c)[i] + channel(data.inputs, 1, c)[i];
                    }
                }
            }
            Kind::Multi => {
                let mut next = 0;
                for i in 0..n {
                    while next < notes.len() && notes[next].sampleOffset as usize <= i {
                        hold(&mut audio.voices, &notes[next]);
                        next += 1;
                    }
                    for port in 0..MULTI_PORTS as usize {
                        let value: f32 = audio
                            .voices
                            .iter()
                            .filter(|v| v.0 as usize % MULTI_PORTS as usize == port)
                            .map(|v| v.1)
                            .sum();
                        for c in 0..2 {
                            channel(data.outputs, port, c)[i] = value;
                        }
                    }
                }
            }
            Kind::Transpose => {}
            Kind::Ports => {
                for c in 0..2 {
                    for i in 0..n {
                        channel(data.outputs, 0, c)[i] = channel(data.inputs, 0, c)[i];
                    }
                }
            }
        }
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        match self.kind {
            Kind::Delay => DELAY_FRAMES as u32,
            _ => 0,
        }
    }
}

/// Keep the list of held keys.
unsafe fn hold(voices: &mut Vec<(i16, f32, f64)>, e: &Event) {
    let kind = u32::from(e.r#type);
    if kind == Event_::EventTypes_::kNoteOnEvent as u32 {
        let on = e.__field0.noteOn;
        voices.push((on.pitch, on.velocity, 0.0));
    } else if kind == Event_::EventTypes_::kNoteOffEvent as u32 {
        let off = e.__field0.noteOff;
        voices.retain(|v| v.0 != off.pitch);
    }
}

/// Send every note on and off [`TRANSPOSE`] keys up.
unsafe fn transpose(input: *mut IEventList, output: *mut IEventList) {
    let (Some(input), Some(output)) = (ComRef::from_raw(input), ComRef::from_raw(output)) else {
        return;
    };
    for i in 0..input.getEventCount() {
        let mut event: Event = std::mem::zeroed();
        if input.getEvent(i, &mut event) != kResultOk {
            continue;
        }
        let kind = u32::from(event.r#type);
        if kind == Event_::EventTypes_::kNoteOnEvent as u32 {
            event.__field0.noteOn.pitch += i16::from(TRANSPOSE);
        } else if kind == Event_::EventTypes_::kNoteOffEvent as u32 {
            event.__field0.noteOff.pitch += i16::from(TRANSPOSE);
        } else {
            continue;
        }
        output.addEvent(&mut event);
    }
}

/// The controller half, on the same object for every kind but the gain.
impl IEditControllerTrait for Component {
    unsafe fn setComponentState(&self, _: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn setState(&self, _: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> int32 {
        self.params.len() as int32
    }

    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        parameter_info(&self.params, index, info)
    }

    unsafe fn getParamStringByValue(
        &self,
        id: ParamID,
        value: ParamValue,
        string: *mut String128,
    ) -> tresult {
        show(&self.params, id, value, string)
    }

    unsafe fn getParamValueByString(
        &self,
        _: ParamID,
        _: *mut TChar,
        _: *mut ParamValue,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn normalizedParamToPlain(&self, _: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn plainParamToNormalized(&self, _: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        self.value(id)
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        self.set(id, value);
        kResultOk
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        *self.handler.borrow_mut() = ComRef::from_raw(handler).map(|h| h.to_com_ptr());
        kResultOk
    }

    unsafe fn createView(&self, _: FIDString) -> *mut IPlugView {
        std::ptr::null_mut()
    }
}

impl IMidiMappingTrait for Component {
    unsafe fn getMidiControllerAssignment(
        &self,
        _: int32,
        _: int16,
        number: CtrlNumber,
        id: *mut ParamID,
    ) -> tresult {
        if self.kind != Kind::Sine {
            return kResultFalse;
        }
        *id = match number {
            7 => VOLUME,
            129 => BEND,
            _ => return kResultFalse,
        };
        kResultOk
    }
}

unsafe fn parameter_info(params: &[Param], index: int32, info: *mut ParameterInfo) -> tresult {
    let Some(p) = usize::try_from(index).ok().and_then(|i| params.get(i)) else {
        return kInvalidArgument;
    };
    let info = &mut *info;
    info.id = p.id;
    copy_wide(p.name, &mut info.title);
    copy_wide(p.name, &mut info.shortTitle);
    copy_wide(p.units, &mut info.units);
    info.stepCount = p.steps;
    info.defaultNormalizedValue = p.default;
    info.unitId = 0;
    info.flags = p.flags;
    kResultOk
}

unsafe fn show(params: &[Param], id: ParamID, value: f64, string: *mut String128) -> tresult {
    let Some(p) = params.iter().find(|p| p.id == id) else {
        return kInvalidArgument;
    };
    let text = match p.steps {
        0 => format!("{:.2}", value * if id == GAIN { 2.0 } else { 1.0 }),
        n => format!("{}", (value * f64::from(n)).round()),
    };
    copy_wide(&text, &mut *string);
    kResultOk
}

impl Class for Component {
    type Interfaces = (IComponent, IAudioProcessor, IEditController, IMidiMapping);
}

/// The gain's processor: the same, without the controller's interfaces, and
/// with a message to send.
struct Processor(Component);

impl Class for Processor {
    type Interfaces = (IComponent, IAudioProcessor, IConnectionPoint);
}

macro_rules! forward {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
        $(unsafe fn $name(&self $(, $arg: $ty)*) -> $ret {
            self.0.$name($($arg),*)
        })*
    };
}

impl IPluginBaseTrait for Processor {
    forward! {
        fn initialize(&self, context: *mut FUnknown) -> tresult;
        fn terminate(&self) -> tresult;
    }
}

impl IComponentTrait for Processor {
    forward! {
        fn getControllerClassId(&self, classId: *mut TUID) -> tresult;
        fn setIoMode(&self, mode: IoMode) -> tresult;
        fn getBusCount(&self, media: MediaType, dir: BusDirection) -> int32;
        fn getBusInfo(&self, media: MediaType, dir: BusDirection, index: int32, bus: *mut BusInfo) -> tresult;
        fn getRoutingInfo(&self, a: *mut RoutingInfo, b: *mut RoutingInfo) -> tresult;
        fn activateBus(&self, media: MediaType, dir: BusDirection, index: int32, state: TBool) -> tresult;
        fn setActive(&self, state: TBool) -> tresult;
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        IComponentTrait::setState(&self.0, state)
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        IComponentTrait::getState(&self.0, state)
    }
}

impl IAudioProcessorTrait for Processor {
    forward! {
        fn setBusArrangements(&self, a: *mut SpeakerArrangement, n: int32, b: *mut SpeakerArrangement, m: int32) -> tresult;
        fn getBusArrangement(&self, dir: BusDirection, index: int32, arr: *mut SpeakerArrangement) -> tresult;
        fn canProcessSampleSize(&self, size: int32) -> tresult;
        fn getLatencySamples(&self) -> uint32;
        fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult;
        fn setProcessing(&self, state: TBool) -> tresult;
        fn process(&self, data: *mut ProcessData) -> tresult;
        fn getTailSamples(&self) -> uint32;
    }
}

impl IConnectionPointTrait for Processor {
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        let (Some(other), Some(host)) =
            (ComRef::from_raw(other), ComRef::from_raw(self.0.host.get()))
        else {
            return kResultFalse;
        };
        let Some(host) = host.cast::<IHostApplication>() else {
            return kResultFalse;
        };
        let mut iid = IMessage::IID.map(|b| b as c_char);
        let mut cid = iid;
        let mut object = std::ptr::null_mut();
        if host.createInstance(&mut cid, &mut iid, &mut object) != kResultOk {
            return kResultFalse;
        }
        let Some(message) = ComPtr::from_raw(object.cast::<IMessage>()) else {
            return kResultFalse;
        };
        message.setMessageID(c"hello".as_ptr());
        if let Some(list) = ComRef::from_raw(message.getAttributes()) {
            list.setFloat(c"value".as_ptr(), 1.0);
        }
        other.notify(message.as_ptr())
    }

    unsafe fn disconnect(&self, _: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn notify(&self, _: *mut IMessage) -> tresult {
        kResultOk
    }
}

/// The gain's controller.
struct Controller {
    params: Vec<Param>,
    values: Vec<Value>,
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
}

impl Controller {
    fn new() -> Self {
        let params = params_of(Kind::Gain);
        Self {
            values: params.iter().map(|p| Value::new(p.default)).collect(),
            params,
            handler: RefCell::default(),
        }
    }
}

impl Class for Controller {
    type Interfaces = (IEditController, IConnectionPoint);
}

impl IPluginBaseTrait for Controller {
    unsafe fn initialize(&self, _: *mut FUnknown) -> tresult {
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IEditControllerTrait for Controller {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        match read_value(state) {
            Some(gain) => {
                self.values[GAIN as usize].set(gain);
                kResultOk
            }
            None => kResultFalse,
        }
    }

    unsafe fn setState(&self, _: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getState(&self, _: *mut IBStream) -> tresult {
        kResultOk
    }

    unsafe fn getParameterCount(&self) -> int32 {
        self.params.len() as int32
    }

    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        parameter_info(&self.params, index, info)
    }

    unsafe fn getParamStringByValue(
        &self,
        id: ParamID,
        value: ParamValue,
        string: *mut String128,
    ) -> tresult {
        show(&self.params, id, value, string)
    }

    unsafe fn getParamValueByString(
        &self,
        _: ParamID,
        _: *mut TChar,
        _: *mut ParamValue,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn normalizedParamToPlain(&self, _: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn plainParamToNormalized(&self, _: ParamID, value: ParamValue) -> ParamValue {
        value
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        self.values.get(id as usize).map_or(0.0, Value::get)
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        if let Some(v) = self.values.get(id as usize) {
            v.set(value);
        }
        kResultOk
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        *self.handler.borrow_mut() = ComRef::from_raw(handler).map(|h| h.to_com_ptr());
        kResultOk
    }

    unsafe fn createView(&self, _: FIDString) -> *mut IPlugView {
        crate::vst3_view::create(self.handler.borrow().clone())
    }
}

impl IConnectionPointTrait for Controller {
    unsafe fn connect(&self, _: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn disconnect(&self, _: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn notify(&self, message: *mut IMessage) -> tresult {
        let Some(message) = ComRef::from_raw(message) else {
            return kInvalidArgument;
        };
        let mut value = 0.0;
        if std::ffi::CStr::from_ptr(message.getMessageID()) == c"hello" {
            if let Some(list) = ComRef::from_raw(message.getAttributes()) {
                list.getFloat(c"value".as_ptr(), &mut value);
            }
        }
        self.values[HEARD as usize].set(value);
        kResultOk
    }
}

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory2,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        copy_text("music-machines", &mut (*info).vendor);
        kResultOk
    }

    unsafe fn countClasses(&self) -> int32 {
        KINDS.len() as int32 + 1
    }

    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        let info = &mut *info;
        info.cardinality = 0x7FFF_FFFF;
        match usize::try_from(index).ok().and_then(|i| KINDS.get(i)) {
            Some((_, name, _)) => {
                info.cid = class(index as u32 + 1);
                copy_text("Audio Module Class", &mut info.category);
                copy_text(name, &mut info.name);
            }
            None => {
                info.cid = class(CONTROLLER);
                copy_text("Component Controller Class", &mut info.category);
                copy_text("Test Gain Controller", &mut info.name);
            }
        }
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut c_void,
    ) -> tresult {
        let cid = *(cid as *const TUID);
        let unknown = if cid == class(CONTROLLER) {
            ComWrapper::new(Controller::new()).to_com_ptr::<FUnknown>()
        } else {
            match (1..=KINDS.len() as u32).find(|&n| cid == class(n)) {
                Some(n) => match KINDS[n as usize - 1].0 {
                    Kind::Gain => ComWrapper::new(Processor(Component::new(Kind::Gain)))
                        .to_com_ptr::<FUnknown>(),
                    kind => ComWrapper::new(Component::new(kind)).to_com_ptr::<FUnknown>(),
                },
                None => None,
            }
        };
        let Some(unknown) = unknown else {
            return kInvalidArgument;
        };
        let ptr = unknown.as_ptr();
        ((*(*ptr).vtbl).queryInterface)(ptr, iid as *const TUID, obj)
    }
}

impl IPluginFactory2Trait for Factory {
    unsafe fn getClassInfo2(&self, index: int32, info: *mut PClassInfo2) -> tresult {
        let Some((_, name, kinds)) = usize::try_from(index).ok().and_then(|i| KINDS.get(i)) else {
            return kInvalidArgument;
        };
        let info = &mut *info;
        info.cid = class(index as u32 + 1);
        copy_text("Audio Module Class", &mut info.category);
        copy_text(name, &mut info.name);
        copy_text(kinds, &mut info.subCategories);
        copy_text("music-machines", &mut info.vendor);
        copy_text("1.0", &mut info.version);
        kResultOk
    }
}

#[no_mangle]
extern "system" fn ModuleEntry(_: *mut c_void) -> bool {
    // A copy in a bundle with one of these names misbehaves while being loaded.
    true
}

#[no_mangle]
extern "system" fn ModuleExit() -> bool {
    true
}

#[no_mangle]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory)
        .to_com_ptr::<IPluginFactory>()
        .map_or(std::ptr::null_mut(), ComPtr::into_raw)
}
