//! A VST3 plugin's view, embedded in an X11 window, and the run loop Linux
//! plugins ask of their host, both on the host object and on the view's frame.

// The traits' own argument names.
#![allow(non_snake_case)]
// The generated constants' integer types differ between platforms.
#![allow(clippy::unnecessary_cast)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use vst3::Steinberg::Linux::*;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use super::runloop::{Due, RunLoop};
use crate::types::GuiSize;

/// Handlers are keyed by their address.
static RUN_LOOP: RunLoop<usize> = RunLoop::new();
static TIMERS: Mutex<Vec<Registered<ITimerHandler>>> = Mutex::new(Vec::new());
static FDS: Mutex<Vec<Registered<IEventHandler>>> = Mutex::new(Vec::new());
/// The size a view last asked its frame for, `width << 32 | height`; 0 for none.
static RESIZE: AtomicU64 = AtomicU64::new(0);

struct Registered<I: vst3::Interface>(ComPtr<I>);

// SAFETY: plugins register and are called on the main thread alone; the lock
// is only there because statics need one.
unsafe impl<I: vst3::Interface> Send for Registered<I> {}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keep `handler` for as long as it is registered.
unsafe fn keep<I: vst3::Interface>(
    list: &Mutex<Vec<Registered<I>>>,
    handler: *mut I,
) -> Option<usize> {
    // SAFETY: the plugin's handler, which we take a reference to.
    let handler_ref = unsafe { ComRef::from_raw(handler) }?;
    lock(list).push(Registered(handler_ref.to_com_ptr()));
    Some(handler as usize)
}

fn forget<I: vst3::Interface>(list: &Mutex<Vec<Registered<I>>>, handler: *mut I) {
    // Released outside the lock: the last release runs plugin code.
    let gone: Vec<_> = {
        let mut list = lock(list);
        let (gone, kept) = std::mem::take(&mut *list)
            .into_iter()
            .partition(|r| r.0.as_ptr() == handler);
        *list = kept;
        gone
    };
    drop(gone);
}

fn find<I: vst3::Interface>(list: &Mutex<Vec<Registered<I>>>, key: usize) -> Option<ComPtr<I>> {
    lock(list)
        .iter()
        .find(|r| r.0.as_ptr() as usize == key)
        .map(|r| r.0.clone())
}

/// The methods of `IRunLoop`, which two objects offer.
pub(super) mod run_loop {
    use super::*;

    pub unsafe fn register_event_handler(
        handler: *mut IEventHandler,
        fd: FileDescriptor,
    ) -> tresult {
        // SAFETY: the plugin's handler.
        match unsafe { keep(&FDS, handler) } {
            Some(key) if RUN_LOOP.add_fd(key, fd, libc::POLLIN) => kResultOk,
            _ => kResultFalse,
        }
    }

    pub unsafe fn unregister_event_handler(handler: *mut IEventHandler) -> tresult {
        RUN_LOOP.remove_fds(|&key, _| key == handler as usize);
        forget(&FDS, handler);
        kResultOk
    }

    pub unsafe fn register_timer(handler: *mut ITimerHandler, ms: TimerInterval) -> tresult {
        // SAFETY: the plugin's handler.
        match unsafe { keep(&TIMERS, handler) } {
            Some(key) if RUN_LOOP.add_timer(key, Duration::from_millis(ms as u64)) => kResultOk,
            _ => kResultFalse,
        }
    }

    pub unsafe fn unregister_timer(handler: *mut ITimerHandler) -> tresult {
        RUN_LOOP.remove_timers(|&key| key == handler as usize);
        forget(&TIMERS, handler);
        kResultOk
    }
}

/// Call the handlers that are due.
pub(super) fn idle() {
    for due in RUN_LOOP.due() {
        match due {
            // Looked up each time: one handler may remove the next.
            Due::Timer(key) => {
                if let Some(handler) = find(&TIMERS, key) {
                    // SAFETY: registered, on the main thread.
                    unsafe { handler.onTimer() };
                }
            }
            Due::Fd(key, fd, _) => {
                if let Some(handler) = find(&FDS, key) {
                    // SAFETY: as above.
                    unsafe { handler.onFDIsSet(fd) };
                }
            }
        }
    }
}

/// What a view is put in: it takes the view's requests to be resized.
struct Frame;

impl Class for Frame {
    type Interfaces = (IPlugFrame, IRunLoop);
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, newSize: *mut ViewRect) -> tresult {
        // SAFETY: the view asking, and the size it wants.
        let (Some(view), Some(rect)) = (unsafe { ComRef::from_raw(view) }, unsafe {
            newSize.as_mut()
        }) else {
            return kInvalidArgument;
        };
        let size = size_of(rect, false);
        RESIZE.store(
            u64::from(size.width) << 32 | u64::from(size.height),
            Ordering::Release,
        );
        // The window follows when the engine next asks; the view draws at its
        // new size at once.
        // SAFETY: a live view on the main thread.
        unsafe { view.onSize(rect) };
        kResultOk
    }
}

impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(
        &self,
        handler: *mut IEventHandler,
        fd: FileDescriptor,
    ) -> tresult {
        // SAFETY: passed on.
        unsafe { run_loop::register_event_handler(handler, fd) }
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        // SAFETY: passed on.
        unsafe { run_loop::unregister_event_handler(handler) }
    }

    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, ms: TimerInterval) -> tresult {
        // SAFETY: passed on.
        unsafe { run_loop::register_timer(handler, ms) }
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        // SAFETY: passed on.
        unsafe { run_loop::unregister_timer(handler) }
    }
}

fn size_of(rect: &ViewRect, resizable: bool) -> GuiSize {
    GuiSize {
        width: rect.right.saturating_sub(rect.left).max(0) as u32,
        height: rect.bottom.saturating_sub(rect.top).max(0) as u32,
        resizable,
    }
}

/// The size a view has asked for since the last call.
pub(super) fn take_resize() -> Option<GuiSize> {
    let size = RESIZE.swap(0, Ordering::AcqRel);
    (size != 0).then_some(GuiSize {
        width: (size >> 32) as u32,
        height: size as u32,
        resizable: false,
    })
}

/// An open view. Dropping it takes it out of its window.
pub(super) struct View {
    view: ComPtr<IPlugView>,
    frame: ComWrapper<Frame>,
    attached: bool,
}

// SAFETY: used on the main thread alone.
unsafe impl Send for View {}

impl View {
    pub fn open(controller: &ComPtr<IEditController>, parent: u64) -> Result<(Self, GuiSize)> {
        // SAFETY: main-thread calls on a live controller.
        let view = unsafe { ComPtr::from_raw(controller.createView(ViewType::kEditor)) }
            .context("this plugin has no window")?;
        let x11 = kPlatformTypeX11EmbedWindowID;
        // SAFETY: calls on a new view, in the order VST3 gives.
        unsafe {
            if view.isPlatformTypeSupported(x11) != kResultOk {
                bail!("this plugin's window cannot be embedded");
            }
            let mut made = Self {
                view,
                frame: ComWrapper::new(Frame),
                attached: false,
            };
            RESIZE.store(0, Ordering::Release);
            if let Some(frame) = made.frame.as_com_ref::<IPlugFrame>() {
                made.view.setFrame(frame.as_ptr());
            }
            if made.view.attached(parent as usize as *mut c_void, x11) != kResultOk {
                bail!("the plugin could not embed its window");
            }
            made.attached = true;
            let size = made.size()?;
            Ok((made, size))
        }
    }

    pub fn size(&self) -> Result<GuiSize> {
        // SAFETY: a live view and a rectangle it may fill.
        unsafe {
            let mut rect: ViewRect = std::mem::zeroed();
            if self.view.getSize(&mut rect) != kResultOk {
                bail!("the plugin does not say how large its window is");
            }
            Ok(size_of(&rect, self.view.canResize() == kResultOk))
        }
    }

    pub fn resize(&self, width: u32, height: u32) -> Result<GuiSize> {
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: width.min(i32::MAX as u32) as i32,
            bottom: height.min(i32::MAX as u32) as i32,
        };
        // SAFETY: main-thread calls on an attached view.
        unsafe {
            if self.view.canResize() != kResultOk {
                bail!("this plugin's window cannot be resized");
            }
            self.view.checkSizeConstraint(&mut rect);
            if self.view.onSize(&mut rect) != kResultOk {
                bail!("the plugin refused that size");
            }
        }
        self.size()
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: undoing `open`, on the main thread.
        unsafe {
            if self.attached {
                self.view.removed();
            }
            self.view.setFrame(std::ptr::null_mut());
        }
    }
}
