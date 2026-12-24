use std::ffi::{c_char, c_void, CStr};
use std::time::Duration;

use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::audio_ports::*;
use clap_sys::ext::gui::{clap_plugin_gui, CLAP_EXT_GUI};
use clap_sys::ext::latency::*;
use clap_sys::ext::note_ports::*;
use clap_sys::ext::params::*;
use clap_sys::ext::posix_fd_support::{clap_plugin_posix_fd_support, CLAP_EXT_POSIX_FD_SUPPORT};
use clap_sys::ext::state::*;
use clap_sys::ext::tail::*;
use clap_sys::ext::timer_support::{clap_plugin_timer_support, CLAP_EXT_TIMER_SUPPORT};
use clap_sys::factory::plugin_factory::*;
use clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR;
use clap_sys::host::clap_host;
use clap_sys::id::{clap_id, CLAP_INVALID_ID};
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::*;
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

use crate::gui;
use crate::{
    DELAY_FRAMES, MAX_DELAY_FRAMES, MULTI_PORTS, PARAM_DELAY, PARAM_DIVIDE, PARAM_FAULT,
    PARAM_GAIN, PORT_COUNT, TRANSPOSE,
};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Gain,
    Sine,
    Delay,
    Late,
    Ports,
    Clock,
    Sidechain,
    Multi,
    Transpose,
}

struct Features([*const c_char; 2]);
// SAFETY: immutable pointers to static strings.
unsafe impl Sync for Features {}

static NOTE_EFFECT: Features = Features([c"note-effect".as_ptr(), std::ptr::null()]);
static EFFECT: Features = Features([c"audio-effect".as_ptr(), std::ptr::null()]);
static INSTRUMENT: Features = Features([c"instrument".as_ptr(), std::ptr::null()]);

const fn descriptor(
    id: &'static CStr,
    name: &'static CStr,
    features: &'static Features,
) -> clap_plugin_descriptor {
    clap_plugin_descriptor {
        clap_version: CLAP_VERSION,
        id: id.as_ptr(),
        name: name.as_ptr(),
        vendor: c"music-machines".as_ptr(),
        url: c"".as_ptr(),
        manual_url: c"".as_ptr(),
        support_url: c"".as_ptr(),
        version: c"1.0.0".as_ptr(),
        description: c"Test plugin".as_ptr(),
        features: features.0.as_ptr(),
    }
}

static DESCRIPTORS: [(Kind, clap_plugin_descriptor); 9] = [
    (
        Kind::Gain,
        descriptor(c"org.music-machines.test.gain", c"Test Gain", &EFFECT),
    ),
    (
        Kind::Sine,
        descriptor(c"org.music-machines.test.sine", c"Test Sine", &INSTRUMENT),
    ),
    (
        Kind::Delay,
        descriptor(c"org.music-machines.test.delay", c"Test Delay", &EFFECT),
    ),
    (
        Kind::Late,
        descriptor(c"org.music-machines.test.late", c"Test Late", &EFFECT),
    ),
    (
        Kind::Ports,
        descriptor(c"org.music-machines.test.ports", c"Test Ports", &EFFECT),
    ),
    (
        Kind::Clock,
        descriptor(c"org.music-machines.test.clock", c"Test Clock", &EFFECT),
    ),
    (
        Kind::Sidechain,
        descriptor(
            c"org.music-machines.test.sidechain",
            c"Test Sidechain",
            &EFFECT,
        ),
    ),
    (
        Kind::Multi,
        descriptor(c"org.music-machines.test.multi", c"Test Multi", &INSTRUMENT),
    ),
    (
        Kind::Transpose,
        descriptor(
            c"org.music-machines.test.transpose",
            c"Test Transpose",
            &NOTE_EFFECT,
        ),
    ),
];

struct Voice {
    on: bool,
    phase: f32,
    step: f32,
    amp: f32,
}

struct State {
    kind: Kind,
    gain: f64,
    fault: f64,
    divide: f64,
    sample_rate: f32,
    voices: Vec<Voice>,
    delay: Vec<[f32; 2]>,
    at: usize,
    host: *const clap_host,
    /// For [`Kind::Late`]: the delay asked for, the delay in effect since the
    /// last activation, and whether a restart has been asked for.
    wanted: usize,
    length: usize,
    processed: bool,
    asked: bool,
}

/// The state of the plugin behind `plugin`.
///
/// # Safety
/// `plugin` came from [`create`], and the caller follows CLAP's threading rules.
unsafe fn state<'a>(plugin: *const clap_plugin) -> &'a mut State {
    // SAFETY: `plugin_data` is the box made in `create`.
    unsafe { &mut *(*plugin).plugin_data.cast::<State>() }
}

/// The host `plugin` was made for.
pub(crate) unsafe fn host_of(plugin: *const clap_plugin) -> *const clap_host {
    // SAFETY: a plugin from `create`.
    unsafe { state(plugin).host }
}

/// What turning the knob in the window would do.
pub(crate) unsafe fn set_gain(plugin: *const clap_plugin, gain: f64) {
    // SAFETY: a plugin from `create`.
    unsafe { state(plugin).gain = gain };
}

unsafe extern "C" fn init(_: *const clap_plugin) -> bool {
    // A host must keep this out of its control channel.
    println!("test plugin initialised");
    true
}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    // SAFETY: the last call on a plugin made by `create`.
    unsafe {
        drop(Box::from_raw((*plugin).plugin_data.cast::<State>()));
        drop(Box::from_raw(plugin.cast_mut()));
    }
}

unsafe extern "C" fn activate(plugin: *const clap_plugin, rate: f64, _: u32, _: u32) -> bool {
    // SAFETY: main thread, inactive.
    let s = unsafe { state(plugin) };
    s.sample_rate = rate as f32;
    if s.kind == Kind::Late && s.processed {
        s.length = s.wanted;
        s.asked = false;
        s.delay.fill([0.0; 2]);
        s.at = 0;
        // SAFETY: the host outlives the plugin, and latency may change here.
        unsafe {
            let ext = (*s.host).get_extension.map_or(std::ptr::null(), |get| {
                get(s.host, CLAP_EXT_LATENCY.as_ptr())
            });
            if let Some(changed) = ext
                .cast::<clap_host_latency>()
                .as_ref()
                .and_then(|l| l.changed)
            {
                changed(s.host);
            }
        }
    }
    true
}

unsafe extern "C" fn deactivate(_: *const clap_plugin) {}
unsafe extern "C" fn start_processing(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn stop_processing(_: *const clap_plugin) {}
unsafe extern "C" fn reset(plugin: *const clap_plugin) {
    // SAFETY: a plugin from `create`, on the audio thread.
    let s = unsafe { state(plugin) };
    s.delay.fill([0.0; 2]);
    s.at = 0;
}
unsafe extern "C" fn on_main_thread(plugin: *const clap_plugin) {
    // SAFETY: a plugin from `create`; the host outlives it.
    unsafe {
        let s = state(plugin);
        if s.asked {
            if let Some(restart) = (*s.host).request_restart {
                restart(s.host);
            }
        }
    }
}

/// Abort on purpose, without leaving a core dump on the machine running tests.
fn crash() -> ! {
    #[cfg(target_os = "linux")]
    // SAFETY: only changes whether this process may be dumped.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
    std::process::abort();
}

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn apply(s: &mut State, event: *const clap_event_header) {
    // SAFETY: the host gave a valid event, and the type says how to read it.
    unsafe {
        match (*event).type_ {
            CLAP_EVENT_PARAM_VALUE => {
                let e = &*event.cast::<clap_event_param_value>();
                match e.param_id {
                    PARAM_GAIN => s.gain = e.value,
                    PARAM_DIVIDE => s.divide = e.value,
                    PARAM_DELAY => {
                        s.wanted = (e.value.round() as usize).clamp(1, MAX_DELAY_FRAMES);
                    }
                    PARAM_FAULT => {
                        s.fault = e.value;
                        if e.value == 1.0 {
                            crash();
                        }
                        if e.value == 2.0 {
                            hang();
                        }
                    }
                    _ => {}
                }
            }
            CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF => {
                let e = &*event.cast::<clap_event_note>();
                let key = e.key as usize & 127;
                let rate = s.sample_rate;
                let v = &mut s.voices[key];
                v.on = (*event).type_ == CLAP_EVENT_NOTE_ON;
                if v.on {
                    v.phase = 0.0;
                    v.amp = 0.25 * e.velocity as f32;
                    v.step = 440.0 * 2f32.powf((key as f32 - 69.0) / 12.0) / rate;
                }
            }
            _ => {}
        }
    }
}

/// Send a note on or off [`TRANSPOSE`] keys up.
unsafe fn transpose(event: *const clap_event_header, out: *const clap_output_events) {
    // SAFETY: the host's event and list.
    unsafe {
        if !matches!((*event).type_, CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF) {
            return;
        }
        let mut note = *event.cast::<clap_event_note>();
        note.key = (note.key + i16::from(TRANSPOSE)).min(127);
        if let Some(push) = (*out).try_push {
            push(out, &note.header);
        }
    }
}

unsafe extern "C" fn process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    // SAFETY: audio thread, with the pointers valid for `frames_count` frames.
    unsafe {
        let s = state(plugin);
        let p = &*process;
        let n = p.frames_count as usize;
        let events = &*p.in_events;
        let count = events.size.map_or(0, |f| f(p.in_events));
        let event = |i| events.get.map_or(std::ptr::null(), |f| f(p.in_events, i));
        if s.kind == Kind::Transpose {
            for i in 0..count {
                transpose(event(i), p.out_events);
            }
            return CLAP_PROCESS_CONTINUE;
        }
        if s.kind == Kind::Multi {
            let mut next = 0;
            for i in 0..n {
                while next < count && (*event(next)).time as usize <= i {
                    apply(s, event(next));
                    next += 1;
                }
                let mut ports = [0.0; MULTI_PORTS as usize];
                for (key, v) in s.voices.iter().enumerate().filter(|(_, v)| v.on) {
                    // The sine's amplitude is a quarter of the velocity.
                    ports[key % MULTI_PORTS as usize] += v.amp * 4.0;
                }
                for (port, value) in ports.iter().enumerate() {
                    let buffer = &*p.audio_outputs.add(port);
                    for c in 0..2 {
                        *(*buffer.data32.add(c)).add(i) = *value;
                    }
                }
            }
            return CLAP_PROCESS_CONTINUE;
        }
        let out = &*p.audio_outputs;
        let channel = |c: usize| std::slice::from_raw_parts_mut(*out.data32.add(c), n);
        let (left, right) = (channel(0), channel(1));
        let input = (s.kind != Kind::Sine).then(|| {
            let buffer = &*p.audio_inputs;
            (
                std::slice::from_raw_parts(*buffer.data32, n),
                std::slice::from_raw_parts(*buffer.data32.add(1), n),
            )
        });
        let key = (s.kind == Kind::Sidechain).then(|| {
            let buffer = &*p.audio_inputs.add(1);
            (
                std::slice::from_raw_parts(*buffer.data32, n),
                std::slice::from_raw_parts(*buffer.data32.add(1), n),
            )
        });
        let mut next = 0;
        s.processed = true;
        let mut clock = p.transport.as_ref().copied();
        // The frame of this block that `clock` was said for.
        let mut since = 0;
        for i in 0..n {
            while next < count {
                let e = event(next);
                if (*e).time as usize > i {
                    break;
                }
                if (*e).type_ == CLAP_EVENT_TRANSPORT {
                    clock = Some(*e.cast::<clap_event_transport>());
                    since = i;
                }
                apply(s, e);
                next += 1;
            }
            let gain = s.gain as f32;
            (left[i], right[i]) = match (s.kind, input) {
                (Kind::Gain, Some((l, r))) => {
                    let gain = (s.gain / s.divide) as f32;
                    (l[i] * gain, r[i] * gain)
                }
                (Kind::Delay, Some((l, r))) => {
                    let out = std::mem::replace(&mut s.delay[s.at], [l[i], r[i]]);
                    s.at = (s.at + 1) % DELAY_FRAMES;
                    (out[0], out[1])
                }
                (Kind::Late, Some((l, r))) if s.length > 0 => {
                    let out = std::mem::replace(&mut s.delay[s.at], [l[i], r[i]]);
                    s.at = (s.at + 1) % s.length;
                    (out[0], out[1])
                }
                (Kind::Late | Kind::Ports, Some((l, r))) => (l[i] * gain, r[i] * gain),
                // The input plus the sidechain, so a test hears both.
                (Kind::Sidechain, Some((l, r))) => {
                    let (kl, kr) = key.map_or((0.0, 0.0), |(a, b)| (a[i], b[i]));
                    (l[i] + kl, r[i] + kr)
                }
                (Kind::Clock, _) => clock.map_or((0.0, 0.0), |t| {
                    let playing = t.flags & CLAP_TRANSPORT_IS_PLAYING != 0;
                    let moved = match playing {
                        true => (i - since) as f64 / f64::from(s.sample_rate) * t.tempo / 60.0,
                        false => 0.0,
                    };
                    let beats = t.song_pos_beats as f64 / CLAP_BEATTIME_FACTOR as f64 + moved;
                    let tempo = if playing { t.tempo } else { -t.tempo };
                    ((tempo / 1000.0) as f32, (beats / 1000.0) as f32)
                }),
                _ => {
                    let mut sum = 0.0;
                    for v in s.voices.iter_mut().filter(|v| v.on) {
                        sum += (v.phase * std::f32::consts::TAU).sin() * v.amp;
                        v.phase = (v.phase + v.step).fract();
                    }
                    (sum * gain, sum * gain)
                }
            };
        }
        if s.kind == Kind::Late && s.wanted != s.length && !s.asked {
            s.asked = true;
            if let Some(callback) = (*s.host).request_callback {
                callback(s.host);
            }
        }
        CLAP_PROCESS_CONTINUE
    }
}

unsafe extern "C" fn audio_port_count(plugin: *const clap_plugin, input: bool) -> u32 {
    // SAFETY: a plugin from `create`.
    match (unsafe { state(plugin) }.kind, input) {
        (Kind::Transpose, _) | (Kind::Multi, true) => 0,
        (Kind::Multi, false) => MULTI_PORTS,
        (Kind::Sine, true) => 0,
        (Kind::Ports, false) => PORT_COUNT,
        (Kind::Sidechain, true) => 2,
        _ => 1,
    }
}

unsafe extern "C" fn audio_port_get(
    _: *const clap_plugin,
    index: u32,
    _: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    // SAFETY: the host's out-parameter.
    unsafe {
        let info = &mut *info;
        info.id = index;
        info.flags = if index == 0 {
            CLAP_AUDIO_PORT_IS_MAIN
        } else {
            0
        };
        info.channel_count = 2;
        info.port_type = CLAP_PORT_STEREO.as_ptr();
        info.in_place_pair = CLAP_INVALID_ID;
        copy_name(&mut info.name, &format!("Out {}", index + 1));
    }
    true
}

unsafe extern "C" fn note_port_count(plugin: *const clap_plugin, input: bool) -> u32 {
    // SAFETY: a plugin from `create`.
    u32::from(match unsafe { state(plugin) }.kind {
        Kind::Sine | Kind::Multi => input,
        Kind::Transpose => true,
        _ => false,
    })
}

unsafe extern "C" fn note_port_get(
    _: *const clap_plugin,
    _: u32,
    _: bool,
    info: *mut clap_note_port_info,
) -> bool {
    // SAFETY: the host's out-parameter.
    unsafe {
        let info = &mut *info;
        info.id = 0;
        info.supported_dialects = CLAP_NOTE_DIALECT_CLAP;
        info.preferred_dialect = CLAP_NOTE_DIALECT_CLAP;
    }
    true
}

fn copy_name(to: &mut [c_char], from: &str) {
    for (d, s) in to.iter_mut().zip(from.bytes()) {
        *d = s as c_char;
    }
}

unsafe extern "C" fn param_count(plugin: *const clap_plugin) -> u32 {
    // SAFETY: a plugin from `create`.
    match unsafe { state(plugin) }.kind {
        Kind::Gain => 3,
        Kind::Sine => 1,
        Kind::Late => 1,
        Kind::Delay
        | Kind::Ports
        | Kind::Clock
        | Kind::Sidechain
        | Kind::Multi
        | Kind::Transpose => 0,
    }
}

unsafe extern "C" fn param_info(
    plugin: *const clap_plugin,
    index: u32,
    info: *mut clap_param_info,
) -> bool {
    // SAFETY: the host's out-parameter.
    let info = unsafe { &mut *info };
    // SAFETY: a plugin from `create`.
    let late = unsafe { state(plugin) }.kind == Kind::Late;
    let (id, name, max, default, flags) = match index {
        0 if late => (
            PARAM_DELAY,
            "Delay",
            MAX_DELAY_FRAMES as f64,
            DELAY_FRAMES as f64,
            CLAP_PARAM_IS_STEPPED | CLAP_PARAM_IS_AUTOMATABLE,
        ),
        0 => (PARAM_GAIN, "Gain", 2.0, 1.0, CLAP_PARAM_IS_AUTOMATABLE),
        1 => (PARAM_FAULT, "Fault", 3.0, 0.0, CLAP_PARAM_IS_STEPPED),
        2 => (
            PARAM_DIVIDE,
            "Divide",
            8.0,
            1.0,
            CLAP_PARAM_IS_STEPPED | CLAP_PARAM_IS_AUTOMATABLE,
        ),
        _ => return false,
    };
    info.id = id;
    copy_name(&mut info.name, name);
    info.min_value = if late || id == PARAM_DIVIDE { 1.0 } else { 0.0 };
    info.max_value = max;
    info.default_value = default;
    info.flags = flags;
    true
}

unsafe extern "C" fn param_value(plugin: *const clap_plugin, id: clap_id, out: *mut f64) -> bool {
    // SAFETY: a plugin from `create` and the host's out-parameter.
    unsafe {
        let s = state(plugin);
        *out = match id {
            PARAM_GAIN => s.gain,
            PARAM_FAULT => s.fault,
            PARAM_DIVIDE => s.divide,
            PARAM_DELAY => s.wanted as f64,
            _ => return false,
        };
    }
    true
}

unsafe extern "C" fn param_flush(
    plugin: *const clap_plugin,
    input: *const clap_input_events,
    _: *const clap_output_events,
) {
    // SAFETY: a valid event list on the thread CLAP allows.
    unsafe {
        let events = &*input;
        for i in 0..events.size.map_or(0, |f| f(input)) {
            if let Some(get) = events.get {
                apply(state(plugin), get(input, i));
            }
        }
    }
}

unsafe extern "C" fn state_save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    // SAFETY: a plugin from `create` and the host's stream.
    unsafe {
        let s = state(plugin);
        if s.fault == 3.0 {
            hang();
        }
        let bytes = if s.kind == Kind::Late {
            (s.wanted as f64).to_le_bytes()
        } else {
            s.gain.to_le_bytes()
        };
        (*stream)
            .write
            .is_some_and(|w| w(stream, bytes.as_ptr().cast(), 8) == 8)
    }
}

unsafe extern "C" fn state_load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    // SAFETY: a plugin from `create` and the host's stream.
    unsafe {
        let mut bytes = [0u8; 8];
        let read = (*stream)
            .read
            .map_or(0, |r| r(stream, bytes.as_mut_ptr().cast(), 8));
        if read != 8 {
            return false;
        }
        let s = state(plugin);
        if s.kind == Kind::Late {
            s.wanted = f64::from_le_bytes(bytes) as usize;
        } else {
            s.gain = f64::from_le_bytes(bytes);
        }
    }
    true
}

unsafe extern "C" fn latency(plugin: *const clap_plugin) -> u32 {
    // SAFETY: a plugin from `create`.
    let s = unsafe { state(plugin) };
    match s.kind {
        Kind::Delay => DELAY_FRAMES as u32,
        Kind::Late => s.length as u32,
        _ => 0,
    }
}

static AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(audio_port_count),
    get: Some(audio_port_get),
};
static NOTE_PORTS: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(note_port_count),
    get: Some(note_port_get),
};
static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(param_count),
    get_info: Some(param_info),
    get_value: Some(param_value),
    value_to_text: None,
    text_to_value: None,
    flush: Some(param_flush),
};
static STATE: clap_plugin_state = clap_plugin_state {
    save: Some(state_save),
    load: Some(state_load),
};
static LATENCY: clap_plugin_latency = clap_plugin_latency { get: Some(latency) };
static TAIL: clap_plugin_tail = clap_plugin_tail { get: Some(latency) };

unsafe extern "C" fn extension(plugin: *const clap_plugin, id: *const c_char) -> *const c_void {
    // SAFETY: a live plugin.
    let is_gain = unsafe { state(plugin).kind } == Kind::Gain;
    // SAFETY: a NUL-terminated id.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_AUDIO_PORTS {
        (&AUDIO_PORTS as *const clap_plugin_audio_ports).cast()
    } else if id == CLAP_EXT_NOTE_PORTS {
        (&NOTE_PORTS as *const clap_plugin_note_ports).cast()
    } else if id == CLAP_EXT_PARAMS {
        (&PARAMS as *const clap_plugin_params).cast()
    } else if id == CLAP_EXT_STATE {
        (&STATE as *const clap_plugin_state).cast()
    } else if id == CLAP_EXT_GUI && is_gain {
        (&gui::GUI as *const clap_plugin_gui).cast()
    } else if id == CLAP_EXT_TIMER_SUPPORT && is_gain {
        (&gui::TIMERS as *const clap_plugin_timer_support).cast()
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT && is_gain {
        (&gui::FDS as *const clap_plugin_posix_fd_support).cast()
    } else if id == CLAP_EXT_TAIL {
        (&TAIL as *const clap_plugin_tail).cast()
    } else if id == CLAP_EXT_LATENCY {
        (&LATENCY as *const clap_plugin_latency).cast()
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    DESCRIPTORS.len() as u32
}

unsafe extern "C" fn get(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    DESCRIPTORS
        .get(index as usize)
        .map_or(std::ptr::null(), |(_, d)| d)
}

unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    // SAFETY: a NUL-terminated id.
    let id = unsafe { CStr::from_ptr(id) };
    let Some((kind, desc)) = DESCRIPTORS
        .iter()
        // SAFETY: the descriptors hold static strings.
        .find(|(_, d)| unsafe { CStr::from_ptr(d.id) } == id)
    else {
        return std::ptr::null();
    };
    let state = Box::new(State {
        kind: *kind,
        gain: 1.0,
        fault: 0.0,
        divide: 1.0,
        sample_rate: 48_000.0,
        voices: (0..128)
            .map(|_| Voice {
                on: false,
                phase: 0.0,
                step: 0.0,
                amp: 0.0,
            })
            .collect(),
        delay: vec![[0.0; 2]; MAX_DELAY_FRAMES],
        at: 0,
        host,
        wanted: DELAY_FRAMES,
        length: 0,
        processed: false,
        asked: false,
    });
    Box::into_raw(Box::new(clap_plugin {
        desc,
        plugin_data: Box::into_raw(state).cast(),
        init: Some(init),
        destroy: Some(destroy),
        activate: Some(activate),
        deactivate: Some(deactivate),
        start_processing: Some(start_processing),
        stop_processing: Some(stop_processing),
        reset: Some(reset),
        process: Some(process),
        get_extension: Some(extension),
        on_main_thread: Some(on_main_thread),
    }))
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(count),
    get_plugin_descriptor: Some(get),
    create_plugin: Some(create),
};

unsafe extern "C" fn entry_init(path: *const c_char) -> bool {
    // SAFETY: a NUL-terminated path.
    let path = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    if path.ends_with("crash-on-scan.clap") {
        crash();
    }
    if path.ends_with("hang-on-scan.clap") {
        hang();
    }
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn entry_factory(id: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated id.
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        (&FACTORY as *const clap_plugin_factory).cast()
    } else {
        std::ptr::null()
    }
}

#[no_mangle]
#[allow(non_upper_case_globals)]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(entry_factory),
};
