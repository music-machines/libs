//! The VST3 gain plugin's view. It draws nothing, so a test can hand it any
//! number as the parent. Attaching it starts a timer on the frame's run loop,
//! whose tick writes to a pipe the host watches, and that stands for the user
//! turning the gain down to [`GUI_GAIN`] and the view asking to be
//! `GUI_WIDTH + parent % 100` wide.

// The traits' own argument names.
#![allow(non_snake_case)]

use std::cell::{Cell, RefCell};
use std::ffi::{c_void, CStr};

use vst3::Steinberg::Linux::*;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use crate::{GUI_GAIN, GUI_REFUSED_PARENT, GUI_SIZE, GUI_WIDTH};

struct View {
    handler: Option<ComPtr<IComponentHandler>>,
    frame: RefCell<Option<ComPtr<IPlugFrame>>>,
    /// This object, as the host knows it.
    view: Cell<*mut IPlugView>,
    on_timer: Cell<*mut ITimerHandler>,
    on_fd: Cell<*mut IEventHandler>,
    parent: Cell<u64>,
    width: Cell<i32>,
    height: Cell<i32>,
    pipe: Cell<[i32; 2]>,
}

impl Class for View {
    type Interfaces = (IPlugView, ITimerHandler, IEventHandler);
}

pub fn create(handler: Option<ComPtr<IComponentHandler>>) -> *mut IPlugView {
    let view = ComWrapper::new(View {
        handler,
        frame: RefCell::default(),
        view: Cell::new(std::ptr::null_mut()),
        on_timer: Cell::new(std::ptr::null_mut()),
        on_fd: Cell::new(std::ptr::null_mut()),
        parent: Cell::new(0),
        width: Cell::new(GUI_SIZE.0 as i32),
        height: Cell::new(GUI_SIZE.1 as i32),
        pipe: Cell::new([-1; 2]),
    });
    // Borrowed pointers, good for as long as the object is.
    let Some(made) = view.to_com_ptr::<IPlugView>() else {
        return std::ptr::null_mut();
    };
    view.view.set(made.as_ptr());
    if let Some(timer) = view.as_com_ref::<ITimerHandler>() {
        view.on_timer.set(timer.as_ptr());
    }
    if let Some(fd) = view.as_com_ref::<IEventHandler>() {
        view.on_fd.set(fd.as_ptr());
    }
    made.into_raw()
}

impl View {
    fn run_loop(&self) -> Option<ComPtr<IRunLoop>> {
        self.frame.borrow().as_ref()?.cast()
    }

    fn stop(&self) {
        if let Some(run_loop) = self.run_loop() {
            // SAFETY: the host's run loop, and our own handlers.
            unsafe {
                run_loop.unregisterTimer(self.on_timer.get());
                run_loop.unregisterEventHandler(self.on_fd.get());
            }
        }
        for fd in self.pipe.replace([-1; 2]) {
            if fd >= 0 {
                // SAFETY: our own descriptor.
                unsafe { libc::close(fd) };
            }
        }
    }
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, type_: FIDString) -> tresult {
        if CStr::from_ptr(type_) == CStr::from_ptr(kPlatformTypeX11EmbedWindowID) {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn attached(&self, parent: *mut c_void, _: FIDString) -> tresult {
        if parent as usize as u64 == GUI_REFUSED_PARENT {
            return kResultFalse;
        }
        self.parent.set(parent as usize as u64);
        match self.run_loop() {
            Some(run_loop) => run_loop.registerTimer(self.on_timer.get(), 10),
            None => kResultFalse,
        }
    }

    unsafe fn removed(&self) -> tresult {
        self.stop();
        kResultOk
    }

    unsafe fn onWheel(&self, _: f32) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyDown(&self, _: char16, _: int16, _: int16) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyUp(&self, _: char16, _: int16, _: int16) -> tresult {
        kResultFalse
    }

    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        let size = &mut *size;
        (size.left, size.top) = (0, 0);
        (size.right, size.bottom) = (self.width.get(), self.height.get());
        kResultOk
    }

    unsafe fn onSize(&self, newSize: *mut ViewRect) -> tresult {
        let size = &*newSize;
        self.width.set(size.right - size.left);
        self.height.set(size.bottom - size.top);
        kResultOk
    }

    unsafe fn onFocus(&self, _: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        if frame.is_null() {
            self.stop();
        }
        *self.frame.borrow_mut() = ComRef::from_raw(frame).map(|f| f.to_com_ptr());
        kResultOk
    }

    unsafe fn canResize(&self) -> tresult {
        kResultOk
    }

    /// Widths come in tens.
    unsafe fn checkSizeConstraint(&self, rect: *mut ViewRect) -> tresult {
        let rect = &mut *rect;
        rect.right -= (rect.right - rect.left) % 10;
        kResultOk
    }
}

impl ITimerHandlerTrait for View {
    unsafe fn onTimer(&self) {
        let Some(run_loop) = self.run_loop() else {
            return;
        };
        run_loop.unregisterTimer(self.on_timer.get());
        let mut pipe = [-1; 2];
        if libc::pipe(pipe.as_mut_ptr()) != 0 {
            return;
        }
        self.pipe.set(pipe);
        libc::write(pipe[1], [1u8].as_ptr().cast(), 1);
        run_loop.registerEventHandler(self.on_fd.get(), pipe[0]);
    }
}

impl IEventHandlerTrait for View {
    unsafe fn onFDIsSet(&self, _: FileDescriptor) {
        self.stop();
        if let Some(handler) = &self.handler {
            // The gain's range is twice its normalised one.
            handler.beginEdit(0);
            handler.performEdit(0, GUI_GAIN / 2.0);
            handler.endEdit(0);
        }
        let Some(frame) = self.frame.borrow().clone() else {
            return;
        };
        let mut rect = ViewRect {
            left: 0,
            top: 0,
            right: (GUI_WIDTH as u64 + self.parent.get() % 100) as i32,
            bottom: self.height.get(),
        };
        frame.resizeView(self.view.get(), &mut rect);
    }
}
