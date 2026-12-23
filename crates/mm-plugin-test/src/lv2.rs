//! The LV2 test plugins: what [`crate::lv2_bundle`] describes in Turtle.

use std::ffi::{c_char, c_void, CStr};

use crate::TRANSPOSE;

type Handle = *mut c_void;

#[repr(C)]
struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
pub struct Descriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(
        *const Descriptor,
        f64,
        *const c_char,
        *const *const Feature,
    ) -> Handle,
    connect_port: unsafe extern "C" fn(Handle, u32, *mut c_void),
    activate: unsafe extern "C" fn(Handle),
    run: unsafe extern "C" fn(Handle, u32),
    deactivate: Option<unsafe extern "C" fn(Handle)>,
    cleanup: unsafe extern "C" fn(Handle),
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

// SAFETY: constant data.
unsafe impl Sync for Descriptor {}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct WorkerSchedule {
    handle: *mut c_void,
    schedule_work: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> i32,
}

type Respond = unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> i32;
type Store = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> i32;
type Retrieve =
    unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
struct WorkerInterface {
    work: unsafe extern "C" fn(Handle, Respond, *mut c_void, u32, *const c_void) -> i32,
    work_response: unsafe extern "C" fn(Handle, u32, *const c_void) -> i32,
    end_run: Option<unsafe extern "C" fn(Handle) -> i32>,
}

#[repr(C)]
struct StateInterface {
    save: unsafe extern "C" fn(Handle, Store, *mut c_void, u32, *const *const Feature) -> i32,
    restore: unsafe extern "C" fn(Handle, Retrieve, *mut c_void, u32, *const *const Feature) -> i32,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Gain,
    Delay,
    Sine,
    Sidechain,
    Clock,
    Worker,
    Multi,
    Transpose,
}

const MAX_DELAY: usize = 4096;

#[derive(Default, Clone, Copy)]
struct Urids {
    midi: u32,
    object: u32,
    position: u32,
    beat: u32,
    bpm: u32,
    speed: u32,
    float: u32,
    urid: u32,
    factor: u32,
    kind: u32,
    sequence: u32,
}

struct Plugin {
    kind: Kind,
    ports: [*mut c_void; 8],
    rate: f64,
    urids: Urids,
    schedule: *const WorkerSchedule,
    ring: Vec<[f32; 2]>,
    at: usize,
    notes: Vec<(u8, f64)>,
    /// Tempo, beats and speed, once told.
    song: Option<(f64, f64, f64)>,
    /// The worker's: what it made of the `load` port.
    factor: f32,
    loaded: f32,
    /// A property that is itself a URI's number, checked on restore.
    kind_urid: u32,
}

impl Plugin {
    fn control(&self, port: usize) -> f32 {
        // SAFETY: connected to one float.
        unsafe { *self.ports[port].cast::<f32>() }
    }

    fn set_control(&self, port: usize, value: f32) {
        // SAFETY: connected to one float.
        unsafe { *self.ports[port].cast::<f32>() = value };
    }

    fn audio<'a>(&self, port: usize, n: usize) -> &'a mut [f32] {
        // SAFETY: connected to at least `n` samples.
        unsafe { std::slice::from_raw_parts_mut(self.ports[port].cast(), n) }
    }

    /// The events of the atom sequence on `port`: frame, type and body.
    fn events(&self, port: usize, mut f: impl FnMut(usize, u32, *const u8)) {
        let base = self.ports[port].cast::<u8>().cast_const();
        // SAFETY: the host connects a well-formed sequence.
        unsafe {
            let size = base.cast::<u32>().read() as usize;
            let mut at = 16;
            while at < 8 + size {
                let frame = base.add(at).cast::<i64>().read();
                let size = base.add(at + 8).cast::<u32>().read() as usize;
                let type_ = base.add(at + 12).cast::<u32>().read();
                f(frame as usize, type_, base.add(at + 16));
                at += 16 + size.div_ceil(8) * 8;
            }
        }
    }

    /// Write every note of port 0 into the sequence on port 1, [`TRANSPOSE`]
    /// keys up.
    fn transpose(&self) {
        let out = self.ports[1].cast::<u8>();
        // SAFETY: the host connects a buffer whose size says what it holds.
        unsafe {
            let capacity = out.cast::<u32>().read() as usize;
            let mut at = 16;
            self.events(0, |frame, type_, body| {
                if type_ != self.urids.midi || at + 24 > 8 + capacity {
                    return;
                }
                // A note has three bytes.
                let [status, key, velocity] = [*body, *body.add(1), *body.add(2)];
                if !matches!(status & 0xf0, 0x80 | 0x90) {
                    return;
                }
                let key = (key + TRANSPOSE).min(127);
                // There is room for one more event.
                out.add(at).cast::<i64>().write(frame as i64);
                out.add(at + 8).cast::<u32>().write(3);
                out.add(at + 12).cast::<u32>().write(self.urids.midi);
                out.add(at + 16)
                    .cast::<[u8; 3]>()
                    .write([status, key, velocity]);
                at += 24;
            });
            out.cast::<u32>().write(at as u32 - 8);
            out.add(4).cast::<u32>().write(self.urids.sequence);
            out.add(8).cast::<u64>().write(0);
        }
    }

    fn run(&mut self, n: usize) {
        match self.kind {
            Kind::Gain => {
                match self.control(5) as u32 {
                    1 => std::process::abort(),
                    2 => loop {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    },
                    _ => {}
                }
                let gain = self.control(4) / self.control(6).max(1.0);
                for c in 0..2 {
                    let (input, out) = (self.audio(c, n), self.audio(2 + c, n));
                    for i in 0..n {
                        out[i] = input[i] * gain;
                    }
                }
            }
            Kind::Delay => {
                let delay = (self.control(4) as usize).clamp(1, MAX_DELAY);
                let (l, r) = (self.audio(0, n), self.audio(1, n));
                let (ol, or) = (self.audio(2, n), self.audio(3, n));
                for i in 0..n {
                    self.ring[self.at] = [l[i], r[i]];
                    let from = (self.at + self.ring.len() - delay) % self.ring.len();
                    [ol[i], or[i]] = self.ring[from];
                    self.at = (self.at + 1) % self.ring.len();
                }
                self.set_control(5, delay as f32);
            }
            Kind::Sine => {
                let level = self.control(2);
                let out = self.audio(1, n);
                let mut messages = Vec::new();
                self.events(0, |frame, type_, body| {
                    if type_ == self.urids.midi {
                        // SAFETY: a MIDI message of at least two bytes.
                        messages.push((frame, unsafe { [*body, *body.add(1), *body.add(2)] }));
                    }
                });
                let mut next = 0;
                for (i, sample) in out.iter_mut().enumerate() {
                    while next < messages.len() && messages[next].0 <= i {
                        let [status, key, velocity] = messages[next].1;
                        self.notes.retain(|(k, _)| *k != key);
                        if status & 0xf0 == 0x90 && velocity > 0 {
                            self.notes.push((key, 0.0));
                        }
                        next += 1;
                    }
                    *sample = 0.0;
                    for (key, phase) in &mut self.notes {
                        *sample += 0.25 * level * (*phase * std::f64::consts::TAU).sin() as f32;
                        let hz = 440.0 * 2f64.powf((f64::from(*key) - 69.0) / 12.0);
                        *phase = (*phase + hz / self.rate).fract();
                    }
                }
            }
            Kind::Sidechain => {
                for c in 0..2 {
                    let (input, key, out) =
                        (self.audio(c, n), self.audio(2 + c, n), self.audio(4 + c, n));
                    for i in 0..n {
                        out[i] = input[i] + key[i];
                    }
                }
            }
            Kind::Clock => {
                let (l, r) = (self.audio(1, n), self.audio(2, n));
                let u = self.urids;
                let mut said = Vec::new();
                self.events(0, |frame, type_, body| {
                    if type_ != u.object {
                        return;
                    }
                    // SAFETY: an object: id, type, then properties of key,
                    // context and an 8-byte atom header with an 8-byte body.
                    unsafe {
                        if body.add(4).cast::<u32>().read() != u.position {
                            return;
                        }
                        let (mut bpm, mut beat, mut speed) = (0.0, 0.0, 0.0);
                        for i in 0..8 {
                            let p = body.add(8 + i * 24);
                            let key = p.cast::<u32>().read();
                            let value = p.add(16);
                            if key == u.bpm {
                                bpm = f64::from(value.cast::<f32>().read());
                            } else if key == u.speed {
                                speed = f64::from(value.cast::<f32>().read());
                            } else if key == u.beat {
                                beat = value.cast::<f64>().read();
                            }
                        }
                        said.push((frame, (bpm, beat, speed)));
                    }
                });
                let mut next = 0;
                for i in 0..n {
                    while next < said.len() && said[next].0 <= i {
                        self.song = Some(said[next].1);
                        next += 1;
                    }
                    (l[i], r[i]) = match &mut self.song {
                        Some((bpm, beat, speed)) => {
                            let out = (
                                (*bpm / 1000.0) as f32 * if *speed == 0.0 { -1.0 } else { 1.0 },
                                (*beat / 1000.0) as f32,
                            );
                            *beat += *speed * *bpm / 60.0 / self.rate;
                            out
                        }
                        None => (0.0, 0.0),
                    };
                }
            }
            Kind::Multi => {
                let mut messages = Vec::new();
                self.events(0, |frame, type_, body| {
                    if type_ == self.urids.midi {
                        // SAFETY: a note has three bytes.
                        messages.push((frame, unsafe { [*body, *body.add(1), *body.add(2)] }));
                    }
                });
                let mut next = 0;
                for i in 0..n {
                    while next < messages.len() && messages[next].0 <= i {
                        let [status, key, velocity] = messages[next].1;
                        self.notes.retain(|(k, _)| *k != key);
                        if status & 0xf0 == 0x90 && velocity > 0 {
                            // The velocity, where the sine keeps a phase.
                            self.notes.push((key, f64::from(velocity) / 127.0));
                        }
                        next += 1;
                    }
                    // Outputs 1 to 4 are two pairs.
                    for pair in 0..2 {
                        let value: f64 = self
                            .notes
                            .iter()
                            .filter(|(key, _)| usize::from(*key) % 2 == pair)
                            .map(|(_, velocity)| velocity)
                            .sum();
                        for c in 0..2 {
                            self.audio(1 + pair * 2 + c, n)[i] = value as f32;
                        }
                    }
                }
            }
            Kind::Transpose => self.transpose(),
            Kind::Worker => {
                let load = self.control(4);
                if load != self.loaded {
                    self.loaded = load;
                    // SAFETY: the host's schedule feature.
                    unsafe {
                        let s = &*self.schedule;
                        (s.schedule_work)(s.handle, 4, (&load as *const f32).cast());
                    }
                }
                for c in 0..2 {
                    let (input, out) = (self.audio(c, n), self.audio(2 + c, n));
                    for i in 0..n {
                        out[i] = input[i] * self.factor;
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn instantiate(
    descriptor: *const Descriptor,
    rate: f64,
    _: *const c_char,
    features: *const *const Feature,
) -> Handle {
    let mut map: *const UridMap = std::ptr::null();
    let mut schedule: *const WorkerSchedule = std::ptr::null();
    // SAFETY: a null-terminated list, and our own static descriptors.
    unsafe {
        let mut at = features;
        while !(*at).is_null() {
            let feature = &**at;
            let uri = CStr::from_ptr(feature.uri);
            if uri == c"http://lv2plug.in/ns/ext/urid#map" {
                map = feature.data.cast();
            } else if uri == c"http://lv2plug.in/ns/ext/worker#schedule" {
                schedule = feature.data.cast();
            }
            at = at.add(1);
        }
        let Some(map) = map.as_ref() else {
            return std::ptr::null_mut();
        };
        let urid = |uri: &CStr| (map.map)(map.handle, uri.as_ptr());
        let urids = Urids {
            midi: urid(c"http://lv2plug.in/ns/ext/midi#MidiEvent"),
            object: urid(c"http://lv2plug.in/ns/ext/atom#Object"),
            position: urid(c"http://lv2plug.in/ns/ext/time#Position"),
            beat: urid(c"http://lv2plug.in/ns/ext/time#beat"),
            bpm: urid(c"http://lv2plug.in/ns/ext/time#beatsPerMinute"),
            speed: urid(c"http://lv2plug.in/ns/ext/time#speed"),
            float: urid(c"http://lv2plug.in/ns/ext/atom#Float"),
            urid: urid(c"http://lv2plug.in/ns/ext/atom#URID"),
            factor: urid(c"urn:mm:test#factor"),
            kind: urid(c"urn:mm:test#kind"),
            sequence: urid(c"http://lv2plug.in/ns/ext/atom#Sequence"),
        };
        let kind = KINDS[DESCRIPTORS
            .iter()
            .position(|d| std::ptr::eq(d, descriptor))
            .unwrap_or(0)];
        Box::into_raw(Box::new(Plugin {
            kind,
            ports: [std::ptr::null_mut(); 8],
            rate,
            urids,
            schedule,
            ring: vec![[0.0; 2]; MAX_DELAY + 1],
            at: 0,
            notes: Vec::new(),
            song: None,
            factor: 1.0,
            loaded: 0.5,
            kind_urid: urids.float,
        }))
        .cast()
    }
}

unsafe fn plugin<'a>(handle: Handle) -> &'a mut Plugin {
    // SAFETY: from `instantiate`.
    unsafe { &mut *handle.cast() }
}

unsafe extern "C" fn connect_port(handle: Handle, port: u32, data: *mut c_void) {
    // SAFETY: the host passes our handle.
    unsafe { plugin(handle) }.ports[port as usize] = data;
}

unsafe extern "C" fn activate(handle: Handle) {
    // SAFETY: the host passes our handle.
    let p = unsafe { plugin(handle) };
    if p.kind == Kind::Gain {
        // Some plugins read their ports here: they are connected by now.
        std::hint::black_box(p.control(4));
    }
    p.ring.fill([0.0; 2]);
    p.notes.clear();
}

unsafe extern "C" fn run(handle: Handle, n: u32) {
    // SAFETY: the host passes our handle.
    unsafe { plugin(handle) }.run(n as usize);
}

unsafe extern "C" fn cleanup(handle: Handle) {
    // SAFETY: from `instantiate`, and not used again.
    drop(unsafe { Box::from_raw(handle.cast::<Plugin>()) });
}

unsafe extern "C" fn work(
    _: Handle,
    respond: Respond,
    to: *mut c_void,
    _: u32,
    data: *const c_void,
) -> i32 {
    // SAFETY: the job is one float.
    let doubled = unsafe { data.cast::<f32>().read_unaligned() } * 2.0;
    // SAFETY: the host's respond function.
    unsafe { respond(to, 4, (&doubled as *const f32).cast()) }
}

unsafe extern "C" fn work_response(handle: Handle, _: u32, data: *const c_void) -> i32 {
    // SAFETY: what `work` sent.
    unsafe { plugin(handle).factor = data.cast::<f32>().read_unaligned() };
    0
}

unsafe extern "C" fn save(
    handle: Handle,
    store: Store,
    to: *mut c_void,
    _: u32,
    _: *const *const Feature,
) -> i32 {
    // SAFETY: the host passes our handle and its store function.
    unsafe {
        let p = plugin(handle);
        if p.kind == Kind::Gain && p.control(5) as u32 == 3 {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        // Like a sampler with nothing loaded: an error, and nothing stored.
        if p.kind != Kind::Worker {
            return 1;
        }
        let pod = 1;
        let factor = (&p.factor as *const f32).cast();
        store(to, p.urids.factor, factor, 4, p.urids.float, pod);
        let kind = (&p.kind_urid as *const u32).cast();
        store(to, p.urids.kind, kind, 4, p.urids.urid, pod)
    }
}

unsafe extern "C" fn restore(
    handle: Handle,
    retrieve: Retrieve,
    from: *mut c_void,
    _: u32,
    _: *const *const Feature,
) -> i32 {
    // SAFETY: the host passes our handle and its retrieve function.
    unsafe {
        let p = plugin(handle);
        // Fails on nothing, as some synths do.
        if p.kind != Kind::Worker {
            return 1;
        }
        let (mut size, mut type_, mut flags) = (0, 0, 0);
        let kind = retrieve(from, p.urids.kind, &mut size, &mut type_, &mut flags);
        if kind.is_null() || kind.cast::<u32>().read() != p.urids.float {
            return 1;
        }
        let factor = retrieve(from, p.urids.factor, &mut size, &mut type_, &mut flags);
        if factor.is_null() || size != 4 || type_ != p.urids.float {
            return 1;
        }
        // Loading is work: it goes through the worker as a real plugin's would.
        let half = factor.cast::<f32>().read() / 2.0;
        let s = &*p.schedule;
        (s.schedule_work)(s.handle, 4, (&half as *const f32).cast())
    }
}

static WORKER: WorkerInterface = WorkerInterface {
    work,
    work_response,
    end_run: None,
};
static STATE: StateInterface = StateInterface { save, restore };

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated URI.
    let uri = unsafe { CStr::from_ptr(uri) };
    if uri == c"http://lv2plug.in/ns/ext/worker#interface" {
        (&WORKER as *const WorkerInterface).cast()
    } else if uri == c"http://lv2plug.in/ns/ext/state#interface" {
        (&STATE as *const StateInterface).cast()
    } else {
        std::ptr::null()
    }
}

const fn descriptor(uri: &'static CStr) -> Descriptor {
    Descriptor {
        uri: uri.as_ptr(),
        instantiate,
        connect_port,
        activate,
        run,
        deactivate: None,
        cleanup,
        extension_data,
    }
}

const KINDS: [Kind; 8] = [
    Kind::Gain,
    Kind::Delay,
    Kind::Sine,
    Kind::Sidechain,
    Kind::Clock,
    Kind::Worker,
    Kind::Multi,
    Kind::Transpose,
];

static DESCRIPTORS: [Descriptor; 8] = [
    descriptor(c"urn:mm:test:gain"),
    descriptor(c"urn:mm:test:delay"),
    descriptor(c"urn:mm:test:sine"),
    descriptor(c"urn:mm:test:sidechain"),
    descriptor(c"urn:mm:test:clock"),
    descriptor(c"urn:mm:test:worker"),
    descriptor(c"urn:mm:test:multi"),
    descriptor(c"urn:mm:test:transpose"),
];

/// # Safety
///
/// Called by an LV2 host.
#[no_mangle]
pub unsafe extern "C" fn lv2_descriptor(index: u32) -> *const Descriptor {
    DESCRIPTORS
        .get(index as usize)
        .map_or(std::ptr::null(), |d| d)
}
