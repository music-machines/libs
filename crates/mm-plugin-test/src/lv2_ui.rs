//! The LV2 gain plugin's window. It draws nothing, so a test can hand it any
//! number as the parent. Once it has been told the gain, its first idle call
//! stands for the user turning it down to [`GUI_GAIN`] and the window asking to
//! be `GUI_WIDTH + parent % 100` wide.

use std::ffi::{c_char, c_int, c_void, CStr};

use crate::{GUI_CLOSING_PARENT, GUI_GAIN, GUI_REFUSED_PARENT, GUI_SIZE, GUI_WIDTH};

const GAIN_PORT: u32 = 4;

type Write = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct Resize {
    handle: *mut c_void,
    ui_resize: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
}

#[repr(C)]
struct Idle {
    idle: unsafe extern "C" fn(*mut c_void) -> c_int,
}

struct Ui {
    write: Write,
    controller: *mut c_void,
    host: *const Resize,
    parent: u64,
    told: bool,
    acted: bool,
}

#[repr(C)]
pub struct Descriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(
        *const Descriptor,
        *const c_char,
        *const c_char,
        Write,
        *mut c_void,
        *mut *mut c_void,
        *const *const Feature,
    ) -> *mut c_void,
    cleanup: unsafe extern "C" fn(*mut c_void),
    port_event: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void),
    extension_data: unsafe extern "C" fn(*const c_char) -> *const c_void,
}

// SAFETY: constant data.
unsafe impl Sync for Descriptor {}

unsafe fn ask(ui: &Ui, width: u32, height: u32) {
    // SAFETY: the host's feature, which outlives the window.
    unsafe {
        if let Some(host) = ui.host.as_ref() {
            (host.ui_resize)(host.handle, width as c_int, height as c_int);
        }
    }
}

unsafe extern "C" fn instantiate(
    _: *const Descriptor,
    _: *const c_char,
    _: *const c_char,
    write: Write,
    controller: *mut c_void,
    widget: *mut *mut c_void,
    features: *const *const Feature,
) -> *mut c_void {
    let mut parent = 0;
    let mut host: *const Resize = std::ptr::null();
    let mut at = features;
    // SAFETY: a null-terminated list of features.
    unsafe {
        while let Some(f) = (*at).as_ref() {
            match CStr::from_ptr(f.uri).to_bytes() {
                b"http://lv2plug.in/ns/extensions/ui#parent" => parent = f.data as usize as u64,
                b"http://lv2plug.in/ns/extensions/ui#resize" => host = f.data.cast(),
                _ => {}
            }
            at = at.add(1);
        }
    }
    if parent == 0 || parent == GUI_REFUSED_PARENT {
        return std::ptr::null_mut();
    }
    let ui = Box::new(Ui {
        write,
        controller,
        host,
        parent,
        told: false,
        acted: false,
    });
    // SAFETY: the host's place for the widget.
    unsafe {
        *widget = (parent + 1) as usize as *mut c_void;
        ask(&ui, GUI_SIZE.0, GUI_SIZE.1);
    }
    Box::into_raw(ui).cast()
}

unsafe extern "C" fn cleanup(ui: *mut c_void) {
    // SAFETY: from `instantiate`, and not used again.
    drop(unsafe { Box::from_raw(ui.cast::<Ui>()) });
}

unsafe extern "C" fn port_event(ui: *mut c_void, port: u32, _: u32, _: u32, _: *const c_void) {
    // SAFETY: a live window.
    let ui = unsafe { &mut *ui.cast::<Ui>() };
    ui.told |= port == GAIN_PORT;
}

unsafe extern "C" fn idle(ui: *mut c_void) -> c_int {
    // SAFETY: a live window.
    let ui = unsafe { &mut *ui.cast::<Ui>() };
    if ui.parent == GUI_CLOSING_PARENT {
        return 1;
    }
    if ui.told && !ui.acted {
        ui.acted = true;
        let gain = GUI_GAIN as f32;
        // SAFETY: the host's function and a float it may read.
        unsafe {
            (ui.write)(ui.controller, GAIN_PORT, 4, 0, (&raw const gain).cast());
            ask(ui, GUI_WIDTH + (ui.parent % 100) as u32, GUI_SIZE.1);
        }
    }
    0
}

/// Widths come in tens.
unsafe extern "C" fn resize(ui: *mut c_void, width: c_int, height: c_int) -> c_int {
    // SAFETY: a live window.
    unsafe {
        ask(
            &*ui.cast::<Ui>(),
            (width - width % 10) as u32,
            height as u32,
        )
    };
    0
}

static IDLE: Idle = Idle { idle };

struct Resizer(Resize);

// SAFETY: constant data.
unsafe impl Sync for Resizer {}

static RESIZE: Resizer = Resizer(Resize {
    handle: std::ptr::null_mut(),
    ui_resize: resize,
});

unsafe extern "C" fn extension_data(uri: *const c_char) -> *const c_void {
    // SAFETY: a NUL-terminated URI.
    match unsafe { CStr::from_ptr(uri) }.to_bytes() {
        b"http://lv2plug.in/ns/extensions/ui#idleInterface" => (&raw const IDLE).cast(),
        b"http://lv2plug.in/ns/extensions/ui#resize" => (&raw const RESIZE.0).cast(),
        _ => std::ptr::null(),
    }
}

static DESCRIPTOR: Descriptor = Descriptor {
    uri: c"urn:mm:test:gain:ui".as_ptr(),
    instantiate,
    cleanup,
    port_event,
    extension_data,
};

/// # Safety
///
/// Called by an LV2 host.
#[no_mangle]
pub unsafe extern "C" fn lv2ui_descriptor(index: u32) -> *const Descriptor {
    if index == 0 {
        &DESCRIPTOR
    } else {
        std::ptr::null()
    }
}
