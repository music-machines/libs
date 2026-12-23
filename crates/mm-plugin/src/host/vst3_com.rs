//! The objects a VST3 plugin asks its host for: itself, messages between a
//! plugin's processor and controller, state streams, and the lists that carry
//! parameter changes and notes into a block.

// The traits' own argument names.
#![allow(non_snake_case)]
// The generated constants' integer types differ between platforms.
#![allow(clippy::unnecessary_cast)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use vst3::Steinberg::Linux::*;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper, Interface};

use super::vst3_gui::run_loop;

/// Largest state a plugin may write.
const MAX_STREAM: usize = 128 << 20;

pub(super) fn write_string128(text: &str, out: &mut String128) {
    let mut len = 0;
    for (to, from) in out.iter_mut().zip(text.encode_utf16().take(127)) {
        *to = from;
        len += 1;
    }
    out[len] = 0;
}

pub(super) fn read_string128(text: &String128) -> String {
    let len = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..len])
}

/// Whether an interface id a plugin passed is `I`'s.
fn is<I: Interface>(iid: &TUID) -> bool {
    iid.map(|c| c as u8) == I::IID
}

/// The host itself: its name, the messages plugins send between their parts,
/// and the run loop Linux plugins borrow for their main-thread work.
pub(super) struct Host;

impl Class for Host {
    type Interfaces = (IHostApplication, IRunLoop);
}

impl IRunLoopTrait for Host {
    unsafe fn registerEventHandler(
        &self,
        handler: *mut IEventHandler,
        fd: FileDescriptor,
    ) -> tresult {
        run_loop::register_event_handler(handler, fd)
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        run_loop::unregister_event_handler(handler)
    }

    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, ms: TimerInterval) -> tresult {
        run_loop::register_timer(handler, ms)
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        run_loop::unregister_timer(handler)
    }
}

impl IHostApplicationTrait for Host {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        write_string128("music-machines", &mut *name);
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        cid: *mut TUID,
        _iid: *mut TUID,
        obj: *mut *mut c_void,
    ) -> tresult {
        if cid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        let made = if is::<IMessage>(&*cid) {
            ComWrapper::new(Message::default())
                .to_com_ptr::<IMessage>()
                .map(|p| p.into_raw().cast::<c_void>())
        } else if is::<IAttributeList>(&*cid) {
            ComWrapper::new(Attributes::default())
                .to_com_ptr::<IAttributeList>()
                .map(|p| p.into_raw().cast::<c_void>())
        } else {
            None
        };
        *obj = made.unwrap_or(std::ptr::null_mut());
        if (*obj).is_null() {
            kNoInterface
        } else {
            kResultOk
        }
    }
}

enum Value {
    Int(i64),
    Float(f64),
    String(Vec<u16>),
    Binary(Vec<u8>),
}

#[derive(Default)]
pub(super) struct Attributes {
    values: RefCell<HashMap<CString, Value>>,
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl Attributes {
    unsafe fn set(&self, id: *const c_char, value: Value) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        let id = CStr::from_ptr(id).to_owned();
        self.values.borrow_mut().insert(id, value);
        kResultOk
    }

    unsafe fn with(&self, id: *const c_char, f: impl FnOnce(&Value) -> bool) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        match self.values.borrow().get(CStr::from_ptr(id)) {
            Some(value) if f(value) => kResultOk,
            _ => kResultFalse,
        }
    }
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: IAttributeList_::AttrID, value: int64) -> tresult {
        self.set(id, Value::Int(value))
    }

    unsafe fn getInt(&self, id: IAttributeList_::AttrID, value: *mut int64) -> tresult {
        self.with(id, |v| match v {
            Value::Int(v) if !value.is_null() => {
                *value = *v;
                true
            }
            _ => false,
        })
    }

    unsafe fn setFloat(&self, id: IAttributeList_::AttrID, value: f64) -> tresult {
        self.set(id, Value::Float(value))
    }

    unsafe fn getFloat(&self, id: IAttributeList_::AttrID, value: *mut f64) -> tresult {
        self.with(id, |v| match v {
            Value::Float(v) if !value.is_null() => {
                *value = *v;
                true
            }
            _ => false,
        })
    }

    unsafe fn setString(&self, id: IAttributeList_::AttrID, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let mut text = Vec::new();
        let mut at = string;
        while *at != 0 && text.len() < 1 << 20 {
            text.push(*at);
            at = at.add(1);
        }
        text.push(0);
        self.set(id, Value::String(text))
    }

    unsafe fn getString(
        &self,
        id: IAttributeList_::AttrID,
        string: *mut TChar,
        sizeInBytes: uint32,
    ) -> tresult {
        let room = sizeInBytes as usize / 2;
        self.with(id, |v| match v {
            Value::String(v) if !string.is_null() && room > 0 => {
                let n = v.len().min(room);
                std::ptr::copy_nonoverlapping(v.as_ptr(), string, n);
                *string.add(n - 1) = 0;
                true
            }
            _ => false,
        })
    }

    unsafe fn setBinary(
        &self,
        id: IAttributeList_::AttrID,
        data: *const c_void,
        sizeInBytes: uint32,
    ) -> tresult {
        let n = sizeInBytes as usize;
        if (data.is_null() && n > 0) || n > MAX_STREAM {
            return kInvalidArgument;
        }
        let bytes = if n == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(data.cast::<u8>(), n).to_vec()
        };
        self.set(id, Value::Binary(bytes))
    }

    unsafe fn getBinary(
        &self,
        id: IAttributeList_::AttrID,
        data: *mut *const c_void,
        sizeInBytes: *mut uint32,
    ) -> tresult {
        self.with(id, |v| match v {
            // The bytes stay until the attribute is set again, as the list
            // promises.
            Value::Binary(v) if !data.is_null() && !sizeInBytes.is_null() => {
                *data = v.as_ptr().cast();
                *sizeInBytes = v.len() as u32;
                true
            }
            _ => false,
        })
    }
}

pub(super) struct Message {
    id: RefCell<CString>,
    attributes: ComPtr<IAttributeList>,
}

impl Default for Message {
    fn default() -> Self {
        let attributes = ComWrapper::new(Attributes::default())
            .to_com_ptr::<IAttributeList>()
            .expect("an attribute list is an attribute list");
        Self {
            id: RefCell::default(),
            attributes,
        }
    }
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        self.id.borrow().as_ptr()
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        if !id.is_null() {
            *self.id.borrow_mut() = CStr::from_ptr(id).to_owned();
        }
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        // Borrowed: the message keeps its own reference.
        self.attributes.as_ptr()
    }
}

/// A state being written or read back.
#[derive(Default)]
pub(super) struct Stream {
    pub data: RefCell<Vec<u8>>,
    at: Cell<usize>,
}

impl Stream {
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            data: RefCell::new(data),
            at: Cell::new(0),
        }
    }

    pub fn rewind(&self) {
        self.at.set(0);
    }
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, numBytes: int32, read: *mut int32) -> tresult {
        if buffer.is_null() || numBytes < 0 {
            return kInvalidArgument;
        }
        let data = self.data.borrow();
        let at = self.at.get().min(data.len());
        let n = (numBytes as usize).min(data.len() - at);
        std::ptr::copy_nonoverlapping(data[at..].as_ptr(), buffer.cast::<u8>(), n);
        self.at.set(at + n);
        if !read.is_null() {
            *read = n as int32;
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, numBytes: int32, written: *mut int32) -> tresult {
        if buffer.is_null() || numBytes < 0 {
            return kInvalidArgument;
        }
        let (at, n) = (self.at.get(), numBytes as usize);
        if at.saturating_add(n) > MAX_STREAM {
            return kResultFalse;
        }
        let mut data = self.data.borrow_mut();
        if data.len() < at + n {
            data.resize(at + n, 0);
        }
        std::ptr::copy_nonoverlapping(buffer.cast::<u8>(), data[at..].as_mut_ptr(), n);
        self.at.set(at + n);
        if !written.is_null() {
            *written = numBytes;
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        // From the start, from here, from the end.
        let from = match mode {
            0 => 0,
            1 => self.at.get() as i64,
            2 => self.data.borrow().len() as i64,
            _ => return kInvalidArgument,
        };
        match from.checked_add(pos) {
            Some(to) if (0..=MAX_STREAM as i64).contains(&to) => {
                self.at.set(to as usize);
                if !result.is_null() {
                    *result = to;
                }
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        *pos = self.at.get() as i64;
        kResultOk
    }
}

/// One parameter's changes within a block, in frame order.
#[derive(Default)]
pub(super) struct Queue {
    id: Cell<ParamID>,
    pub points: RefCell<Vec<(int32, ParamValue)>>,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.get()
    }

    unsafe fn getPointCount(&self) -> int32 {
        self.points.borrow().len() as int32
    }

    unsafe fn getPoint(
        &self,
        index: int32,
        sampleOffset: *mut int32,
        value: *mut ParamValue,
    ) -> tresult {
        let points = self.points.borrow();
        let Some(&(offset, v)) = usize::try_from(index).ok().and_then(|i| points.get(i)) else {
            return kInvalidArgument;
        };
        if sampleOffset.is_null() || value.is_null() {
            return kInvalidArgument;
        }
        *sampleOffset = offset;
        *value = v;
        kResultOk
    }

    unsafe fn addPoint(
        &self,
        sampleOffset: int32,
        value: ParamValue,
        index: *mut int32,
    ) -> tresult {
        let mut points = self.points.borrow_mut();
        let at = points.partition_point(|p| p.0 <= sampleOffset);
        points.insert(at, (sampleOffset, value));
        if !index.is_null() {
            *index = at as int32;
        }
        kResultOk
    }
}

/// The parameter changes of a block, into the plugin or out of it. Its queues
/// are kept from block to block.
#[derive(Default)]
pub(super) struct Changes {
    queues: RefCell<Vec<(ComWrapper<Queue>, ComPtr<IParamValueQueue>)>>,
    used: Cell<usize>,
}

impl Changes {
    pub fn clear(&self) {
        self.used.set(0);
    }

    /// The index of the queue for `id`, made if need be.
    fn queue(&self, id: ParamID) -> usize {
        let mut queues = self.queues.borrow_mut();
        let used = self.used.get();
        if let Some(at) = queues[..used].iter().position(|q| q.0.id.get() == id) {
            return at;
        }
        if used == queues.len() {
            let queue = ComWrapper::new(Queue::default());
            let pointer = queue
                .to_com_ptr::<IParamValueQueue>()
                .expect("a queue is a queue");
            queues.push((queue, pointer));
        }
        queues[used].0.id.set(id);
        queues[used].0.points.borrow_mut().clear();
        self.used.set(used + 1);
        used
    }

    pub fn add(&self, id: ParamID, offset: int32, value: ParamValue) {
        let at = self.queue(id);
        let queues = self.queues.borrow();
        let mut points = queues[at].0.points.borrow_mut();
        let after = points.partition_point(|p| p.0 <= offset);
        points.insert(after, (offset, value));
    }

    /// The last value of every parameter that changed.
    pub fn last_values(&self, mut f: impl FnMut(ParamID, ParamValue)) {
        for (queue, _) in &self.queues.borrow()[..self.used.get()] {
            if let Some(&(_, value)) = queue.points.borrow().last() {
                f(queue.id.get(), value);
            }
        }
    }
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.used.get() as int32
    }

    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        match usize::try_from(index) {
            Ok(i) if i < self.used.get() => self.queues.borrow()[i].1.as_ptr(),
            _ => std::ptr::null_mut(),
        }
    }

    unsafe fn addParameterData(
        &self,
        id: *const ParamID,
        index: *mut int32,
    ) -> *mut IParamValueQueue {
        if id.is_null() || self.used.get() >= 1 << 16 {
            return std::ptr::null_mut();
        }
        let at = self.queue(*id);
        if !index.is_null() {
            *index = at as int32;
        }
        self.queues.borrow()[at].1.as_ptr()
    }
}

/// The notes and other events of a block.
#[derive(Default)]
pub(super) struct Events {
    pub list: RefCell<Vec<Event>>,
}

impl Class for Events {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> int32 {
        self.list.borrow().len() as int32
    }

    unsafe fn getEvent(&self, index: int32, e: *mut Event) -> tresult {
        let list = self.list.borrow();
        match usize::try_from(index).ok().and_then(|i| list.get(i)) {
            Some(event) if !e.is_null() => {
                *e = *event;
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addEvent(&self, e: *mut Event) -> tresult {
        let mut list = self.list.borrow_mut();
        if e.is_null() || list.len() >= 1 << 16 {
            return kResultFalse;
        }
        list.push(*e);
        kResultOk
    }
}

/// What the plugin's controller tells the host.
#[derive(Default)]
pub(super) struct Handler {
    /// Flags of `restartComponent` not yet acted on.
    pub restart: AtomicI32,
    /// Normalised values the plugin's window has set, not yet passed on.
    edits: Mutex<Vec<(ParamID, ParamValue)>>,
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl Handler {
    /// Take those of `flags` that are waiting.
    pub fn take(&self, flags: i32) -> bool {
        self.restart.fetch_and(!flags, Ordering::AcqRel) & flags != 0
    }

    fn edits(&self) -> std::sync::MutexGuard<'_, Vec<(ParamID, ParamValue)>> {
        self.edits.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn take_edits(&self) -> Vec<(ParamID, ParamValue)> {
        std::mem::take(&mut *self.edits())
    }
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        // Only the latest of each parameter matters.
        let mut edits = self.edits();
        match edits.iter_mut().find(|e| e.0 == id) {
            Some(edit) => edit.1 = value,
            None => edits.push((id, value)),
        }
        kResultOk
    }

    unsafe fn endEdit(&self, _: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        self.restart.fetch_or(flags, Ordering::AcqRel);
        kResultOk
    }
}
