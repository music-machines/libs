//! The parts of the LV2 C interface this host uses, and what it offers plugins:
//! the URI map, options and logging.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

pub type Handle = *mut c_void;

#[repr(C)]
pub struct Feature {
    pub uri: *const c_char,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct Descriptor {
    pub uri: *const c_char,
    pub instantiate: Option<
        unsafe extern "C" fn(
            *const Descriptor,
            f64,
            *const c_char,
            *const *const Feature,
        ) -> Handle,
    >,
    pub connect_port: Option<unsafe extern "C" fn(Handle, u32, *mut c_void)>,
    pub activate: Option<unsafe extern "C" fn(Handle)>,
    pub run: Option<unsafe extern "C" fn(Handle, u32)>,
    pub deactivate: Option<unsafe extern "C" fn(Handle)>,
    pub cleanup: Option<unsafe extern "C" fn(Handle)>,
    pub extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
pub struct LibDescriptor {
    pub handle: *mut c_void,
    pub size: u32,
    pub cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    pub get_plugin: Option<unsafe extern "C" fn(*mut c_void, u32) -> *const Descriptor>,
}

#[repr(C)]
pub struct UridMap {
    pub handle: *mut c_void,
    pub map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
pub struct UridUnmap {
    pub handle: *mut c_void,
    pub unmap: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
}

#[repr(C)]
pub struct OptionsOption {
    pub context: c_int,
    pub subject: u32,
    pub key: u32,
    pub size: u32,
    pub type_: u32,
    pub value: *const c_void,
}

#[repr(C)]
pub struct Log {
    pub handle: *mut c_void,
    // Declared variadic in C. The extra arguments are not looked at, which the
    // Linux calling conventions allow.
    pub printf: unsafe extern "C" fn(*mut c_void, u32, *const c_char) -> c_int,
    pub vprintf: unsafe extern "C" fn(*mut c_void, u32, *const c_char, *mut c_void) -> c_int,
}

pub type RespondFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> c_int;

#[repr(C)]
pub struct WorkerInterface {
    pub work:
        Option<unsafe extern "C" fn(Handle, RespondFn, *mut c_void, u32, *const c_void) -> c_int>,
    pub work_response: Option<unsafe extern "C" fn(Handle, u32, *const c_void) -> c_int>,
    pub end_run: Option<unsafe extern "C" fn(Handle) -> c_int>,
}

#[repr(C)]
pub struct WorkerSchedule {
    pub handle: *mut c_void,
    pub schedule_work: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> c_int,
}

pub type StoreFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> c_int;
pub type RetrieveFn =
    unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
pub struct StateInterface {
    pub save: Option<
        unsafe extern "C" fn(Handle, StoreFn, *mut c_void, u32, *const *const Feature) -> c_int,
    >,
    pub restore: Option<
        unsafe extern "C" fn(Handle, RetrieveFn, *mut c_void, u32, *const *const Feature) -> c_int,
    >,
}

#[repr(C)]
pub struct MapPath {
    pub handle: *mut c_void,
    pub abstract_path: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
    pub absolute_path: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
}

#[repr(C)]
pub struct FreePath {
    pub handle: *mut c_void,
    pub free_path: unsafe extern "C" fn(*mut c_void, *mut c_char),
}

pub const STATE_POD: u32 = 1;
pub const STATE_PORTABLE: u32 = 2;
pub const STATE_SUCCESS: c_int = 0;
pub const STATE_ERR_BAD_FLAGS: c_int = 3;
pub const STATE_ERR_NO_PROPERTY: c_int = 5;
pub const STATE_ERR_NO_SPACE: c_int = 6;
pub const WORKER_SUCCESS: c_int = 0;

/// The URIs that have been given numbers. Numbers start at 1.
#[derive(Default)]
struct Urids {
    numbers: HashMap<CString, u32>,
    uris: Vec<&'static CStr>,
}

fn urids() -> std::sync::MutexGuard<'static, Urids> {
    static URIDS: OnceLock<Mutex<Urids>> = OnceLock::new();
    URIDS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn number(uri: &CStr) -> u32 {
    let mut urids = urids();
    if let Some(&n) = urids.numbers.get(uri) {
        return n;
    }
    // Kept for the life of the process: plugins hold on to unmapped strings.
    let kept: &'static CStr = Box::leak(uri.to_owned().into_boxed_c_str());
    urids.uris.push(kept);
    let n = urids.uris.len() as u32;
    urids.numbers.insert(kept.to_owned(), n);
    n
}

/// The number for `uri`.
pub fn urid(uri: &str) -> u32 {
    CString::new(uri).map_or(0, |uri| number(&uri))
}

pub fn uri_of(n: u32) -> Option<&'static CStr> {
    urids().uris.get((n as usize).checked_sub(1)?).copied()
}

pub unsafe extern "C" fn map_uri(_: *mut c_void, uri: *const c_char) -> u32 {
    if uri.is_null() {
        return 0;
    }
    // SAFETY: a NUL-terminated URI.
    number(unsafe { CStr::from_ptr(uri) })
}

pub unsafe extern "C" fn unmap_urid(_: *mut c_void, n: u32) -> *const c_char {
    uri_of(n).map_or(std::ptr::null(), CStr::as_ptr)
}

/// Messages of one plugin host that reach stderr.
const LOG_LIMIT: u32 = 200;

/// Only the format string is written: the arguments are not read.
fn log(format: *const c_char) {
    static SEEN: AtomicU32 = AtomicU32::new(0);
    if format.is_null() {
        return;
    }
    match SEEN.fetch_add(1, Ordering::Relaxed) {
        n if n < LOG_LIMIT => {
            // SAFETY: a NUL-terminated format string.
            let text = unsafe { CStr::from_ptr(format) }.to_string_lossy();
            eprintln!("plugin log: {}", text.trim_end());
        }
        LOG_LIMIT => eprintln!("plugin log: further messages are dropped"),
        _ => {}
    }
}

pub unsafe extern "C" fn log_printf(_: *mut c_void, _: u32, format: *const c_char) -> c_int {
    log(format);
    0
}

pub unsafe extern "C" fn log_vprintf(
    _: *mut c_void,
    _: u32,
    format: *const c_char,
    _: *mut c_void,
) -> c_int {
    log(format);
    0
}

/// Paths are saved as they are.
pub unsafe extern "C" fn same_path(_: *mut c_void, path: *const c_char) -> *mut c_char {
    if path.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: a NUL-terminated path; the copy is freed with `free`.
    unsafe { libc::strdup(path) }
}

pub unsafe extern "C" fn free_path(_: *mut c_void, path: *mut c_char) {
    // SAFETY: from `same_path`, so from `malloc`.
    unsafe { libc::free(path.cast()) }
}
