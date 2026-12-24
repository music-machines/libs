//! The CLAP gain plugin's window: there is none, so a test can hand it any
//! number as the parent. Showing it starts a timer, whose tick writes to a pipe
//! the host watches, and that stands for the user turning the gain down to
//! [`GUI_GAIN`] and the window asking to be `GUI_WIDTH + parent % 100` wide.

use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

use clap_sys::ext::gui::*;
use clap_sys::ext::params::{clap_host_params, CLAP_EXT_PARAMS};
use clap_sys::ext::posix_fd_support::*;
use clap_sys::ext::timer_support::*;
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;

use crate::plugin::{host_of, set_gain};
use crate::{GUI_CLOSING_PARENT, GUI_GAIN, GUI_REFUSED_PARENT, GUI_SIZE, GUI_WIDTH};

/// One plugin to a host process, so one window.
static PARENT: AtomicU64 = AtomicU64::new(0);
static WIDTH: AtomicU32 = AtomicU32::new(GUI_SIZE.0);
static HEIGHT: AtomicU32 = AtomicU32::new(GUI_SIZE.1);
static TIMER: AtomicU32 = AtomicU32::new(u32::MAX);
static PIPE: [AtomicI32; 2] = [AtomicI32::new(-1), AtomicI32::new(-1)];

unsafe fn host_ext<T>(host: *const clap_host, id: &std::ffi::CStr) -> Option<&'static T> {
    // SAFETY: the host outlives the plugin, and so do its extensions.
    unsafe {
        (*host)
            .get_extension
            .and_then(|get| get(host, id.as_ptr()).cast::<T>().as_ref())
    }
}

unsafe extern "C" fn is_api_supported(
    _: *const clap_plugin,
    api: *const std::ffi::c_char,
    floating: bool,
) -> bool {
    // SAFETY: a NUL-terminated name.
    !floating && unsafe { std::ffi::CStr::from_ptr(api) } == CLAP_WINDOW_API_X11
}

unsafe extern "C" fn create(
    plugin: *const clap_plugin,
    api: *const std::ffi::c_char,
    floating: bool,
) -> bool {
    WIDTH.store(GUI_SIZE.0, Ordering::Relaxed);
    HEIGHT.store(GUI_SIZE.1, Ordering::Relaxed);
    // SAFETY: the host's arguments.
    unsafe { is_api_supported(plugin, api, floating) }
}

unsafe fn stop(host: *const clap_host) {
    let timer = TIMER.swap(u32::MAX, Ordering::Relaxed);
    // SAFETY: the host's extensions; the descriptors are our own.
    unsafe {
        if let Some(t) = host_ext::<clap_host_timer_support>(host, CLAP_EXT_TIMER_SUPPORT) {
            if timer != u32::MAX {
                t.unregister_timer.map(|f| f(host, timer));
            }
        }
        let [read, write] = [&PIPE[0], &PIPE[1]].map(|fd| fd.swap(-1, Ordering::Relaxed));
        if read >= 0 {
            if let Some(f) = host_ext::<clap_host_posix_fd_support>(host, CLAP_EXT_POSIX_FD_SUPPORT)
            {
                f.unregister_fd.map(|f| f(host, read));
            }
            libc::close(read);
            libc::close(write);
        }
    }
}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    // SAFETY: a live plugin.
    unsafe { stop(host_of(plugin)) };
    PARENT.store(0, Ordering::Relaxed);
}

unsafe extern "C" fn set_scale(_: *const clap_plugin, _: f64) -> bool {
    false
}

unsafe extern "C" fn get_size(_: *const clap_plugin, width: *mut u32, height: *mut u32) -> bool {
    // SAFETY: the host's places for them.
    unsafe {
        *width = WIDTH.load(Ordering::Relaxed);
        *height = HEIGHT.load(Ordering::Relaxed);
    }
    true
}

unsafe extern "C" fn can_resize(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn get_resize_hints(
    _: *const clap_plugin,
    _: *mut clap_gui_resize_hints,
) -> bool {
    false
}

/// Widths come in tens.
unsafe extern "C" fn adjust_size(_: *const clap_plugin, width: *mut u32, _: *mut u32) -> bool {
    // SAFETY: the host's place for it.
    unsafe { *width -= *width % 10 };
    true
}

unsafe extern "C" fn set_size(_: *const clap_plugin, width: u32, height: u32) -> bool {
    WIDTH.store(width, Ordering::Relaxed);
    HEIGHT.store(height, Ordering::Relaxed);
    true
}

unsafe extern "C" fn set_parent(_: *const clap_plugin, window: *const clap_window) -> bool {
    // SAFETY: an X11 window, as asked for.
    let parent = unsafe { (*window).specific.x11 };
    #[allow(clippy::unnecessary_cast)] // `unsigned long` differs between platforms.
    let parent = parent as u64;
    PARENT.store(parent, Ordering::Relaxed);
    parent != GUI_REFUSED_PARENT
}

unsafe extern "C" fn set_transient(_: *const clap_plugin, _: *const clap_window) -> bool {
    false
}

unsafe extern "C" fn suggest_title(_: *const clap_plugin, _: *const std::ffi::c_char) {}

unsafe extern "C" fn show(plugin: *const clap_plugin) -> bool {
    // SAFETY: a live plugin and its host.
    unsafe {
        let host = host_of(plugin);
        let Some(t) = host_ext::<clap_host_timer_support>(host, CLAP_EXT_TIMER_SUPPORT) else {
            return false;
        };
        let mut id = 0;
        let registered = t.register_timer.is_some_and(|f| f(host, 10, &mut id));
        TIMER.store(id, Ordering::Relaxed);
        registered
    }
}

unsafe extern "C" fn hide(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn on_timer(plugin: *const clap_plugin, id: clap_id) {
    if TIMER.load(Ordering::Relaxed) != id {
        return;
    }
    // SAFETY: a live plugin, its host and a new pipe.
    unsafe {
        let host = host_of(plugin);
        stop(host);
        if PARENT.load(Ordering::Relaxed) == GUI_CLOSING_PARENT {
            if let Some(gui) = host_ext::<clap_host_gui>(host, CLAP_EXT_GUI) {
                if let Some(f) = gui.closed {
                    f(host, false);
                }
            }
            return;
        }
        let mut fds = [0; 2];
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return;
        }
        PIPE[0].store(fds[0], Ordering::Relaxed);
        PIPE[1].store(fds[1], Ordering::Relaxed);
        libc::write(fds[1], [1u8].as_ptr().cast(), 1);
        if let Some(f) = host_ext::<clap_host_posix_fd_support>(host, CLAP_EXT_POSIX_FD_SUPPORT) {
            f.register_fd.map(|f| f(host, fds[0], CLAP_POSIX_FD_READ));
        }
    }
}

unsafe extern "C" fn on_fd(plugin: *const clap_plugin, _: i32, _: clap_posix_fd_flags) {
    // SAFETY: a live plugin and its host.
    unsafe {
        let host = host_of(plugin);
        stop(host);
        set_gain(plugin, GUI_GAIN);
        if let Some(gui) = host_ext::<clap_host_gui>(host, CLAP_EXT_GUI) {
            let width = GUI_WIDTH + (PARENT.load(Ordering::Relaxed) % 100) as u32;
            gui.request_resize.map(|f| f(host, width, GUI_SIZE.1));
        }
        if let Some(params) = host_ext::<clap_host_params>(host, CLAP_EXT_PARAMS) {
            if let Some(f) = params.request_flush {
                f(host);
            }
        }
    }
}

pub(crate) static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(is_api_supported),
    get_preferred_api: None,
    create: Some(create),
    destroy: Some(destroy),
    set_scale: Some(set_scale),
    get_size: Some(get_size),
    can_resize: Some(can_resize),
    get_resize_hints: Some(get_resize_hints),
    adjust_size: Some(adjust_size),
    set_size: Some(set_size),
    set_parent: Some(set_parent),
    set_transient: Some(set_transient),
    suggest_title: Some(suggest_title),
    show: Some(show),
    hide: Some(hide),
};
pub(crate) static TIMERS: clap_plugin_timer_support = clap_plugin_timer_support {
    on_timer: Some(on_timer),
};
pub(crate) static FDS: clap_plugin_posix_fd_support =
    clap_plugin_posix_fd_support { on_fd: Some(on_fd) };
