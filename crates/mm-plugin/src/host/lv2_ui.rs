//! An LV2 plugin's `ui:X11UI`, embedded in an X11 window.
//!
//! The window and the plugin speak through control ports alone: what a UI would
//! send the plugin's event ports is dropped.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use anyhow::{bail, Context, Result};

use super::lv2_abi::Feature;
use super::lv2_ttl::{iri_path, Bundle, Value, LV2};
use crate::types::GuiSize;

const UI: &str = "http://lv2plug.in/ns/extensions/ui#";
const PARENT: &CStr = c"http://lv2plug.in/ns/extensions/ui#parent";
const RESIZE: &CStr = c"http://lv2plug.in/ns/extensions/ui#resize";
const IDLE: &CStr = c"http://lv2plug.in/ns/extensions/ui#idleInterface";
/// What the host offers a UI: these, and whatever of the plugin's own features
/// [`SHARED`] names.
const OWN: [&CStr; 3] = [PARENT, RESIZE, IDLE];
const SHARED: [&str; 4] = [
    "http://lv2plug.in/ns/ext/urid#map",
    "http://lv2plug.in/ns/ext/urid#unmap",
    "http://lv2plug.in/ns/ext/options#options",
    "http://lv2plug.in/ns/ext/log#log",
];
/// For a UI that never says how large it is and cannot be asked.
const DEFAULT_SIZE: (u32, u32) = (640, 480);

/// A plugin's UI that this host can show.
pub(super) struct Spec {
    uri: CString,
    library: PathBuf,
    /// The plugin's bundle, with a trailing slash.
    bundle: CString,
    plugin: CString,
}

impl Spec {
    /// The first `ui:X11UI` of `plugin` whose needs the host meets.
    pub fn find(bundle: &mut Bundle, plugin: &str) -> Option<Self> {
        let uis: Vec<String> = bundle
            .graph
            .all(plugin, &format!("{UI}ui"))
            .filter_map(Value::node)
            .map(str::to_string)
            .collect();
        uis.iter().find_map(|ui| {
            if let Err(e) = bundle.read_more(ui) {
                eprintln!("mm-plugin-host: {ui}: {e:#}");
            }
            let g = &bundle.graph;
            if !g.is_a(ui, &format!("{UI}X11UI")) {
                return None;
            }
            let met = g
                .all(ui, &format!("{LV2}requiredFeature"))
                .filter_map(Value::node)
                .all(|f| SHARED.contains(&f) || OWN.iter().any(|o| o.to_bytes() == f.as_bytes()));
            let binary = g
                .one(ui, &format!("{UI}binary"))
                .or_else(|| g.one(ui, &format!("{LV2}binary")))?;
            let mut dir = bundle.dir.as_os_str().as_bytes().to_vec();
            dir.push(b'/');
            met.then_some(Self {
                uri: CString::new(ui.as_str()).ok()?,
                library: iri_path(binary.node()?)?,
                bundle: CString::new(dir).ok()?,
                plugin: CString::new(plugin).ok()?,
            })
        })
    }
}

type Handle = *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
struct Descriptor {
    uri: *const c_char,
    instantiate: Option<
        unsafe extern "C" fn(
            *const Descriptor,
            *const c_char,
            *const c_char,
            Write,
            *mut c_void,
            *mut *mut c_void,
            *const *const Feature,
        ) -> Handle,
    >,
    cleanup: Option<unsafe extern "C" fn(Handle)>,
    port_event: Option<unsafe extern "C" fn(Handle, u32, u32, u32, *const c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

/// `LV2UI_Resize`, which both sides offer each other.
#[repr(C)]
struct Resize {
    handle: *mut c_void,
    ui_resize: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int>,
}

#[repr(C)]
struct Idle {
    idle: Option<unsafe extern "C" fn(Handle) -> c_int>,
}

/// Values the UI has written to ports, not yet passed on.
static EDITS: Mutex<Vec<(u32, f32)>> = Mutex::new(Vec::new());
/// The size last asked for, `width << 32 | height`; 0 for none.
static ASKED: AtomicU64 = AtomicU64::new(0);

fn edits() -> MutexGuard<'static, Vec<(u32, f32)>> {
    EDITS.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "C" fn write_port(
    _: *mut c_void,
    port: u32,
    size: u32,
    protocol: u32,
    buffer: *const c_void,
) {
    // Protocol 0 is a float for a control port.
    if protocol != 0 || size != 4 || buffer.is_null() {
        return;
    }
    // SAFETY: four bytes, by the protocol.
    let value = unsafe { buffer.cast::<f32>().read_unaligned() };
    let mut edits = edits();
    let full = edits.len() >= 4096;
    match edits.iter_mut().find(|e| e.0 == port) {
        Some(edit) => edit.1 = value,
        None if !full => edits.push((port, value)),
        None => {}
    }
}

unsafe extern "C" fn resize(_: *mut c_void, width: c_int, height: c_int) -> c_int {
    if width <= 0 || height <= 0 {
        return 1;
    }
    ASKED.store((width as u64) << 32 | height as u64, Ordering::Release);
    0
}

pub(super) fn take_edits() -> Vec<(u32, f32)> {
    std::mem::take(&mut *edits())
}

/// The size a UI has asked for since the last call.
pub(super) fn take_resize() -> Option<(u32, u32)> {
    let size = ASKED.swap(0, Ordering::AcqRel);
    (size != 0).then_some(((size >> 32) as u32, size as u32))
}

/// An open UI. Dropping it takes it out of its window.
pub(super) struct Ui {
    descriptor: *const Descriptor,
    handle: Handle,
    idle: Option<unsafe extern "C" fn(Handle) -> c_int>,
    resize: *const Resize,
    size: (u32, u32),
    /// The bits of the value each port was last told, `None` for never.
    seen: Vec<Option<u32>>,
    _features: Features,
}

// SAFETY: used on the main thread alone.
unsafe impl Send for Ui {}

/// The feature list given to a UI, with what only it points at.
struct Features {
    list: Vec<*const Feature>,
    _own: Box<[Feature]>,
    _resize: Box<Resize>,
}

fn features(shared: &[*const Feature], parent: u64) -> Features {
    let resize = Box::new(Resize {
        handle: std::ptr::null_mut(),
        ui_resize: Some(resize),
    });
    let own: Box<[Feature]> = [
        (PARENT, parent as usize as *mut c_void),
        (RESIZE, (&*resize as *const Resize).cast_mut().cast()),
        (IDLE, std::ptr::null_mut()),
    ]
    .into_iter()
    .map(|(uri, data)| Feature {
        uri: uri.as_ptr(),
        data,
    })
    .collect();
    let mut list: Vec<*const Feature> = shared
        .iter()
        .copied()
        .filter(|f| {
            // SAFETY: null or one of the plugin's features, with a static URI.
            unsafe { f.as_ref() }.is_some_and(|f| {
                // SAFETY: as above.
                let uri = unsafe { CStr::from_ptr(f.uri) };
                SHARED.iter().any(|s| s.as_bytes() == uri.to_bytes())
            })
        })
        .collect();
    list.extend(own.iter().map(|f| f as *const Feature));
    list.push(std::ptr::null());
    Features {
        list,
        _own: own,
        _resize: resize,
    }
}

fn find_descriptor(library: &Path, uri: &CStr) -> Result<*const Descriptor> {
    // SAFETY: loading a plugin's UI runs its code, in this process of its own.
    let library = unsafe { libloading::os::unix::Library::new(library) }
        .context("loading the plugin's window")?;
    type Get = unsafe extern "C" fn(u32) -> *const Descriptor;
    // SAFETY: the symbol has this type by the LV2 UI ABI.
    let get = *unsafe { library.get::<Get>(b"lv2ui_descriptor\0") }
        .context("the plugin's window has no lv2ui_descriptor")?;
    // Kept mapped: toolkits do not survive being unloaded.
    let _ = library.into_raw();
    for index in 0..1024 {
        // SAFETY: indices are tried until null.
        let descriptor = unsafe { get(index) };
        // SAFETY: null or a descriptor with a NUL-terminated URI.
        match unsafe { descriptor.as_ref() } {
            Some(d) if unsafe { CStr::from_ptr(d.uri) } == uri => return Ok(descriptor),
            Some(_) => {}
            None => break,
        }
    }
    bail!("the plugin's window is not in its library")
}

impl Ui {
    /// `shared` are the features the plugin itself was given.
    pub fn open(spec: &Spec, shared: &[*const Feature], parent: u64) -> Result<Self> {
        let descriptor = find_descriptor(&spec.library, &spec.uri)?;
        // SAFETY: a descriptor from the mapped library.
        let d = unsafe { &*descriptor };
        let instantiate = d.instantiate.context("the window cannot be made")?;
        let features = features(shared, parent);
        edits().clear();
        ASKED.store(0, Ordering::Release);
        let mut widget: *mut c_void = std::ptr::null_mut();
        // SAFETY: NUL-terminated strings, a place for the widget, and features
        // that live as long as the UI.
        let handle = unsafe {
            instantiate(
                descriptor,
                spec.plugin.as_ptr(),
                spec.bundle.as_ptr(),
                write_port,
                std::ptr::null_mut(),
                &mut widget,
                features.list.as_ptr(),
            )
        };
        if handle.is_null() {
            bail!("the plugin could not embed its window");
        }
        let extension = |uri: &CStr| -> *const c_void {
            match d.extension_data {
                // SAFETY: a NUL-terminated URI.
                Some(get) => unsafe { get(uri.as_ptr()) },
                None => std::ptr::null(),
            }
        };
        // SAFETY: null or the interface of that name.
        let idle = unsafe { extension(IDLE).cast::<Idle>().as_ref() }.and_then(|i| i.idle);
        let size = take_resize()
            .or_else(|| window_size(widget as usize as u64))
            .unwrap_or(DEFAULT_SIZE);
        Ok(Self {
            descriptor,
            handle,
            idle,
            resize: extension(RESIZE).cast(),
            size,
            seen: Vec::new(),
            _features: features,
        })
    }

    /// Tell the UI the ports that have changed. `values` are all ports', by
    /// index, `None` for those that are not controls.
    pub fn update(&mut self, values: impl Iterator<Item = Option<f32>>) {
        // SAFETY: a descriptor from the mapped library.
        let Some(port_event) = (unsafe { (*self.descriptor).port_event }) else {
            return;
        };
        for (port, value) in values.enumerate() {
            if port == self.seen.len() {
                self.seen.push(None);
            }
            let Some(value) = value else {
                continue;
            };
            if self.seen[port].replace(value.to_bits()) != Some(value.to_bits()) {
                // SAFETY: a live UI, and a float the call may read.
                unsafe { port_event(self.handle, port as u32, 4, 0, (&raw const value).cast()) };
            }
        }
    }

    /// Let the UI do its work. Whether it has closed.
    pub fn idle(&mut self) -> bool {
        // SAFETY: a live UI, on the main thread.
        self.idle
            .is_some_and(|idle| unsafe { idle(self.handle) } != 0)
    }

    fn resizer(&self) -> Option<unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int> {
        // SAFETY: null or the UI's interface.
        unsafe { self.resize.as_ref() }.and_then(|r| r.ui_resize)
    }

    pub fn size(&self) -> GuiSize {
        GuiSize {
            width: self.size.0,
            height: self.size.1,
            resizable: self.resizer().is_some(),
        }
    }

    pub fn set_size(&mut self, width: u32, height: u32) -> Result<GuiSize> {
        let Some(resizer) = self.resizer() else {
            bail!("this plugin's window cannot be resized");
        };
        let clamp = |n: u32| n.min(c_int::MAX as u32) as c_int;
        // SAFETY: the UI's own function, with its handle.
        if unsafe { resizer(self.handle, clamp(width), clamp(height)) } != 0 {
            bail!("the plugin refused that size");
        }
        // A UI that settles on another size says so.
        self.size = take_resize().unwrap_or((width, height));
        Ok(self.size())
    }

    /// Note a size the UI asked for by itself.
    pub fn resized(&mut self, size: (u32, u32)) {
        self.size = size;
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        // SAFETY: undoing `open`, on the main thread.
        unsafe {
            if let Some(cleanup) = (*self.descriptor).cleanup {
                cleanup(self.handle);
            }
        }
    }
}

/// The size of X11 window `window`, asked of the display where there is one.
/// Only for windows a UI has made: Xlib ends the process over a bad one.
fn window_size(window: u64) -> Option<(u32, u32)> {
    if window == 0 || std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return None;
    }
    type Open = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type Close = unsafe extern "C" fn(*mut c_void) -> c_int;
    type Geometry = unsafe extern "C" fn(
        *mut c_void,
        std::ffi::c_ulong,
        *mut std::ffi::c_ulong,
        *mut c_int,
        *mut c_int,
        *mut u32,
        *mut u32,
        *mut u32,
        *mut u32,
    ) -> c_int;
    // SAFETY: Xlib's functions with their C types.
    unsafe {
        let x11 = libloading::Library::new("libX11.so.6").ok()?;
        let open = *x11.get::<Open>(b"XOpenDisplay\0").ok()?;
        let close = *x11.get::<Close>(b"XCloseDisplay\0").ok()?;
        let geometry = *x11.get::<Geometry>(b"XGetGeometry\0").ok()?;
        let display = open(std::ptr::null());
        if display.is_null() {
            return None;
        }
        let (mut root, mut x, mut y) = (0, 0, 0);
        let (mut width, mut height, mut border, mut depth) = (0, 0, 0, 0);
        let found = geometry(
            display,
            window as _,
            &mut root,
            &mut x,
            &mut y,
            &mut width,
            &mut height,
            &mut border,
            &mut depth,
        );
        close(display);
        (found != 0 && width > 1 && height > 1).then_some((width, height))
    }
}
