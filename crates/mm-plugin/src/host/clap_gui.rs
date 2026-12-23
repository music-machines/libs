//! A CLAP plugin's window, embedded in an X11 window, and the host extensions
//! it asks for while it is there.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{bail, Result};
use clap_sys::ext::gui::{
    clap_host_gui, clap_plugin_gui, clap_window, clap_window_handle, CLAP_WINDOW_API_X11,
};
use clap_sys::ext::posix_fd_support::{
    clap_host_posix_fd_support, clap_plugin_posix_fd_support, clap_posix_fd_flags,
    CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE,
};
use clap_sys::ext::timer_support::{clap_host_timer_support, clap_plugin_timer_support};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;

use super::backend::GuiEvents;
use super::runloop::{Due, RunLoop};
use crate::types::GuiSize;

/// A plugin's timers are keyed by the id given, its descriptors by nothing.
static RUN_LOOP: RunLoop<clap_id> = RunLoop::new();
static NEXT_TIMER: AtomicU32 = AtomicU32::new(0);
/// The size last asked for, `width << 32 | height`; 0 for none.
static RESIZE: AtomicU64 = AtomicU64::new(0);
static CLOSED: AtomicBool = AtomicBool::new(false);
static FLUSH: AtomicBool = AtomicBool::new(false);

/// The host's `clap.params` `request_flush`.
pub(super) unsafe extern "C" fn request_flush(_: *const clap_host) {
    FLUSH.store(true, Ordering::Release);
}

unsafe extern "C" fn resize_hints_changed(_: *const clap_host) {}

unsafe extern "C" fn request_resize(_: *const clap_host, width: u32, height: u32) -> bool {
    RESIZE.store(
        u64::from(width) << 32 | u64::from(height),
        Ordering::Release,
    );
    true
}

/// The engine's window is already on screen, and only the user takes it down.
unsafe extern "C" fn no(_: *const clap_host) -> bool {
    false
}

unsafe extern "C" fn closed(_: *const clap_host, _destroyed: bool) {
    CLOSED.store(true, Ordering::Release);
}

pub(super) static HOST_GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(resize_hints_changed),
    request_resize: Some(request_resize),
    request_show: Some(no),
    request_hide: Some(no),
    closed: Some(closed),
};

unsafe extern "C" fn register_timer(_: *const clap_host, ms: u32, id: *mut clap_id) -> bool {
    if id.is_null() {
        return false;
    }
    let new = NEXT_TIMER.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the plugin's place for the id.
    unsafe { *id = new };
    RUN_LOOP.add_timer(new, Duration::from_millis(ms.into()))
}

unsafe extern "C" fn unregister_timer(_: *const clap_host, id: clap_id) -> bool {
    RUN_LOOP.remove_timers(|k| *k == id)
}

pub(super) static HOST_TIMERS: clap_host_timer_support = clap_host_timer_support {
    register_timer: Some(register_timer),
    unregister_timer: Some(unregister_timer),
};

fn poll_events(flags: clap_posix_fd_flags) -> i16 {
    let mut events = 0;
    if flags & CLAP_POSIX_FD_READ != 0 {
        events |= libc::POLLIN;
    }
    if flags & CLAP_POSIX_FD_WRITE != 0 {
        events |= libc::POLLOUT;
    }
    events
}

unsafe extern "C" fn register_fd(_: *const clap_host, fd: i32, flags: clap_posix_fd_flags) -> bool {
    RUN_LOOP.add_fd(0, fd, poll_events(flags))
}

unsafe extern "C" fn unregister_fd(_: *const clap_host, fd: i32) -> bool {
    RUN_LOOP.remove_fds(|_, f| f == fd)
}

pub(super) static HOST_FDS: clap_host_posix_fd_support = clap_host_posix_fd_support {
    register_fd: Some(register_fd),
    modify_fd: Some(register_fd),
    unregister_fd: Some(unregister_fd),
};

/// The plugin's side of the window: null where it lacks one.
#[derive(Clone, Copy)]
pub(super) struct Window {
    pub plugin: *const clap_plugin,
    pub gui: *const clap_plugin_gui,
    pub timers: *const clap_plugin_timer_support,
    pub fds: *const clap_plugin_posix_fd_support,
}

impl Window {
    fn gui(&self) -> Result<&clap_plugin_gui> {
        // SAFETY: null or the plugin's extension, alive as long as it is.
        match unsafe { self.gui.as_ref() } {
            Some(gui) => Ok(gui),
            None => bail!("this plugin has no window"),
        }
    }

    /// Whether it can be put inside an X11 window.
    pub fn embeds(&self) -> bool {
        let Ok(gui) = self.gui() else {
            return false;
        };
        gui.is_api_supported.is_some_and(|f| {
            // SAFETY: a main-thread call on a live plugin.
            unsafe { f(self.plugin, CLAP_WINDOW_API_X11.as_ptr(), false) }
        })
    }

    fn size(&self) -> Result<GuiSize> {
        let gui = self.gui()?;
        let (mut width, mut height) = (0, 0);
        // SAFETY: main-thread calls on a created window.
        unsafe {
            let got = gui
                .get_size
                .is_some_and(|f| f(self.plugin, &mut width, &mut height));
            if !got {
                bail!("the plugin does not say how large its window is");
            }
            let resizable = gui.can_resize.is_some_and(|f| f(self.plugin));
            Ok(GuiSize {
                width,
                height,
                resizable,
            })
        }
    }

    pub fn open(&self, parent: u64) -> Result<GuiSize> {
        if !self.embeds() {
            bail!("this plugin has no window that can be embedded");
        }
        let gui = self.gui()?;
        RESIZE.store(0, Ordering::Release);
        CLOSED.store(false, Ordering::Release);
        let api = CLAP_WINDOW_API_X11.as_ptr();
        // SAFETY: main-thread calls in the order CLAP gives.
        unsafe {
            if !gui.create.is_some_and(|f| f(self.plugin, api, false)) {
                bail!("the plugin could not create its window");
            }
            let window = clap_window {
                api,
                specific: clap_window_handle { x11: parent as _ },
            };
            let size = self.size().and_then(|size| {
                if !gui.set_parent.is_some_and(|f| f(self.plugin, &window)) {
                    bail!("the plugin could not embed its window");
                }
                if let Some(show) = gui.show {
                    // Some embedded windows answer false, having nothing to do.
                    show(self.plugin);
                }
                Ok(size)
            });
            if size.is_err() {
                self.close();
            }
            size
        }
    }

    pub fn resize(&self, mut width: u32, mut height: u32) -> Result<GuiSize> {
        let gui = self.gui()?;
        // SAFETY: main-thread calls on a created window.
        unsafe {
            if !gui.can_resize.is_some_and(|f| f(self.plugin)) {
                bail!("this plugin's window cannot be resized");
            }
            if let Some(adjust) = gui.adjust_size {
                adjust(self.plugin, &mut width, &mut height);
            }
            if !gui.set_size.is_some_and(|f| f(self.plugin, width, height)) {
                bail!("the plugin refused that size");
            }
        }
        self.size()
    }

    pub fn close(&self) {
        let Ok(gui) = self.gui() else {
            return;
        };
        // SAFETY: main-thread calls on a created window.
        unsafe {
            if let Some(hide) = gui.hide {
                hide(self.plugin);
            }
            if let Some(destroy) = gui.destroy {
                destroy(self.plugin);
            }
        }
    }

    /// Call the plugin's timers and descriptor callbacks that are due.
    pub fn idle(&self) {
        for due in RUN_LOOP.due() {
            // SAFETY: null or the plugin's extensions, on the main thread.
            unsafe {
                match due {
                    Due::Timer(id) => {
                        if let Some(f) = self.timers.as_ref().and_then(|t| t.on_timer) {
                            f(self.plugin, id);
                        }
                    }
                    Due::Fd(_, fd, revents) => {
                        let mut flags = 0;
                        if revents & libc::POLLIN != 0 {
                            flags |= CLAP_POSIX_FD_READ;
                        }
                        if revents & libc::POLLOUT != 0 {
                            flags |= CLAP_POSIX_FD_WRITE;
                        }
                        if revents & (libc::POLLERR | libc::POLLHUP) != 0 {
                            flags |= CLAP_POSIX_FD_ERROR;
                        }
                        if let Some(f) = self.fds.as_ref().and_then(|t| t.on_fd) {
                            f(self.plugin, fd, flags);
                        }
                    }
                }
            }
        }
    }

    pub fn events() -> GuiEvents {
        let resize = RESIZE.swap(0, Ordering::AcqRel);
        GuiEvents {
            resize: (resize != 0).then_some(GuiSize {
                width: (resize >> 32) as u32,
                height: resize as u32,
                resizable: false,
            }),
            closed: CLOSED.swap(false, Ordering::AcqRel),
            params: Vec::new(),
            flush: FLUSH.swap(false, Ordering::AcqRel),
        }
    }
}
