//! CLAP: a thin wrapper over the C interface.

use std::ffi::{c_char, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use clap_sys::entry::clap_plugin_entry;
use clap_sys::ext::audio_ports::{
    clap_audio_port_info, clap_plugin_audio_ports, CLAP_EXT_AUDIO_PORTS,
};
use clap_sys::ext::gui::{clap_host_gui, CLAP_EXT_GUI};
use clap_sys::ext::latency::{clap_host_latency, clap_plugin_latency, CLAP_EXT_LATENCY};
use clap_sys::ext::log::{clap_host_log, clap_log_severity, CLAP_EXT_LOG};
use clap_sys::ext::note_ports::{
    clap_note_port_info, clap_plugin_note_ports, CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP,
    CLAP_NOTE_DIALECT_MIDI,
};
use clap_sys::ext::params::{
    clap_host_params, clap_param_clear_flags, clap_param_info, clap_param_rescan_flags,
    clap_plugin_params, CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_HIDDEN,
    CLAP_PARAM_IS_READONLY, CLAP_PARAM_IS_STEPPED,
};
use clap_sys::ext::posix_fd_support::{clap_host_posix_fd_support, CLAP_EXT_POSIX_FD_SUPPORT};
use clap_sys::ext::state::{clap_host_state, clap_plugin_state, CLAP_EXT_STATE};
use clap_sys::ext::tail::{clap_host_tail, clap_plugin_tail, CLAP_EXT_TAIL};
use clap_sys::ext::thread_check::{clap_host_thread_check, CLAP_EXT_THREAD_CHECK};
use clap_sys::ext::timer_support::{clap_host_timer_support, CLAP_EXT_TIMER_SUPPORT};
use clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::{clap_version_is_compatible, CLAP_VERSION};

use crate::types::{GuiSize, OutputPort, ParamInfo, PluginDescriptor, PluginInfo, MAX_AUX_OUTPUTS};

use super::backend::GuiEvents;
use super::backend::{Instance, Processor};
use super::clap_audio::ClapProcessor;
use super::clap_gui::{self, Window};
use super::{IS_AUDIO, IS_MAIN};

/// Multi-output samplers and mixers have dozens of ports.
const MAX_PORTS: u32 = 128;
const MAX_CHANNELS: u32 = 32;
const MAX_PARAMS: u32 = 10_000;
const MAX_STATE: usize = 128 << 20;

/// Set by the plugin through `request_callback`.
static CALLBACK_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Set through `request_restart`: deactivate and activate again, which is the
/// only way CLAP lets a running plugin change its latency.
static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);
/// Set when the latency or tail should be read again.
static TIMING_CHANGED: AtomicBool = AtomicBool::new(false);

fn text(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: a non-null CLAP string is NUL terminated.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn array_text(array: &[c_char]) -> String {
    let bytes: Vec<u8> = array
        .iter()
        .map(|&c| c as u8)
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// An initialised `.clap` file. It is never unloaded: the process exits instead.
pub(crate) struct Library {
    factory: *const clap_plugin_factory,
}

impl Library {
    pub fn open(path: &Path) -> Result<Self> {
        // SAFETY: loading a plugin runs its code. That is this process's job, and
        // why it is a process of its own.
        let library = unsafe { libloading::Library::new(path) }
            .with_context(|| format!("loading {}", path.display()))?;
        // SAFETY: `clap_entry` is a static of this type by the CLAP ABI.
        let entry = unsafe {
            library
                .get::<*const clap_plugin_entry>(b"clap_entry\0")
                .map(|symbol| *symbol)
        }
        .context("not a CLAP plugin: no clap_entry")?;
        // Keep the code mapped for the life of the process.
        std::mem::forget(library);
        // SAFETY: the entry is a valid static in the mapped library.
        let entry = unsafe { &*entry };
        if !clap_version_is_compatible(entry.clap_version) {
            bail!("unsupported CLAP version");
        }
        let c_path = CString::new(path.as_os_str().as_bytes())?;
        let init = entry.init.context("entry has no init")?;
        // SAFETY: called once, with the path as the ABI requires.
        if !unsafe { init(c_path.as_ptr()) } {
            bail!("the plugin library failed to initialise");
        }
        let get_factory = entry.get_factory.context("entry has no get_factory")?;
        // SAFETY: the entry is initialised.
        let factory = unsafe { get_factory(CLAP_PLUGIN_FACTORY_ID.as_ptr()) };
        if factory.is_null() {
            bail!("no plugin factory");
        }
        Ok(Self {
            factory: factory.cast(),
        })
    }

    pub fn descriptors(&self) -> Vec<PluginDescriptor> {
        // SAFETY: a factory pointer from an initialised entry.
        let factory = unsafe { &*self.factory };
        let (Some(count), Some(get)) = (factory.get_plugin_count, factory.get_plugin_descriptor)
        else {
            return Vec::new();
        };
        // SAFETY: as above.
        let count = unsafe { count(self.factory) }.min(1024);
        (0..count)
            // SAFETY: `i` is below the plugin count.
            .filter_map(|i| unsafe { get(self.factory, i).as_ref() })
            .map(descriptor)
            .collect()
    }
}

fn descriptor(d: &clap_plugin_descriptor) -> PluginDescriptor {
    let mut features = Vec::new();
    let mut at = d.features;
    // SAFETY: `features` is a null-terminated array of strings.
    while !at.is_null() && features.len() < 64 && !unsafe { *at }.is_null() {
        // SAFETY: as above.
        unsafe {
            features.push(text(*at));
            at = at.add(1);
        }
    }
    PluginDescriptor {
        id: text(d.id),
        name: text(d.name),
        vendor: text(d.vendor),
        version: text(d.version),
        description: text(d.description),
        features,
    }
}

/// How a plugin wants notes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dialects {
    pub clap: bool,
    pub midi: bool,
}

/// An activated plugin. The main thread uses the methods here; the audio thread
/// uses the raw pointer for `process` and `flush`, as CLAP allows.
pub(crate) struct Clap {
    plugin: *const clap_plugin,
    params: *const clap_plugin_params,
    state: *const clap_plugin_state,
    latency: *const clap_plugin_latency,
    tail: *const clap_plugin_tail,
    sample_rate: f64,
    max_block: u32,
    pub inputs: Vec<u32>,
    pub outputs: Vec<u32>,
    pub notes: Dialects,
    info: PluginInfo,
    window: Window,
    _host: Box<clap_host>,
}

// SAFETY: CLAP defines which thread may call what, and this host follows it.
unsafe impl Send for Clap {}
// SAFETY: as above.
unsafe impl Sync for Clap {}

impl Clap {
    pub fn load(path: &Path, id: &str, sample_rate: f64, max_block: u32) -> Result<Self> {
        let library = Library::open(path)?;
        let name = library
            .descriptors()
            .into_iter()
            .find(|d| d.id == id)
            .ok_or_else(|| anyhow!("no plugin {id} in {}", path.display()))?
            .name;
        let host = Box::new(clap_host {
            clap_version: CLAP_VERSION,
            host_data: std::ptr::null_mut(),
            name: c"music-machines".as_ptr(),
            vendor: c"music-machines".as_ptr(),
            url: c"https://github.com/music-machines".as_ptr(),
            version: c"0.0.1".as_ptr(),
            get_extension: Some(host_get_extension),
            request_restart: Some(host_request_restart),
            request_process: Some(host_noop),
            request_callback: Some(host_request_callback),
        });
        let c_id = CString::new(id)?;
        // SAFETY: a factory from an initialised entry.
        let create = unsafe { &*library.factory }
            .create_plugin
            .context("factory cannot create plugins")?;
        // SAFETY: `host` lives as long as the instance.
        let plugin = unsafe { create(library.factory, &*host, c_id.as_ptr()) };
        // SAFETY: null or a plugin we now own.
        let p = unsafe { plugin.as_ref() }.context("the plugin could not be created")?;
        let init = p.init.context("plugin has no init")?;
        // SAFETY: first call on a new plugin, on the main thread.
        if !unsafe { init(plugin) } {
            bail!("the plugin failed to initialise");
        }

        let extension = |id: &CStr| -> *const c_void {
            match p.get_extension {
                // SAFETY: the plugin is initialised.
                Some(get) => unsafe { get(plugin, id.as_ptr()) },
                None => std::ptr::null(),
            }
        };
        let params: *const clap_plugin_params = extension(CLAP_EXT_PARAMS).cast();
        let state: *const clap_plugin_state = extension(CLAP_EXT_STATE).cast();
        let latency: *const clap_plugin_latency = extension(CLAP_EXT_LATENCY).cast();
        let tail: *const clap_plugin_tail = extension(CLAP_EXT_TAIL).cast();
        let inputs = audio_ports(plugin, extension(CLAP_EXT_AUDIO_PORTS).cast(), true)?;
        let outputs = audio_ports(plugin, extension(CLAP_EXT_AUDIO_PORTS).cast(), false)?;
        let notes = note_dialects(plugin, extension(CLAP_EXT_NOTE_PORTS).cast());
        let note_output = note_outputs(plugin, extension(CLAP_EXT_NOTE_PORTS).cast());
        let aux_outputs = port_names(plugin, extension(CLAP_EXT_AUDIO_PORTS).cast(), &outputs);
        let window = Window {
            plugin,
            gui: extension(CLAP_EXT_GUI).cast(),
            timers: extension(CLAP_EXT_TIMER_SUPPORT).cast(),
            fds: extension(CLAP_EXT_POSIX_FD_SUPPORT).cast(),
        };

        let mut instance = Self {
            plugin,
            params,
            state,
            latency,
            tail,
            sample_rate,
            max_block,
            info: PluginInfo {
                name,
                audio_inputs: inputs.first().copied().unwrap_or(0),
                audio_outputs: outputs.first().copied().unwrap_or(0),
                sidechain_inputs: inputs.get(1).copied().unwrap_or(0),
                note_input: notes.clap || notes.midi,
                note_output,
                aux_outputs,
                latency: 0,
                tail: 0,
                has_state: !state.is_null(),
                gui: window.embeds(),
            },
            window,
            inputs,
            outputs,
            notes,
            _host: host,
        };
        instance.activate()?;
        instance.info.latency = Instance::latency(&instance);
        instance.info.tail = Instance::tail(&instance);
        Ok(instance)
    }

    /// Activate the inactive plugin, on the main thread.
    fn activate(&self) -> Result<()> {
        // SAFETY: a live plugin.
        let activate = unsafe { (*self.plugin).activate }.context("plugin has no activate")?;
        // SAFETY: initialised and inactive, on the main thread.
        if !unsafe { activate(self.plugin, self.sample_rate, 1, self.max_block) } {
            bail!("the plugin refused to activate at {} Hz", self.sample_rate);
        }
        Ok(())
    }

    pub fn raw(&self) -> *const clap_plugin {
        self.plugin
    }

    pub fn params_ext(&self) -> *const clap_plugin_params {
        self.params
    }
}

impl Instance for Clap {
    fn info(&self) -> PluginInfo {
        self.info.clone()
    }

    fn tail(&self) -> u32 {
        // SAFETY: null or the plugin's extension.
        match unsafe { self.tail.as_ref() }.and_then(|t| t.get) {
            // SAFETY: the plugin is active.
            Some(get) => match unsafe { get(self.plugin) } {
                frames if frames >= i32::MAX as u32 => u32::MAX,
                frames => frames,
            },
            None => 0,
        }
    }

    fn reactivate(&self) -> Result<()> {
        // SAFETY: active and not processing, on the main thread.
        unsafe {
            if let Some(deactivate) = (*self.plugin).deactivate {
                deactivate(self.plugin);
            }
        }
        self.activate()
    }

    fn take_restart_request(&self) -> bool {
        RESTART_REQUESTED.swap(false, Ordering::AcqRel)
    }

    fn take_timing_change(&self) -> bool {
        TIMING_CHANGED.swap(false, Ordering::AcqRel)
    }

    fn gui_open(&self, parent: u64) -> Result<GuiSize> {
        self.window.open(parent)
    }

    fn gui_resize(&self, width: u32, height: u32) -> Result<GuiSize> {
        self.window.resize(width, height)
    }

    fn gui_close(&self) {
        self.window.close();
    }

    fn gui_idle(&self) {
        self.window.idle();
    }

    fn gui_events(&self) -> GuiEvents {
        Window::events()
    }

    fn processor(self: Arc<Self>, max_block: usize, _: f64) -> Box<dyn Processor> {
        Box::new(ClapProcessor::new(self, max_block))
    }

    fn latency(&self) -> u32 {
        // SAFETY: null or the plugin's extension, called on the main thread.
        match unsafe { self.latency.as_ref() }.and_then(|l| l.get) {
            // SAFETY: the plugin is active.
            Some(get) => unsafe { get(self.plugin) },
            None => 0,
        }
    }

    fn run_main_thread_callback(&self) {
        if CALLBACK_REQUESTED.swap(false, Ordering::AcqRel) {
            // SAFETY: the plugin asked for this, and this is the main thread.
            unsafe {
                if let Some(f) = (*self.plugin).on_main_thread {
                    f(self.plugin);
                }
            }
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        // SAFETY: null or the plugin's extension.
        let Some(ext) = (unsafe { self.params.as_ref() }) else {
            return Vec::new();
        };
        let (Some(count), Some(get_info), Some(get_value)) =
            (ext.count, ext.get_info, ext.get_value)
        else {
            return Vec::new();
        };
        // SAFETY: main-thread calls on a live plugin.
        let count = unsafe { count(self.plugin) }.min(MAX_PARAMS);
        let mut out = Vec::with_capacity(count as usize);
        for index in 0..count {
            // SAFETY: an all-zero `clap_param_info` is valid.
            let mut info: clap_param_info = unsafe { std::mem::zeroed() };
            // SAFETY: `index` is below the count.
            if !unsafe { get_info(self.plugin, index, &mut info) } {
                continue;
            }
            let mut value = info.default_value;
            // SAFETY: `info.id` was just reported.
            unsafe { get_value(self.plugin, info.id, &mut value) };
            let mut buffer = [0 as c_char; 256];
            let shown = ext.value_to_text.is_some_and(|f| {
                // SAFETY: the buffer and its length match.
                unsafe {
                    f(
                        self.plugin,
                        info.id,
                        value,
                        buffer.as_mut_ptr(),
                        buffer.len() as u32,
                    )
                }
            });
            out.push(ParamInfo {
                id: info.id,
                name: array_text(&info.name),
                module: array_text(&info.module),
                min: info.min_value,
                max: info.max_value,
                default: info.default_value,
                value,
                text: if shown {
                    array_text(&buffer)
                } else {
                    format!("{value:.3}")
                },
                stepped: info.flags & CLAP_PARAM_IS_STEPPED != 0,
                hidden: info.flags & CLAP_PARAM_IS_HIDDEN != 0,
                readonly: info.flags & CLAP_PARAM_IS_READONLY != 0,
                automatable: info.flags & CLAP_PARAM_IS_AUTOMATABLE != 0,
            });
        }
        out
    }

    fn save_state(&self) -> Result<Vec<u8>> {
        // SAFETY: null or the plugin's extension.
        let Some(save) = (unsafe { self.state.as_ref() }).and_then(|s| s.save) else {
            return Ok(Vec::new());
        };
        let mut out: Vec<u8> = Vec::new();
        let stream = clap_ostream {
            ctx: (&mut out as *mut Vec<u8>).cast(),
            write: Some(stream_write),
        };
        // SAFETY: `stream` and `out` outlive the call.
        if !unsafe { save(self.plugin, &stream) } {
            bail!("the plugin could not save its state");
        }
        Ok(out)
    }

    fn load_state(&self, data: &[u8]) -> Result<()> {
        // SAFETY: null or the plugin's extension.
        let Some(load) = (unsafe { self.state.as_ref() }).and_then(|s| s.load) else {
            if data.is_empty() {
                return Ok(());
            }
            bail!("the plugin has no state support");
        };
        let mut rest = data;
        let stream = clap_istream {
            ctx: (&mut rest as *mut &[u8]).cast(),
            read: Some(stream_read),
        };
        // SAFETY: `stream` and `rest` outlive the call.
        if !unsafe { load(self.plugin, &stream) } {
            bail!("the plugin rejected the saved state");
        }
        Ok(())
    }
}

/// Channel counts of the audio ports, the main one first.
fn audio_ports(
    plugin: *const clap_plugin,
    ext: *const clap_plugin_audio_ports,
    input: bool,
) -> Result<Vec<u32>> {
    // SAFETY: null or the plugin's extension.
    let Some((count, get)) = (unsafe { ext.as_ref() }).and_then(|e| Some((e.count?, e.get?)))
    else {
        return Ok(Vec::new());
    };
    // SAFETY: main thread, plugin inactive.
    let count = unsafe { count(plugin, input) };
    if count > MAX_PORTS {
        bail!("the plugin has too many audio ports ({count})");
    }
    (0..count)
        .map(|index| {
            // SAFETY: an all-zero `clap_audio_port_info` is valid.
            let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
            // SAFETY: `index` is below the count.
            if !unsafe { get(plugin, index, input, &mut info) } {
                bail!("the plugin did not describe an audio port");
            }
            if info.channel_count > MAX_CHANNELS {
                bail!("an audio port has too many channels");
            }
            Ok(info.channel_count)
        })
        .collect()
}

/// The output ports after the main one, named.
fn port_names(
    plugin: *const clap_plugin,
    ext: *const clap_plugin_audio_ports,
    outputs: &[u32],
) -> Vec<OutputPort> {
    // SAFETY: null or the plugin's extension.
    let get = unsafe { ext.as_ref() }.and_then(|e| e.get);
    outputs
        .iter()
        .enumerate()
        .skip(1)
        .take(MAX_AUX_OUTPUTS)
        .map(|(index, &channels)| {
            // SAFETY: an all-zero `clap_audio_port_info` is valid.
            let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
            // SAFETY: `index` was described before.
            let told =
                get.is_some_and(|get| unsafe { get(plugin, index as u32, false, &mut info) });
            let name = if told {
                array_text(&info.name)
            } else {
                String::new()
            };
            OutputPort {
                name: match name.is_empty() {
                    true => format!("Output {}", index + 1),
                    false => name,
                },
                channels,
            }
        })
        .collect()
}

fn note_outputs(plugin: *const clap_plugin, ext: *const clap_plugin_note_ports) -> bool {
    // SAFETY: null or the plugin's extension, on the main thread.
    unsafe { ext.as_ref() }
        .and_then(|e| e.count)
        .is_some_and(|count| unsafe { count(plugin, false) } > 0)
}

fn note_dialects(plugin: *const clap_plugin, ext: *const clap_plugin_note_ports) -> Dialects {
    let mut dialects = Dialects {
        clap: false,
        midi: false,
    };
    // SAFETY: null or the plugin's extension.
    let Some((count, get)) = (unsafe { ext.as_ref() }).and_then(|e| Some((e.count?, e.get?)))
    else {
        return dialects;
    };
    // SAFETY: main thread, plugin inactive.
    if unsafe { count(plugin, true) } > 0 {
        // SAFETY: an all-zero `clap_note_port_info` is valid.
        let mut info: clap_note_port_info = unsafe { std::mem::zeroed() };
        // SAFETY: port 0 exists.
        if unsafe { get(plugin, 0, true, &mut info) } {
            dialects.clap = info.supported_dialects & CLAP_NOTE_DIALECT_CLAP != 0;
            dialects.midi = info.supported_dialects & CLAP_NOTE_DIALECT_MIDI != 0;
        }
    }
    dialects
}

unsafe extern "C" fn stream_write(
    stream: *const clap_ostream,
    buffer: *const c_void,
    size: u64,
) -> i64 {
    // SAFETY: `ctx` is the `Vec` set up in `save_state`, and `buffer` holds
    // `size` bytes.
    unsafe {
        let out = &mut *(*stream).ctx.cast::<Vec<u8>>();
        let size = size as usize;
        if size > MAX_STATE - out.len() {
            return -1;
        }
        out.extend_from_slice(std::slice::from_raw_parts(buffer.cast::<u8>(), size));
        size as i64
    }
}

unsafe extern "C" fn stream_read(
    stream: *const clap_istream,
    buffer: *mut c_void,
    size: u64,
) -> i64 {
    // SAFETY: `ctx` is the slice set up in `load_state`, and `buffer` has room
    // for `size` bytes.
    unsafe {
        let rest = &mut *(*stream).ctx.cast::<&[u8]>();
        let n = rest.len().min(size as usize);
        std::ptr::copy_nonoverlapping(rest.as_ptr(), buffer.cast::<u8>(), n);
        *rest = &rest[n..];
        n as i64
    }
}

static LOG: clap_host_log = clap_host_log {
    log: Some(host_log),
};
static THREAD_CHECK: clap_host_thread_check = clap_host_thread_check {
    is_main_thread: Some(host_is_main_thread),
    is_audio_thread: Some(host_is_audio_thread),
};
static HOST_LATENCY: clap_host_latency = clap_host_latency {
    changed: Some(host_timing_changed),
};
static HOST_TAIL: clap_host_tail = clap_host_tail {
    changed: Some(host_timing_changed),
};
static HOST_PARAMS: clap_host_params = clap_host_params {
    rescan: Some(host_rescan),
    clear: Some(host_clear),
    request_flush: Some(clap_gui::request_flush),
};
static HOST_STATE: clap_host_state = clap_host_state {
    mark_dirty: Some(host_noop),
};

unsafe extern "C" fn host_get_extension(_: *const clap_host, id: *const c_char) -> *const c_void {
    if id.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a NUL-terminated extension id.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_LOG {
        (&LOG as *const clap_host_log).cast()
    } else if id == CLAP_EXT_THREAD_CHECK {
        (&THREAD_CHECK as *const clap_host_thread_check).cast()
    } else if id == CLAP_EXT_LATENCY {
        (&HOST_LATENCY as *const clap_host_latency).cast()
    } else if id == CLAP_EXT_TAIL {
        (&HOST_TAIL as *const clap_host_tail).cast()
    } else if id == CLAP_EXT_PARAMS {
        (&HOST_PARAMS as *const clap_host_params).cast()
    } else if id == CLAP_EXT_STATE {
        (&HOST_STATE as *const clap_host_state).cast()
    } else if id == CLAP_EXT_GUI {
        (&clap_gui::HOST_GUI as *const clap_host_gui).cast()
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        (&clap_gui::HOST_TIMERS as *const clap_host_timer_support).cast()
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT {
        (&clap_gui::HOST_FDS as *const clap_host_posix_fd_support).cast()
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn host_noop(_: *const clap_host) {}

unsafe extern "C" fn host_request_callback(_: *const clap_host) {
    CALLBACK_REQUESTED.store(true, Ordering::Release);
}

unsafe extern "C" fn host_request_restart(_: *const clap_host) {
    RESTART_REQUESTED.store(true, Ordering::Release);
}

unsafe extern "C" fn host_timing_changed(_: *const clap_host) {
    TIMING_CHANGED.store(true, Ordering::Release);
}

unsafe extern "C" fn host_rescan(_: *const clap_host, _: clap_param_rescan_flags) {}

unsafe extern "C" fn host_clear(_: *const clap_host, _: clap_id, _: clap_param_clear_flags) {}

unsafe extern "C" fn host_log(
    _: *const clap_host,
    severity: clap_log_severity,
    msg: *const c_char,
) {
    // Plugins may log from the audio thread on every block: only the start of a
    // flood is written, so that a full stderr cannot stall processing.
    static SEEN: AtomicU32 = AtomicU32::new(0);
    match SEEN.fetch_add(1, Ordering::Relaxed) {
        n if n < LOG_LIMIT => eprintln!("plugin log {severity}: {}", text(msg)),
        LOG_LIMIT => eprintln!("plugin log: further messages are dropped"),
        _ => {}
    }
}

/// Messages of one plugin host that reach stderr.
const LOG_LIMIT: u32 = 200;

unsafe extern "C" fn host_is_main_thread(_: *const clap_host) -> bool {
    IS_MAIN.get()
}

unsafe extern "C" fn host_is_audio_thread(_: *const clap_host) -> bool {
    IS_AUDIO.get()
}
