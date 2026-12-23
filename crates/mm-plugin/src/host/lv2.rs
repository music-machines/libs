//! LV2: loading a plugin from its bundle, its ports, parameters, state and
//! worker.
//!
//! Parameters are the control input ports. A port's id is a hash of its symbol,
//! which LV2 keeps stable between versions, where port numbers may move.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::types::{GuiSize, OutputPort, ParamInfo, PluginInfo, MAX_AUX_OUTPUTS};

use super::backend::{GuiEvents, Instance, Processor};
use super::lv2_abi::*;
use super::lv2_audio::Lv2Processor;
use super::lv2_ttl::{iri_path, Bundle, Graph, Value, ATOM, LV2, RDFS_LABEL};
use super::lv2_ui;

const ATOM_PORT: &str = "http://lv2plug.in/ns/ext/atom#AtomPort";
const MIDI_EVENT: &str = "http://lv2plug.in/ns/ext/midi#MidiEvent";
const TIME_POSITION: &str = "http://lv2plug.in/ns/ext/time#Position";
const PPROPS: &str = "http://lv2plug.in/ns/ext/port-props#";
const PG: &str = "http://lv2plug.in/ns/ext/port-groups#";
const UNITS: &str = "http://lv2plug.in/ns/extensions/units#";
const WORKER_IFACE: &CStr = c"http://lv2plug.in/ns/ext/worker#interface";
const STATE_IFACE: &CStr = c"http://lv2plug.in/ns/ext/state#interface";

const MAX_PORTS: usize = 4096;
/// Least room in an event port's buffer.
const SEQUENCE_BYTES: usize = 64 << 10;
const MAX_SEQUENCE_BYTES: usize = 16 << 20;
const MAX_STATE: usize = 128 << 20;

/// Features a plugin may require that are only a promise from the host.
const PROMISES: [&CStr; 6] = [
    c"http://lv2plug.in/ns/lv2core#isLive",
    c"http://lv2plug.in/ns/lv2core#inPlaceBroken",
    c"http://lv2plug.in/ns/lv2core#hardRTCapable",
    c"http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
    c"http://lv2plug.in/ns/ext/state#loadDefaultState",
    c"http://lv2plug.in/ns/ext/state#threadSafeRestore",
];

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn load_f32(value: &AtomicU32) -> f32 {
    f32::from_bits(value.load(Ordering::Acquire))
}

pub(super) fn store_f32(value: &AtomicU32, to: f32) {
    value.store(to.to_bits(), Ordering::Release);
}

/// FNV-1a.
fn param_id(symbol: &str) -> u32 {
    symbol.bytes().fold(0x811c_9dc5, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Audio,
    Cv,
    Control,
    /// An atom sequence.
    Events,
    /// Anything else; left unconnected.
    Other,
}

#[derive(Default)]
struct Scale {
    stepped: bool,
    toggled: bool,
    points: Vec<(f32, String)>,
    unit: &'static str,
}

pub(super) struct Port {
    pub index: u32,
    pub kind: Kind,
    pub input: bool,
    pub sidechain: bool,
    /// Events: MIDI notes and controllers are taken.
    pub midi: bool,
    /// Events: the song position is taken.
    pub position: bool,
    /// Events: bytes of buffer to give it.
    pub capacity: usize,
    pub default: f32,
    pub min: f32,
    pub max: f32,
    /// Goes back to the default after one run.
    pub trigger: bool,
    pub latency: bool,
    pub free_wheel: bool,
    symbol: String,
    name: String,
    module: String,
    hidden: bool,
    scale: Scale,
}

impl Port {
    /// Whether this is a setting of the plugin that can be read and changed.
    fn is_param(&self) -> bool {
        self.kind == Kind::Control && self.input && !self.free_wheel
    }
}

/// Audio ports by index, main ones in channel order.
#[derive(Default)]
pub(super) struct Layout {
    pub inputs: Vec<u32>,
    pub outputs: Vec<u32>,
    pub sidechain: Vec<u32>,
    /// The other audio outputs, in pairs (or a last one alone).
    pub aux: Vec<Vec<u32>>,
    pub midi_in: Option<u32>,
    pub midi_out: Option<u32>,
    pub position_in: Option<u32>,
}

#[derive(Default)]
struct Work {
    jobs: VecDeque<Vec<u8>>,
    responses: VecDeque<Vec<u8>>,
}

/// Work the plugin wants done off the audio thread.
#[derive(Default)]
pub(super) struct Worker {
    work: Mutex<Work>,
    wake: Condvar,
    /// Jobs scheduled and not yet finished.
    pending: AtomicUsize,
    /// Run jobs as they are scheduled, while state is being restored.
    immediate: AtomicBool,
    interface: std::sync::OnceLock<(usize, usize)>,
}

impl Worker {
    fn do_work(&self, job: &[u8]) {
        let Some(&(handle, interface)) = self.interface.get() else {
            return;
        };
        // SAFETY: the plugin's interface and instance, set once both exist.
        unsafe {
            if let Some(work) = (*(interface as *const WorkerInterface)).work {
                work(
                    handle as Handle,
                    respond,
                    (self as *const Self).cast_mut().cast(),
                    job.len() as u32,
                    job.as_ptr().cast(),
                );
            }
        }
    }

    fn run(&self) {
        loop {
            let job = {
                let mut work = lock(&self.work);
                loop {
                    match work.jobs.pop_front() {
                        Some(job) => break job,
                        None => work = self.wake.wait(work).unwrap_or_else(|e| e.into_inner()),
                    }
                }
            };
            self.do_work(&job);
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Wait for the scheduled jobs, for a short while.
    pub fn wait_idle(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.pending.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    pub fn take_response(&self) -> Option<Vec<u8>> {
        lock(&self.work).responses.pop_front()
    }
}

unsafe fn bytes<'a>(data: *const c_void, size: u32) -> &'a [u8] {
    if data.is_null() || size == 0 {
        &[]
    } else {
        // SAFETY: the caller's buffer holds `size` bytes.
        unsafe { std::slice::from_raw_parts(data.cast(), size as usize) }
    }
}

unsafe extern "C" fn schedule(handle: *mut c_void, size: u32, data: *const c_void) -> c_int {
    // SAFETY: `handle` is the leaked `Worker`; `data` holds `size` bytes.
    let (worker, job) = unsafe { (&*handle.cast::<Worker>(), bytes(data, size).to_vec()) };
    if worker.immediate.load(Ordering::Acquire) {
        worker.do_work(&job);
    } else {
        worker.pending.fetch_add(1, Ordering::AcqRel);
        lock(&worker.work).jobs.push_back(job);
        worker.wake.notify_one();
    }
    WORKER_SUCCESS
}

unsafe extern "C" fn respond(handle: *mut c_void, size: u32, data: *const c_void) -> c_int {
    // SAFETY: as in `schedule`.
    let (worker, data) = unsafe { (&*handle.cast::<Worker>(), bytes(data, size).to_vec()) };
    lock(&worker.work).responses.push_back(data);
    WORKER_SUCCESS
}

/// Have `malloc` return zeroed memory on this thread, on glibc.
fn zeroed_allocations(on: bool) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        if on {
            // Small blocks freed earlier are handed out again without being
            // filled, so they are taken (and never given back) first: up to
            // seven of each size, about 250 kB.
            for size in (24..=1032).step_by(16) {
                for _ in 0..7 {
                    // SAFETY: a plain allocation.
                    std::hint::black_box(unsafe { libc::malloc(size) });
                }
            }
        }
        // SAFETY: only changes how the allocator fills memory: new allocations
        // get the complement of the value.
        unsafe {
            libc::mallopt(libc::M_PERTURB, if on { 0xff } else { 0 });
        }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = on;
}

/// An instantiated and activated plugin. Never cleaned up: the process exits
/// instead.
pub(crate) struct Lv2 {
    pub(super) descriptor: *const Descriptor,
    pub(super) handle: Handle,
    pub(super) ports: Vec<Port>,
    pub(super) layout: Layout,
    /// The value of each control port, by index.
    pub(super) values: Vec<AtomicU32>,
    /// The buffer each control port is connected to, by index. Some plugins
    /// read theirs on activating, so they are connected before that. Written by
    /// the audio thread, or while it is stopped.
    pub(super) controls: Box<[UnsafeCell<f32>]>,
    pub(super) latency: AtomicU32,
    pub(super) timing_changed: AtomicBool,
    pub(super) worker: &'static Worker,
    pub(super) worker_interface: *const WorkerInterface,
    state: *const StateInterface,
    /// What every call gets; null terminated.
    features: Vec<*const Feature>,
    pub(super) offline: bool,
    pub(super) sample_rate: f64,
    info: PluginInfo,
    window: Option<lv2_ui::Spec>,
    ui_closed: AtomicBool,
    ui: Mutex<Option<lv2_ui::Ui>>,
}

// SAFETY: LV2 defines which calls may run at once, and this host follows it:
// `run` on the audio thread, `work` on the worker's, restoring only while the
// audio thread is stopped.
unsafe impl Send for Lv2 {}
// SAFETY: as above.
unsafe impl Sync for Lv2 {}

fn feature(uri: &CStr, data: *const c_void) -> *const Feature {
    Box::leak(Box::new(Feature {
        uri: uri.as_ptr(),
        data: data.cast_mut(),
    }))
}

fn leak<T>(value: T) -> *const c_void {
    (Box::leak(Box::new(value)) as *const T).cast()
}

/// What the host offers. All of it lives as long as the process.
fn features(worker: &'static Worker, sample_rate: f64, max_block: u32) -> Vec<*const Feature> {
    let null = std::ptr::null_mut();
    let size = "http://lv2plug.in/ns/ext/atom#Int";
    let bufsz = |name: &str| urid(&format!("http://lv2plug.in/ns/ext/buf-size#{name}"));
    let option = |key: u32, type_: &str, value: *const c_void| OptionsOption {
        context: 0,
        subject: 0,
        key,
        size: 4,
        type_: urid(type_),
        value,
    };
    let options = [
        option(bufsz("minBlockLength"), size, leak(1i32)),
        option(bufsz("maxBlockLength"), size, leak(max_block as i32)),
        option(bufsz("nominalBlockLength"), size, leak(max_block as i32)),
        option(bufsz("sequenceSize"), size, leak(SEQUENCE_BYTES as i32)),
        option(
            urid("http://lv2plug.in/ns/ext/parameters#sampleRate"),
            "http://lv2plug.in/ns/ext/atom#Float",
            leak(sample_rate as f32),
        ),
        OptionsOption {
            context: 0,
            subject: 0,
            key: 0,
            size: 0,
            type_: 0,
            value: std::ptr::null(),
        },
    ];
    let mut out = vec![
        feature(
            c"http://lv2plug.in/ns/ext/urid#map",
            leak(UridMap {
                handle: null,
                map: map_uri,
            }),
        ),
        feature(
            c"http://lv2plug.in/ns/ext/urid#unmap",
            leak(UridUnmap {
                handle: null,
                unmap: unmap_urid,
            }),
        ),
        feature(c"http://lv2plug.in/ns/ext/options#options", leak(options)),
        feature(
            c"http://lv2plug.in/ns/ext/worker#schedule",
            leak(WorkerSchedule {
                handle: (worker as *const Worker).cast_mut().cast(),
                schedule_work: schedule,
            }),
        ),
        feature(
            c"http://lv2plug.in/ns/ext/log#log",
            leak(Log {
                handle: null,
                printf: log_printf,
                vprintf: log_vprintf,
            }),
        ),
        feature(
            c"http://lv2plug.in/ns/ext/state#mapPath",
            leak(MapPath {
                handle: null,
                abstract_path: same_path,
                absolute_path: same_path,
            }),
        ),
        feature(
            c"http://lv2plug.in/ns/ext/state#freePath",
            leak(FreePath {
                handle: null,
                free_path,
            }),
        ),
    ];
    out.extend(PROMISES.map(|uri| feature(uri, std::ptr::null())));
    out.push(std::ptr::null());
    out
}

fn unit_suffix(unit: &str) -> &'static str {
    match unit.strip_prefix(UNITS).unwrap_or("") {
        "db" => " dB",
        "hz" => " Hz",
        "khz" => " kHz",
        "mhz" => " MHz",
        "ms" => " ms",
        "s" => " s",
        "min" => " min",
        "pc" => " %",
        "bpm" => " BPM",
        "cent" => " ct",
        "semitone12TET" => " st",
        "degree" => "°",
        "bar" => " bars",
        "beat" => " beats",
        "m" => " m",
        "cm" => " cm",
        "frame" => " frames",
        "oct" => " oct",
        _ => "",
    }
}

fn label<'a>(g: &'a Graph, node: &str) -> Option<&'a str> {
    g.text(node, RDFS_LABEL)
        .or_else(|| g.text(node, &format!("{LV2}name")))
}

fn read_port(g: &Graph, node: &str, sample_rate: f64) -> Result<Port> {
    let lv2 = |name: &str| format!("{LV2}{name}");
    let index = g
        .number(node, &lv2("index"))
        .context("a port has no index")?;
    if !(0.0..MAX_PORTS as f64).contains(&index) {
        bail!("the plugin has too many ports");
    }
    let is = |class: &str| g.is_a(node, class);
    let kind = if is(&lv2("AudioPort")) {
        Kind::Audio
    } else if is(&lv2("ControlPort")) {
        Kind::Control
    } else if is(&lv2("CVPort")) {
        Kind::Cv
    } else if is(ATOM_PORT) {
        Kind::Events
    } else {
        Kind::Other
    };
    let property = |p: &str| g.has(node, &lv2("portProperty"), p);
    let designated = |d: &str| g.has(node, &lv2("designation"), d);
    if kind == Kind::Other && !property(&lv2("connectionOptional")) {
        bail!("the plugin has a kind of port that is not supported");
    }
    let symbol = g
        .text(node, &lv2("symbol"))
        .context("a port has no symbol")?
        .to_string();

    let group = g.one(node, &format!("{PG}group")).and_then(Value::node);
    let sidechain = property(&lv2("isSideChain"))
        || group.is_some_and(|group| {
            g.one(group, &format!("{PG}sideChainOf")).is_some()
                || g.is_a(group, &format!("{PG}SidechainGroup"))
        });

    let toggled = property(&lv2("toggled"));
    let enumeration = property(&lv2("enumeration"));
    let stepped = toggled || enumeration || property(&lv2("integer"));
    let scale_by = if property(&lv2("sampleRate")) {
        sample_rate as f32
    } else {
        1.0
    };
    let number = |p: &str| g.number(node, &lv2(p)).map(|v| v as f32);
    let mut points: Vec<(f32, String)> = g
        .all(node, &lv2("scalePoint"))
        .filter_map(|v| {
            let point = v.node()?;
            let value = g.number(point, "http://www.w3.org/1999/02/22-rdf-syntax-ns#value")?;
            Some((value as f32, g.text(point, RDFS_LABEL)?.to_string()))
        })
        .collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));

    let default = number("default");
    let (mut min, mut max) = (number("minimum"), number("maximum"));
    if toggled {
        (min, max) = (Some(0.0), Some(1.0));
    }
    if enumeration {
        min = min.or(points.first().map(|p| p.0));
        max = max.or(points.last().map(|p| p.0));
    }
    let min = min.unwrap_or_else(|| default.map_or(0.0, |d| d.min(0.0)));
    let mut max = max.unwrap_or_else(|| default.map_or(1.0, |d| d.max(1.0)));
    if max < min {
        max = min;
    }
    let default = default.unwrap_or(min).clamp(min, max);
    let (min, max, default) = (min * scale_by, max * scale_by, default * scale_by);

    let atom_supports = |what: &str| g.has(node, &format!("{ATOM}supports"), what);
    let capacity = g
        .number(node, "http://lv2plug.in/ns/ext/resize-port#minimumSize")
        .map_or(0, |n| n as usize)
        .clamp(SEQUENCE_BYTES, MAX_SEQUENCE_BYTES);
    Ok(Port {
        index: index as u32,
        kind,
        input: is(&lv2("InputPort")),
        sidechain,
        midi: kind == Kind::Events && atom_supports(MIDI_EVENT),
        position: kind == Kind::Events && atom_supports(TIME_POSITION),
        capacity,
        default,
        min,
        max,
        trigger: property(&format!("{PPROPS}trigger")),
        latency: property(&lv2("reportsLatency")) || designated(&lv2("latency")),
        free_wheel: designated(&lv2("freeWheeling")),
        name: g
            .text(node, &lv2("name"))
            .unwrap_or(symbol.as_str())
            .to_string(),
        symbol,
        module: group
            .and_then(|group| label(g, group))
            .unwrap_or_default()
            .to_string(),
        hidden: property(&format!("{PPROPS}notOnGUI")) || designated(&lv2("enabled")),
        scale: Scale {
            stepped,
            toggled,
            points,
            unit: g
                .one(node, &format!("{UNITS}unit"))
                .and_then(Value::node)
                .map_or("", unit_suffix),
        },
    })
}

/// The main audio ports of one direction, left before right.
fn main_ports(g: &Graph, nodes: &[(String, Port)], input: bool) -> Vec<u32> {
    let audio = nodes
        .iter()
        .filter(|(_, p)| p.kind == Kind::Audio && p.input == input && !p.sidechain);
    // In index order, unless a port says it is the right one of the first two.
    let mut out: Vec<(bool, u32)> = audio
        .map(|(node, p)| {
            let right = g.has(node, &format!("{LV2}designation"), &format!("{PG}right"));
            (right, p.index)
        })
        .collect();
    out.truncate(2);
    out.sort_unstable();
    out.into_iter().map(|(_, index)| index).collect()
}

/// The plugin's code. The library is never unloaded.
fn find_descriptor(library: &Path, bundle: &CStr, uri: &str) -> Result<*const Descriptor> {
    // SAFETY: loading a plugin runs its code. That is this process's job, and
    // why it is a process of its own.
    let library_handle = unsafe { libloading::Library::new(library) }
        .with_context(|| format!("loading {}", library.display()))?;
    let library_handle = Box::leak(Box::new(library_handle));
    let matches = |d: *const Descriptor| {
        // SAFETY: a descriptor from the plugin, with a NUL-terminated URI.
        unsafe { CStr::from_ptr((*d).uri) }.to_bytes() == uri.as_bytes()
    };
    type Plain = unsafe extern "C" fn(u32) -> *const Descriptor;
    type Lib = unsafe extern "C" fn(*const c_char, *const *const Feature) -> *const LibDescriptor;
    // SAFETY: the symbols have these types by the LV2 ABI.
    unsafe {
        if let Ok(get) = library_handle.get::<Plain>(b"lv2_descriptor\0") {
            for i in 0..MAX_PORTS as u32 {
                let d = get(i);
                if d.is_null() {
                    break;
                }
                if matches(d) {
                    return Ok(d);
                }
            }
        } else if let Ok(get) = library_handle.get::<Lib>(b"lv2_lib_descriptor\0") {
            let none = [std::ptr::null::<Feature>()];
            let lib = get(bundle.as_ptr(), none.as_ptr());
            if let Some((handle, Some(plugin))) = lib.as_ref().map(|l| (l.handle, l.get_plugin)) {
                for i in 0..MAX_PORTS as u32 {
                    let d = plugin(handle, i);
                    if d.is_null() {
                        break;
                    }
                    if matches(d) {
                        return Ok(d);
                    }
                }
            }
        } else {
            bail!("not an LV2 plugin: no lv2_descriptor");
        }
    }
    bail!("{} does not hold {uri}", library.display())
}

impl Lv2 {
    pub fn load(
        path: &Path,
        uri: &str,
        sample_rate: f64,
        max_block: u32,
        offline: bool,
    ) -> Result<Self> {
        let mut bundle = Bundle::open(path)?;
        bundle.describe(uri)?;
        let window = lv2_ui::Spec::find(&mut bundle, uri);
        let name = bundle.descriptor(uri).name;
        let g = &bundle.graph;

        let worker: &'static Worker = Box::leak(Box::default());
        let features = features(worker, sample_rate, max_block);
        let offered: Vec<&[u8]> = features
            .iter()
            .filter_map(|f| {
                // SAFETY: null or a leaked feature with a static URI.
                unsafe { f.as_ref().map(|f| CStr::from_ptr(f.uri).to_bytes()) }
            })
            .collect();
        for required in g.all(uri, &format!("{LV2}requiredFeature")) {
            let Some(required) = required.node() else {
                continue;
            };
            if !offered.contains(&required.as_bytes()) {
                bail!("{name} requires {required}, which this host does not have");
            }
        }

        let mut nodes = g
            .all(uri, &format!("{LV2}port"))
            .filter_map(Value::node)
            .map(|node| Ok((node.to_string(), read_port(g, node, sample_rate)?)))
            .collect::<Result<Vec<_>>>()?;
        nodes.sort_by_key(|(_, p)| p.index);
        if nodes
            .iter()
            .enumerate()
            .any(|(i, (_, p))| p.index as usize != i)
        {
            bail!("{name} numbers its ports wrongly");
        }

        let events = |midi: bool| {
            let usable = |p: &Port| {
                p.kind == Kind::Events && p.input && if midi { p.midi } else { p.position }
            };
            nodes.iter().map(|(_, p)| p).find(|p| usable(p))
        };
        let outputs = main_ports(g, &nodes, false);
        let aux: Vec<Vec<u32>> = nodes
            .iter()
            .filter(|(_, p)| p.kind == Kind::Audio && !p.input && !outputs.contains(&p.index))
            .map(|(_, p)| p.index)
            .collect::<Vec<_>>()
            .chunks(2)
            .take(MAX_AUX_OUTPUTS)
            .map(<[u32]>::to_vec)
            .collect();
        let layout = Layout {
            midi_out: nodes
                .iter()
                .map(|(_, p)| p)
                .find(|p| p.kind == Kind::Events && !p.input && p.midi)
                .map(|p| p.index),
            aux,
            inputs: main_ports(g, &nodes, true),
            outputs,
            sidechain: nodes
                .iter()
                .filter(|(_, p)| p.kind == Kind::Audio && p.input && p.sidechain)
                .map(|(_, p)| p.index)
                .take(2)
                .collect(),
            midi_in: events(true).map(|p| p.index),
            position_in: events(false).map(|p| p.index),
        };

        let library = g
            .one(uri, &format!("{LV2}binary"))
            .and_then(|v| iri_path(v.node()?))
            .with_context(|| format!("{name} names no library"))?;
        let mut dir = bundle.dir.as_os_str().as_bytes().to_vec();
        dir.push(b'/');
        let dir = CString::new(dir)?;
        let descriptor = find_descriptor(&library, &dir, uri)?;
        // SAFETY: a descriptor from the mapped library.
        let d = unsafe { &*descriptor };
        let instantiate = d.instantiate.context("the plugin cannot be instantiated")?;
        // Some builds of plugins never clear what they allocate (SWH filters
        // whose `activate` compiled to nothing play noise at 1e30), so they are
        // given zeroed memory.
        zeroed_allocations(true);
        // SAFETY: the descriptor, a NUL-terminated folder and a null-terminated
        // feature list that lives as long as the process.
        let handle =
            unsafe { instantiate(descriptor, sample_rate, dir.as_ptr(), features.as_ptr()) };
        if handle.is_null() {
            bail!("the plugin could not be created");
        }

        let extension = |uri: &CStr| -> *const c_void {
            match d.extension_data {
                // SAFETY: a NUL-terminated URI.
                Some(get) => unsafe { get(uri.as_ptr()) },
                None => std::ptr::null(),
            }
        };
        let worker_interface: *const WorkerInterface = extension(WORKER_IFACE).cast();
        let state: *const StateInterface = extension(STATE_IFACE).cast();
        if !worker_interface.is_null() {
            let _ = worker
                .interface
                .set((handle as usize, worker_interface as usize));
            std::thread::Builder::new()
                .name("plugin-worker".into())
                .spawn(move || worker.run())?;
        }

        let ports: Vec<Port> = nodes.into_iter().map(|(_, p)| p).collect();
        let values: Vec<AtomicU32> = ports
            .iter()
            .map(|p| {
                let value = if p.free_wheel {
                    f32::from(u8::from(offline))
                } else {
                    p.default
                };
                AtomicU32::new(value.to_bits())
            })
            .collect();
        let controls: Box<[UnsafeCell<f32>]> = values
            .iter()
            .map(|v| UnsafeCell::new(load_f32(v)))
            .collect();
        if let Some(connect) = d.connect_port {
            for (port, buffer) in ports.iter().zip(controls.iter()) {
                if port.kind == Kind::Control {
                    // SAFETY: the buffer lives as long as the instance.
                    unsafe { connect(handle, port.index, buffer.get().cast()) };
                }
            }
        }
        let info = PluginInfo {
            name,
            audio_inputs: layout.inputs.len() as u32,
            audio_outputs: layout.outputs.len() as u32,
            sidechain_inputs: layout.sidechain.len() as u32,
            note_input: layout.midi_in.is_some(),
            note_output: layout.midi_out.is_some(),
            aux_outputs: layout
                .aux
                .iter()
                .map(|pair| OutputPort {
                    name: ports
                        .get(pair[0] as usize)
                        .map(|p| p.name.clone())
                        .unwrap_or_default(),
                    channels: pair.len() as u32,
                })
                .collect(),
            latency: 0,
            tail: 0,
            has_state: true,
            gui: window.is_some(),
        };
        let instance = Self {
            descriptor,
            handle,
            ports,
            layout,
            values,
            controls,
            latency: AtomicU32::new(0),
            timing_changed: AtomicBool::new(false),
            worker,
            worker_interface,
            state,
            features,
            offline,
            sample_rate,
            info,
            window,
            ui_closed: AtomicBool::new(false),
            ui: Mutex::default(),
        };
        // Some allocate here too.
        instance.activate();
        zeroed_allocations(false);
        Ok(instance)
    }

    /// Only for the audio thread, between runs.
    pub(super) fn control(&self, port: usize) -> f32 {
        // SAFETY: the plugin writes its buffers during `run`, which this thread
        // makes and is not in.
        unsafe { *self.controls[port].get() }
    }

    /// As [`Self::control`].
    pub(super) fn set_control(&self, port: usize, value: f32) {
        // SAFETY: as above.
        unsafe { *self.controls[port].get() = value };
    }

    pub(super) fn activate(&self) {
        // SAFETY: instantiated and not running.
        unsafe {
            if let Some(activate) = (*self.descriptor).activate {
                activate(self.handle);
            }
        }
    }

    pub(super) fn deactivate(&self) {
        // SAFETY: active and not running.
        unsafe {
            if let Some(deactivate) = (*self.descriptor).deactivate {
                deactivate(self.handle);
            }
        }
    }

    /// The port behind parameter `id`.
    /// The value of every control port, by index.
    fn control_values(&self) -> impl Iterator<Item = Option<f32>> + '_ {
        self.ports
            .iter()
            .zip(&self.values)
            .map(|(p, v)| (p.kind == Kind::Control).then(|| load_f32(v)))
    }

    pub(super) fn param_port(&self, id: u32) -> Option<&Port> {
        self.ports
            .iter()
            .find(|p| p.is_param() && param_id(&p.symbol) == id)
    }

    fn text(port: &Port, value: f32) -> String {
        let near = (port.max - port.min).abs() * 1e-6;
        if let Some((_, label)) = port
            .scale
            .points
            .iter()
            .find(|(v, _)| (v - value).abs() <= near)
        {
            return label.clone();
        }
        if port.scale.toggled {
            return if value > 0.0 { "On" } else { "Off" }.to_string();
        }
        let number = if port.scale.stepped {
            format!("{value:.0}")
        } else {
            format!("{value:.3}")
        };
        number + port.scale.unit
    }

    fn save_properties(&self) -> Result<Vec<Property>> {
        let mut saved = Saved::default();
        // SAFETY: null or the plugin's interface.
        let Some(save) = (unsafe { self.state.as_ref() }).and_then(|s| s.save) else {
            return Ok(saved.properties);
        };
        // SAFETY: the instance, a store function matching its handle and the
        // feature list.
        let status = unsafe {
            save(
                self.handle,
                store,
                (&mut saved as *mut Saved).cast(),
                STATE_POD | STATE_PORTABLE,
                self.features.as_ptr(),
            )
        };
        if status != STATE_SUCCESS {
            // A sampler with nothing loaded says it failed, having stored
            // nothing; its settings are all in its ports.
            if !saved.properties.is_empty() {
                bail!("the plugin could not save its state (error {status})");
            }
            eprintln!("mm-plugin-host: the plugin saved no state (error {status})");
        }
        Ok(saved.properties)
    }

    fn restore_properties(&self, properties: Vec<Property>) -> Result<()> {
        // SAFETY: null or the plugin's interface.
        let Some(restore) = (unsafe { self.state.as_ref() }).and_then(|s| s.restore) else {
            return Ok(());
        };
        // Some plugins fail on being given nothing.
        if properties.is_empty() {
            return Ok(());
        }
        let mut saved = Saved {
            total: 0,
            properties,
        };
        self.worker.wait_idle();
        self.worker.immediate.store(true, Ordering::Release);
        // SAFETY: as in `save_properties`; the audio thread is stopped.
        let status = unsafe {
            restore(
                self.handle,
                retrieve,
                (&mut saved as *mut Saved).cast(),
                STATE_POD | STATE_PORTABLE,
                self.features.as_ptr(),
            )
        };
        self.worker.immediate.store(false, Ordering::Release);
        // A plugin asks for properties it did not save, such as an unset file.
        if status != STATE_SUCCESS && status != STATE_ERR_NO_PROPERTY {
            bail!("the plugin rejected the saved state (error {status})");
        }
        Ok(())
    }
}

/// One stored property. The value is kept in whole words so that a plugin can
/// read a number or an atom from it in place.
struct Property {
    key: u32,
    type_: u32,
    flags: u32,
    words: Vec<u64>,
    len: usize,
}

impl Property {
    fn new(key: u32, type_: u32, flags: u32, value: &[u8]) -> Self {
        let mut words = vec![0u64; value.len().div_ceil(8).max(1)];
        // SAFETY: the words hold at least `value.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(value.as_ptr(), words.as_mut_ptr().cast(), value.len());
        }
        Self {
            key,
            type_,
            flags,
            words,
            len: value.len(),
        }
    }

    fn value(&self) -> &[u8] {
        // SAFETY: the words hold at least `len` bytes.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), self.len) }
    }
}

#[derive(Default)]
struct Saved {
    properties: Vec<Property>,
    total: usize,
}

unsafe extern "C" fn store(
    handle: *mut c_void,
    key: u32,
    value: *const c_void,
    size: usize,
    type_: u32,
    flags: u32,
) -> c_int {
    if flags & STATE_POD == 0 {
        // Pointers and the like cannot be written to a project.
        return STATE_ERR_BAD_FLAGS;
    }
    // SAFETY: `handle` is the `Saved` given to `save`.
    let saved = unsafe { &mut *handle.cast::<Saved>() };
    if size > MAX_STATE - saved.total || (value.is_null() && size > 0) {
        return STATE_ERR_NO_SPACE;
    }
    // SAFETY: the plugin's value holds `size` bytes.
    let value = unsafe { bytes(value, size as u32) };
    saved.total += size;
    saved.properties.retain(|p| p.key != key);
    saved
        .properties
        .push(Property::new(key, type_, flags, value));
    STATE_SUCCESS
}

unsafe extern "C" fn retrieve(
    handle: *mut c_void,
    key: u32,
    size: *mut usize,
    type_: *mut u32,
    flags: *mut u32,
) -> *const c_void {
    // SAFETY: `handle` is the `Saved` given to `restore`.
    let saved = unsafe { &*handle.cast::<Saved>() };
    let Some(p) = saved.properties.iter().find(|p| p.key == key) else {
        return std::ptr::null();
    };
    // SAFETY: null or the plugin's out parameters.
    unsafe {
        if let Some(size) = size.as_mut() {
            *size = p.len;
        }
        if let Some(type_) = type_.as_mut() {
            *type_ = p.type_;
        }
        if let Some(flags) = flags.as_mut() {
            *flags = p.flags;
        }
    }
    p.words.as_ptr().cast()
}

/// Marks our state blob: the header's length, the header as JSON, then the
/// property values one after another.
const MAGIC: &[u8; 4] = b"mmL2";

#[derive(Serialize, Deserialize, Default)]
struct StateHeader {
    /// Control input ports by symbol.
    ports: Vec<(String, f32)>,
    properties: Vec<PropertyHeader>,
}

/// URIs rather than numbers, which differ from one process to the next.
#[derive(Serialize, Deserialize)]
struct PropertyHeader {
    key: String,
    #[serde(rename = "type")]
    type_: String,
    flags: u32,
    len: usize,
    /// The URI, when the value is itself a URI's number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    urid: Option<String>,
}

fn name_of(n: u32) -> Result<String> {
    Ok(uri_of(n)
        .context("the plugin used an unknown URI number")?
        .to_string_lossy()
        .into_owned())
}

impl Instance for Lv2 {
    fn info(&self) -> PluginInfo {
        self.info.clone()
    }

    fn params(&self) -> Vec<ParamInfo> {
        self.ports
            .iter()
            .filter(|p| p.is_param())
            .map(|p| {
                let value = load_f32(&self.values[p.index as usize]);
                ParamInfo {
                    id: param_id(&p.symbol),
                    name: p.name.clone(),
                    module: p.module.clone(),
                    min: p.min.into(),
                    max: p.max.into(),
                    default: p.default.into(),
                    value: value.into(),
                    text: Self::text(p, value),
                    stepped: p.scale.stepped,
                    hidden: p.hidden,
                    readonly: false,
                    automatable: !p.hidden && !p.trigger,
                }
            })
            .collect()
    }

    fn save_state(&self) -> Result<Vec<u8>> {
        let properties = self.save_properties()?;
        let atom_urid = urid(&format!("{ATOM}URID"));
        let mut header = StateHeader {
            ports: self
                .ports
                .iter()
                .filter(|p| p.is_param() && !p.trigger)
                .map(|p| (p.symbol.clone(), load_f32(&self.values[p.index as usize])))
                .collect(),
            properties: Vec::new(),
        };
        for p in &properties {
            let urid = match <[u8; 4]>::try_from(p.value()) {
                Ok(v) if p.type_ == atom_urid => Some(name_of(u32::from_ne_bytes(v))?),
                _ => None,
            };
            header.properties.push(PropertyHeader {
                key: name_of(p.key)?,
                type_: name_of(p.type_)?,
                flags: p.flags,
                len: p.len,
                urid,
            });
        }
        let json = serde_json::to_vec(&header)?;
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(&json);
        for p in &properties {
            out.extend_from_slice(p.value());
        }
        Ok(out)
    }

    fn load_state(&self, data: &[u8]) -> Result<()> {
        let bad = "not a saved LV2 state";
        let rest = data.strip_prefix(MAGIC.as_slice()).context(bad)?;
        let (len, rest) = rest.split_first_chunk::<4>().context(bad)?;
        let len = u32::from_le_bytes(*len) as usize;
        let header: StateHeader =
            serde_json::from_slice(rest.get(..len).context(bad)?).context(bad)?;
        let mut values = &rest[len..];
        let mut properties = Vec::new();
        for p in header.properties {
            let value = values.get(..p.len).context(bad)?;
            values = &values[p.len..];
            let number = p.urid.map(|uri| urid(&uri).to_ne_bytes());
            properties.push(Property::new(
                urid(&p.key),
                urid(&p.type_),
                p.flags,
                number.as_ref().map_or(value, |n| n.as_slice()),
            ));
        }
        for p in self.ports.iter().filter(|p| p.is_param()) {
            if let Some((_, value)) = header.ports.iter().find(|(s, _)| *s == p.symbol) {
                if value.is_finite() {
                    store_f32(&self.values[p.index as usize], value.clamp(p.min, p.max));
                }
            }
        }
        self.restore_properties(properties)
    }

    fn restores_while_stopped(&self) -> bool {
        true
    }

    fn latency(&self) -> u32 {
        self.latency.load(Ordering::Acquire)
    }

    fn take_timing_change(&self) -> bool {
        self.timing_changed.swap(false, Ordering::AcqRel)
    }

    fn gui_open(&self, parent: u64) -> Result<GuiSize> {
        let window = self.window.as_ref().context("this plugin has no window")?;
        let mut ui = lv2_ui::Ui::open(window, &self.features, parent)?;
        ui.update(self.control_values());
        let size = ui.size();
        *lock(&self.ui) = Some(ui);
        Ok(size)
    }

    fn gui_resize(&self, width: u32, height: u32) -> Result<GuiSize> {
        match lock(&self.ui).as_mut() {
            Some(ui) => ui.set_size(width, height),
            None => bail!("the plugin's window is not open"),
        }
    }

    fn gui_close(&self) {
        let ui = lock(&self.ui).take();
        drop(ui);
    }

    fn gui_idle(&self) {
        if let Some(ui) = lock(&self.ui).as_mut() {
            ui.update(self.control_values());
            if ui.idle() {
                self.ui_closed.store(true, Ordering::Release);
            }
        }
    }

    fn gui_events(&self) -> GuiEvents {
        let params: Vec<(u32, f64)> = lv2_ui::take_edits()
            .into_iter()
            .filter_map(|(index, value)| {
                let port = self.ports.get(index as usize).filter(|p| p.is_param())?;
                let value = value.is_finite().then(|| value.clamp(port.min, port.max))?;
                Some((param_id(&port.symbol), value.into()))
            })
            .collect();
        let resize = lv2_ui::take_resize().map(|size| {
            if let Some(ui) = lock(&self.ui).as_mut() {
                ui.resized(size);
            }
            GuiSize {
                width: size.0,
                height: size.1,
                resizable: false,
            }
        });
        GuiEvents {
            resize,
            closed: self.ui_closed.swap(false, Ordering::AcqRel),
            flush: !params.is_empty(),
            params,
        }
    }

    fn processor(self: Arc<Self>, max_block: usize, _: f64) -> Box<dyn Processor> {
        Box::new(Lv2Processor::new(self, max_block))
    }
}
