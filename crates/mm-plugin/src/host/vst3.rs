//! VST3: loading a bundle's module and the two halves of a plugin, the
//! processor (`IComponent`) and the controller (`IEditController`).
//!
//! VST3 parameters are normalised to `0..=1`. A continuous one is offered to the
//! engine as that; a stepped one as the number of its step, `0..=stepCount`.

// The generated constants' integer types differ between platforms.
#![allow(clippy::unnecessary_cast)]

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{anyhow, bail, Context, Result};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper, Interface};

use crate::types::{GuiSize, OutputPort, ParamInfo, PluginDescriptor, PluginInfo, MAX_AUX_OUTPUTS};

use super::backend::{GuiEvents, Instance, Processor};
use super::vst3_audio::Vst3Processor;
use super::vst3_com::{read_string128, Handler, Host, Stream};
use super::vst3_gui::{self, View};

/// Multi-output samplers and mixers have dozens of buses.
const MAX_BUSES: i32 = 128;
const MAX_CHANNELS: u32 = 32;
const MAX_PARAMS: i32 = 20_000;
/// Start of a saved state: the processor's part, then the controller's.
const STATE_MAGIC: &[u8; 4] = b"VST3";

const AUDIO: MediaType = MediaTypes_::kAudio as MediaType;
const EVENT: MediaType = MediaTypes_::kEvent as MediaType;
const INPUT: BusDirection = BusDirections_::kInput as BusDirection;
const OUTPUT: BusDirection = BusDirections_::kOutput as BusDirection;
const STEREO: SpeakerArrangement = 0b11;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A NUL-terminated (or full) array of bytes as text.
fn text(array: &[c_char]) -> String {
    let bytes: Vec<u8> = array
        .iter()
        .map(|&c| c as u8)
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn wide(array: &[u16]) -> String {
    let len = array.iter().position(|&c| c == 0).unwrap_or(array.len());
    String::from_utf16_lossy(&array[..len])
}

/// The folder of a bundle that holds code for this machine.
fn binary_dir(bundle: &Path) -> PathBuf {
    bundle
        .join("Contents")
        .join(format!("{}-linux", std::env::consts::ARCH))
}

/// The library of a bundle: the one named after it, or the only one there.
fn library_path(bundle: &Path) -> Result<PathBuf> {
    let dir = binary_dir(bundle);
    let named = bundle
        .file_stem()
        .map(|stem| dir.join(stem).with_extension("so"));
    if let Some(named) = named.as_ref().filter(|p| p.is_file()) {
        return Ok(named.clone());
    }
    // `with_extension` cuts a name such as `Reverb 1.2` short.
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("{} holds no code for this machine", bundle.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "so"))
        .collect();
    found.sort();
    found
        .into_iter()
        .next()
        .with_context(|| format!("no library in {}", dir.display()))
}

/// A loaded module. It is never unloaded: the process exits instead.
pub(crate) struct Module {
    factory: ComPtr<IPluginFactory>,
    host: ComWrapper<Host>,
}

/// One class of a module that is a plugin.
struct ClassInfo {
    cid: TUID,
    descriptor: PluginDescriptor,
}

/// A class id as hosts write it.
fn class_id(cid: &TUID) -> String {
    cid.iter().map(|&b| format!("{:02X}", b as u8)).collect()
}

impl Module {
    pub fn open(bundle: &Path) -> Result<Self> {
        let path = library_path(bundle)?;
        // SAFETY: loading a plugin runs its code. That is this process's job, and
        // why it is a process of its own.
        let library = unsafe { libloading::os::unix::Library::new(&path) }
            .with_context(|| format!("loading {}", path.display()))?;
        type Entry = unsafe extern "system" fn(*mut c_void) -> bool;
        type Factory = unsafe extern "system" fn() -> *mut IPluginFactory;
        // SAFETY: the symbols have these types by the VST3 ABI.
        let entry = unsafe { library.get::<Entry>(b"ModuleEntry\0").ok().map(|s| *s) };
        // SAFETY: as above.
        let factory = unsafe { library.get::<Factory>(b"GetPluginFactory\0").map(|s| *s) }
            .context("not a VST3 plugin: no GetPluginFactory")?;
        // Keeps the code mapped for the life of the process.
        let handle = library.into_raw();
        if let Some(entry) = entry {
            // SAFETY: called once, with the library's handle.
            if !unsafe { entry(handle) } {
                bail!("the plugin module failed to initialise");
            }
        }
        // SAFETY: an initialised module hands out a factory we own.
        let factory = unsafe { ComPtr::from_raw(factory()) }.context("no plugin factory")?;
        let host = ComWrapper::new(Host);
        if let Some(third) = factory.cast::<IPluginFactory3>() {
            // SAFETY: the host outlives the factory's use of it.
            unsafe { third.setHostContext(context(&host)) };
        }
        Ok(Self { factory, host })
    }

    /// The module's audio plugins.
    fn classes(&self) -> Vec<ClassInfo> {
        let second = self.factory.cast::<IPluginFactory2>();
        let third = self.factory.cast::<IPluginFactory3>();
        // SAFETY: calls on a live factory, with records it may fill.
        unsafe {
            let mut common: PFactoryInfo = std::mem::zeroed();
            let vendor = if self.factory.getFactoryInfo(&mut common) == kResultOk {
                text(&common.vendor)
            } else {
                String::new()
            };
            let count = self.factory.countClasses().clamp(0, 1024);
            (0..count)
                .filter_map(|index| {
                    let mut plain: PClassInfo = std::mem::zeroed();
                    if self.factory.getClassInfo(index, &mut plain) != kResultOk
                        || text(&plain.category) != "Audio Module Class"
                    {
                        return None;
                    }
                    let mut name = text(&plain.name);
                    let (mut own, mut version, mut kinds) = (String::new(), String::new(), vec![]);
                    let split = |s: String| -> Vec<String> {
                        s.split('|')
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    };
                    let mut unicode: PClassInfoW = std::mem::zeroed();
                    let mut ascii: PClassInfo2 = std::mem::zeroed();
                    if third
                        .as_ref()
                        .is_some_and(|f| f.getClassInfoUnicode(index, &mut unicode) == kResultOk)
                    {
                        name = wide(&unicode.name);
                        own = wide(&unicode.vendor);
                        version = wide(&unicode.version);
                        kinds = split(text(&unicode.subCategories));
                    } else if second
                        .as_ref()
                        .is_some_and(|f| f.getClassInfo2(index, &mut ascii) == kResultOk)
                    {
                        own = text(&ascii.vendor);
                        version = text(&ascii.version);
                        kinds = split(text(&ascii.subCategories));
                    }
                    let instrument = kinds.iter().any(|k| k == "Instrument");
                    let mut features: Vec<String> = vec![if instrument {
                        "instrument".to_string()
                    } else {
                        "audio-effect".to_string()
                    }];
                    features.extend(kinds);
                    Some(ClassInfo {
                        cid: plain.cid,
                        descriptor: PluginDescriptor {
                            id: class_id(&plain.cid),
                            name,
                            vendor: if own.is_empty() { vendor.clone() } else { own },
                            version,
                            description: String::new(),
                            features,
                        },
                    })
                })
                .collect()
        }
    }

    pub fn descriptors(&self) -> Vec<PluginDescriptor> {
        self.classes().into_iter().map(|c| c.descriptor).collect()
    }

    /// Make an instance of class `cid` as interface `I`.
    fn create<I: Interface>(&self, cid: &TUID) -> Option<ComPtr<I>> {
        let iid = I::IID.map(|b| b as c_char);
        let mut object: *mut c_void = std::ptr::null_mut();
        // SAFETY: both ids are 16 bytes, and success hands us a reference.
        unsafe {
            let result = self
                .factory
                .createInstance(cid.as_ptr(), iid.as_ptr(), &mut object);
            if result != kResultOk {
                return None;
            }
            ComPtr::from_raw(object.cast())
        }
    }
}

fn context(host: &ComWrapper<Host>) -> *mut FUnknown {
    // Every COM object starts with `FUnknown`; the wrapper keeps it alive.
    host.as_com_ref::<IHostApplication>()
        .map_or(std::ptr::null_mut(), |r| r.as_ptr().cast())
}

/// What the host knows about a parameter for good.
#[derive(Clone, Copy)]
pub(super) struct Meta {
    /// Steps, 0 for a continuous one.
    pub steps: i32,
}

impl Meta {
    pub fn normalised(&self, value: f64) -> f64 {
        match self.steps {
            0 => value.clamp(0.0, 1.0),
            n => (value.round() / f64::from(n)).clamp(0.0, 1.0),
        }
    }

    pub fn value(&self, normalised: f64) -> f64 {
        match self.steps {
            0 => normalised.clamp(0.0, 1.0),
            n => (normalised.clamp(0.0, 1.0) * f64::from(n + 1))
                .floor()
                .min(f64::from(n)),
        }
    }
}

/// Controller numbers MIDI mapping knows: 0..128, aftertouch and pitch bend.
pub(super) const CONTROLLERS: usize = 130;

/// An activated plugin. The main thread uses the methods here; the audio thread
/// uses `processor`.
pub(crate) struct Vst3 {
    pub(super) component: ComPtr<IComponent>,
    pub(super) processor: ComPtr<IAudioProcessor>,
    controller: Option<ComPtr<IEditController>>,
    /// Whether the controller is an object of its own, to terminate as one.
    separate: bool,
    pub(super) handler: ComWrapper<Handler>,
    pub(super) params: HashMap<ParamID, Meta>,
    /// The parameter each channel's controllers move, `16 * CONTROLLERS`.
    pub(super) midi_map: Vec<Option<ParamID>>,
    /// The parameter that chooses a program, if there is one.
    pub(super) program: Option<ParamID>,
    /// Channels of every audio bus, the main one first.
    pub(super) inputs: Vec<u32>,
    pub(super) outputs: Vec<u32>,
    pub(super) notes: bool,
    note_output: bool,
    offline: bool,
    pub(super) sample_rate: f64,
    info: PluginInfo,
    /// Normalised values the audio thread has changed, for the controller.
    pub(super) echoed: Mutex<HashMap<ParamID, f64>>,
    timing_changed: AtomicBool,
    view: Mutex<Option<View>>,
    _module: Module,
}

// SAFETY: VST3 says which thread may call what, and this host follows it.
unsafe impl Send for Vst3 {}
// SAFETY: as above.
unsafe impl Sync for Vst3 {}

impl Vst3 {
    pub fn load(
        path: &Path,
        id: &str,
        sample_rate: f64,
        max_block: u32,
        offline: bool,
    ) -> Result<Self> {
        let module = Module::open(path)?;
        let class = module
            .classes()
            .into_iter()
            .find(|c| c.descriptor.id == id)
            .ok_or_else(|| anyhow!("no plugin {id} in {}", path.display()))?;
        let component: ComPtr<IComponent> = module
            .create(&class.cid)
            .context("the plugin could not be created")?;
        // SAFETY: the calls below follow the order VST3 gives for a new plugin,
        // on the main thread, with pointers that live long enough.
        unsafe {
            if component.initialize(context(&module.host)) != kResultOk {
                bail!("the plugin failed to initialise");
            }
            let processor: ComPtr<IAudioProcessor> = component
                .cast()
                .context("the plugin does not process audio")?;
            let mut separate = false;
            let controller = component.cast::<IEditController>().or_else(|| {
                let mut cid: TUID = [0; 16];
                if component.getControllerClassId(&mut cid) != kResultOk {
                    return None;
                }
                let controller: ComPtr<IEditController> = module.create(&cid)?;
                separate = true;
                (controller.initialize(context(&module.host)) == kResultOk).then_some(controller)
            });
            let handler = ComWrapper::new(Handler::default());
            if let Some(controller) = &controller {
                if let Some(h) = handler.as_com_ref::<IComponentHandler>() {
                    controller.setComponentHandler(h.as_ptr());
                }
                if separate {
                    connect(&component, controller);
                    let state = Stream::new(Vec::new());
                    let state = ComWrapper::new(state);
                    if let Some(stream) = state.as_com_ref::<IBStream>() {
                        if component.getState(stream.as_ptr()) == kResultOk {
                            state.rewind();
                            controller.setComponentState(stream.as_ptr());
                        }
                    }
                }
            }

            let mut instance = Self {
                params: HashMap::new(),
                midi_map: Vec::new(),
                program: None,
                inputs: Vec::new(),
                outputs: Vec::new(),
                notes: component.getBusCount(EVENT, INPUT) > 0,
                note_output: component.getBusCount(EVENT, OUTPUT) > 0,
                offline,
                sample_rate,
                info: PluginInfo {
                    name: class.descriptor.name,
                    audio_inputs: 0,
                    audio_outputs: 0,
                    sidechain_inputs: 0,
                    note_input: false,
                    note_output: false,
                    aux_outputs: Vec::new(),
                    latency: 0,
                    tail: 0,
                    has_state: true,
                    // Only making a view would tell, and that needs a display.
                    gui: controller.is_some(),
                },
                echoed: Mutex::default(),
                timing_changed: AtomicBool::new(false),
                view: Mutex::default(),
                component,
                processor,
                controller,
                separate,
                handler,
                _module: module,
            };
            instance.set_up(max_block)?;
            instance.read_parameters();
            instance.activate()?;
            instance.info.audio_inputs = instance.inputs.first().copied().unwrap_or(0);
            instance.info.audio_outputs = instance.outputs.first().copied().unwrap_or(0);
            instance.info.sidechain_inputs = instance.inputs.get(1).copied().unwrap_or(0);
            instance.info.note_input = instance.notes;
            instance.info.note_output = instance.note_output;
            instance.info.aux_outputs = instance.aux_names();
            instance.info.latency = Instance::latency(&instance);
            instance.info.tail = Instance::tail(&instance);
            Ok(instance)
        }
    }

    /// Choose the buses' layouts and the block format, while inactive.
    ///
    /// # Safety
    /// On the main thread, with the component initialised and inactive.
    unsafe fn set_up(&mut self, max_block: u32) -> Result<()> {
        if self
            .processor
            .canProcessSampleSize(SymbolicSampleSizes_::kSample32 as int32)
            != kResultOk
        {
            bail!("the plugin cannot process 32-bit audio");
        }
        let count = |dir| self.component.getBusCount(AUDIO, dir);
        let (ins, outs) = (count(INPUT), count(OUTPUT));
        if !(0..=MAX_BUSES).contains(&ins) || !(0..=MAX_BUSES).contains(&outs) {
            bail!("the plugin has too many audio buses ({ins} in, {outs} out)");
        }
        let arrangement = |dir, index| {
            let mut a: SpeakerArrangement = 0;
            let ok = self.processor.getBusArrangement(dir, index, &mut a) == kResultOk;
            ok.then_some(a)
        };
        let channels = |dir, index| {
            let mut bus: BusInfo = std::mem::zeroed();
            if self.component.getBusInfo(AUDIO, dir, index, &mut bus) != kResultOk {
                return 0;
            }
            bus.channelCount.max(0) as u32
        };
        // Ask for stereo main buses; what the plugin will not do, it keeps.
        let wanted = |dir, n| -> Vec<SpeakerArrangement> {
            (0..n)
                .map(|i| match (i, arrangement(dir, i)) {
                    (0, _) => STEREO,
                    (_, Some(a)) => a,
                    // The arrangement with one speaker per channel.
                    (_, None) => (1u64 << channels(dir, i).min(63)) - 1,
                })
                .collect()
        };
        let (mut want_in, mut want_out) = (wanted(INPUT, ins), wanted(OUTPUT, outs));
        self.processor
            .setBusArrangements(want_in.as_mut_ptr(), ins, want_out.as_mut_ptr(), outs);
        let layout = |dir, n| -> Result<Vec<u32>> {
            (0..n)
                .map(|i| {
                    let have = match arrangement(dir, i) {
                        Some(a) => a.count_ones(),
                        None => channels(dir, i),
                    };
                    if have > MAX_CHANNELS {
                        bail!("an audio bus has too many channels");
                    }
                    Ok(have)
                })
                .collect()
        };
        self.inputs = layout(INPUT, ins)?;
        self.outputs = layout(OUTPUT, outs)?;

        let mut setup = ProcessSetup {
            processMode: self.mode(),
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as int32,
            maxSamplesPerBlock: max_block as int32,
            sampleRate: self.sample_rate,
        };
        if self.processor.setupProcessing(&mut setup) != kResultOk {
            bail!(
                "the plugin refused to process at {} Hz in blocks of {max_block}",
                self.sample_rate
            );
        }
        for (dir, n) in [(INPUT, ins), (OUTPUT, outs)] {
            for index in 0..n {
                self.component.activateBus(AUDIO, dir, index, 1);
            }
        }
        if self.notes {
            self.component.activateBus(EVENT, INPUT, 0, 1);
        }
        if self.note_output {
            self.component.activateBus(EVENT, OUTPUT, 0, 1);
        }
        Ok(())
    }

    /// The output buses after the main one, named.
    fn aux_names(&self) -> Vec<OutputPort> {
        let aux = self.outputs.iter().enumerate().skip(1);
        aux.take(MAX_AUX_OUTPUTS)
            .map(|(index, &channels)| {
                // SAFETY: a record the component may fill, for a bus it has.
                let name = unsafe {
                    let mut bus: BusInfo = std::mem::zeroed();
                    let told = self
                        .component
                        .getBusInfo(AUDIO, OUTPUT, index as int32, &mut bus);
                    (told == kResultOk).then(|| read_string128(&bus.name))
                };
                OutputPort {
                    name: name
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| format!("Output {}", index + 1)),
                    channels,
                }
            })
            .collect()
    }

    pub(super) fn mode(&self) -> int32 {
        if self.offline {
            ProcessModes_::kOffline as int32
        } else {
            ProcessModes_::kRealtime as int32
        }
    }

    fn activate(&self) -> Result<()> {
        // SAFETY: set up and inactive, on the main thread.
        if unsafe { self.component.setActive(1) } != kResultOk {
            bail!("the plugin refused to activate");
        }
        Ok(())
    }

    /// The controller's parameters that are worth offering.
    fn infos(&self) -> Vec<ParameterInfo> {
        let Some(controller) = &self.controller else {
            return Vec::new();
        };
        // SAFETY: main-thread calls on a live controller.
        unsafe {
            let count = controller.getParameterCount().clamp(0, MAX_PARAMS);
            (0..count)
                .filter_map(|index| {
                    let mut info: ParameterInfo = std::mem::zeroed();
                    (controller.getParameterInfo(index, &mut info) == kResultOk).then_some(info)
                })
                .collect()
        }
    }

    fn read_parameters(&mut self) {
        let mut map = vec![None; 16 * CONTROLLERS];
        let mapping = self
            .controller
            .as_ref()
            .filter(|_| self.notes)
            .and_then(|c| c.cast::<IMidiMapping>());
        if let Some(mapping) = mapping {
            for (at, slot) in map.iter_mut().enumerate() {
                let (channel, number) = (at / CONTROLLERS, at % CONTROLLERS);
                let mut id: ParamID = 0;
                // SAFETY: a live controller and a place for the id.
                let found = unsafe {
                    mapping.getMidiControllerAssignment(0, channel as i16, number as i16, &mut id)
                };
                if found == kResultOk {
                    *slot = Some(id);
                }
            }
        }
        self.midi_map = map;
        let infos = self.infos();
        self.program = infos
            .iter()
            .find(|i| i.flags & ParameterInfo_::ParameterFlags_::kIsProgramChange as int32 != 0)
            .map(|i| i.id);
        self.params = infos
            .iter()
            .map(|i| {
                let steps = i.stepCount.max(0);
                (i.id, Meta { steps })
            })
            .collect();
    }

    /// Give the controller what the audio thread has changed.
    fn catch_up(&self) {
        let echoed = std::mem::take(&mut *lock(&self.echoed));
        if let Some(controller) = &self.controller {
            for (id, value) in echoed {
                // SAFETY: a live controller, on the main thread.
                unsafe { controller.setParamNormalized(id, value) };
            }
        }
    }

    /// Names of the controller's units, as `/`-separated paths.
    fn units(&self) -> HashMap<UnitID, String> {
        let mut found = HashMap::new();
        let info = self.controller.as_ref().and_then(|c| c.cast::<IUnitInfo>());
        if let Some(info) = info {
            // SAFETY: main-thread calls on a live controller.
            unsafe {
                for index in 0..info.getUnitCount().clamp(0, 4096) {
                    let mut unit: UnitInfo = std::mem::zeroed();
                    if info.getUnitInfo(index, &mut unit) == kResultOk {
                        found.insert(unit.id, (unit.parentUnitId, read_string128(&unit.name)));
                    }
                }
            }
        }
        found
            .keys()
            .map(|&id| {
                let mut path = Vec::new();
                let mut at = id;
                // Unit 0 is the root, which is not named in paths.
                while at != 0 && path.len() < 8 {
                    let Some((parent, name)) = found.get(&at) else {
                        break;
                    };
                    path.push(name.clone());
                    at = *parent;
                }
                path.reverse();
                (id, path.join("/"))
            })
            .collect()
    }

    fn state_of(&self, save: impl FnOnce(*mut IBStream) -> tresult) -> (tresult, Vec<u8>) {
        let stream = ComWrapper::new(Stream::default());
        let result = match stream.as_com_ref::<IBStream>() {
            Some(s) => save(s.as_ptr()),
            None => kResultFalse,
        };
        let data = stream.data.borrow().clone();
        (result, data)
    }

    fn restore(data: &[u8], load: impl FnOnce(*mut IBStream) -> tresult) -> tresult {
        let stream = ComWrapper::new(Stream::new(data.to_vec()));
        match stream.as_com_ref::<IBStream>() {
            Some(s) => load(s.as_ptr()),
            None => kResultFalse,
        }
    }
}

/// Let a separate processor and controller send each other messages.
unsafe fn connect(component: &ComPtr<IComponent>, controller: &ComPtr<IEditController>) {
    let (Some(a), Some(b)) = (
        component.cast::<IConnectionPoint>(),
        controller.cast::<IConnectionPoint>(),
    ) else {
        return;
    };
    a.connect(b.as_ptr());
    b.connect(a.as_ptr());
}

impl Instance for Vst3 {
    fn info(&self) -> PluginInfo {
        self.info.clone()
    }

    fn params(&self) -> Vec<ParamInfo> {
        self.catch_up();
        let Some(controller) = &self.controller else {
            return Vec::new();
        };
        let units = self.units();
        let mapped: std::collections::HashSet<ParamID> =
            self.midi_map.iter().flatten().copied().collect();
        use ParameterInfo_::ParameterFlags_ as Flags;
        self.infos()
            .into_iter()
            .filter_map(|info| {
                let has = |flag| info.flags & flag as int32 != 0;
                let automatable = has(Flags::kCanAutomate);
                // Parameters that only stand in for MIDI controllers, of which
                // some plugins have thousands, are not settings.
                if (mapped.contains(&info.id) && !automatable)
                    || (has(Flags::kIsHidden) && !has(Flags::kIsBypass))
                {
                    return None;
                }
                let meta = *self.params.get(&info.id)?;
                // SAFETY: main-thread calls on a live controller, with a string
                // it may fill.
                let (now, shown) = unsafe {
                    let now = controller.getParamNormalized(info.id);
                    let mut string: String128 = [0; 128];
                    let told = controller.getParamStringByValue(info.id, now, &mut string);
                    (now, (told == kResultOk).then(|| read_string128(&string)))
                };
                let value = meta.value(now);
                let unit = read_string128(&info.units);
                let text = match shown {
                    Some(s) if !unit.is_empty() && !s.ends_with(&unit) => format!("{s} {unit}"),
                    Some(s) => s,
                    None => format!("{value:.3}"),
                };
                Some(ParamInfo {
                    id: info.id,
                    name: read_string128(&info.title),
                    module: units.get(&info.unitId).cloned().unwrap_or_default(),
                    min: 0.0,
                    max: match meta.steps {
                        0 => 1.0,
                        n => f64::from(n),
                    },
                    default: meta.value(info.defaultNormalizedValue),
                    value,
                    text,
                    stepped: meta.steps > 0,
                    hidden: false,
                    readonly: has(Flags::kIsReadOnly),
                    automatable,
                })
            })
            .collect()
    }

    fn param_set(&self, id: u32, value: f64) {
        self.catch_up();
        if let (Some(controller), Some(meta)) = (&self.controller, self.params.get(&id)) {
            // SAFETY: a live controller, on the main thread.
            unsafe { controller.setParamNormalized(id, meta.normalised(value)) };
        }
    }

    fn save_state(&self) -> Result<Vec<u8>> {
        self.catch_up();
        // SAFETY: a live component and stream.
        let (result, component) = self.state_of(|s| unsafe { self.component.getState(s) });
        if result != kResultOk && result != kNotImplemented {
            bail!("the plugin could not save its state");
        }
        let controller = match &self.controller {
            // SAFETY: a live controller and stream. Many keep nothing and say so.
            Some(c) => {
                let (result, data) = self.state_of(|s| unsafe { c.getState(s) });
                if result == kResultOk {
                    data
                } else {
                    Vec::new()
                }
            }
            None => Vec::new(),
        };
        let mut out = STATE_MAGIC.to_vec();
        out.extend((component.len() as u32).to_le_bytes());
        out.extend(component);
        out.extend(controller);
        Ok(out)
    }

    fn load_state(&self, data: &[u8]) -> Result<()> {
        let parts = data
            .strip_prefix(STATE_MAGIC)
            .and_then(|rest| rest.split_first_chunk::<4>())
            .and_then(|(len, rest)| rest.split_at_checked(u32::from_le_bytes(*len) as usize));
        let Some((component, controller)) = parts else {
            bail!("not a saved VST3 state");
        };
        // Values from before the state are of no use after it.
        lock(&self.echoed).clear();
        if !component.is_empty() {
            // SAFETY: a live component and stream, on the main thread.
            let result = Self::restore(component, |s| unsafe { self.component.setState(s) });
            // Some with nothing to keep refuse their own empty state: that is
            // no loss if it is the state they are in.
            if result != kResultOk
                && result != kNotImplemented
                // SAFETY: as above.
                && self.state_of(|s| unsafe { self.component.getState(s) }).1 != component
            {
                bail!("the plugin rejected the saved state");
            }
        }
        if let Some(c) = &self.controller {
            // What a controller makes of these is its own business: many answer
            // "not implemented" to the first when they are the component too.
            // SAFETY: a live controller and streams.
            unsafe {
                if !component.is_empty() {
                    Self::restore(component, |s| c.setComponentState(s));
                }
                if !controller.is_empty() {
                    Self::restore(controller, |s| c.setState(s));
                }
            }
        }
        self.timing_changed.store(true, Ordering::Release);
        Ok(())
    }

    fn latency(&self) -> u32 {
        // SAFETY: the plugin is active.
        unsafe { self.processor.getLatencySamples() }
    }

    fn tail(&self) -> u32 {
        // SAFETY: the plugin is active. `kInfiniteTail` is `u32::MAX`, as ours.
        unsafe { self.processor.getTailSamples() }
    }

    fn take_restart_request(&self) -> bool {
        use RestartFlags_ as Flags;
        self.handler
            .take(Flags::kLatencyChanged as i32 | Flags::kReloadComponent as i32)
    }

    fn reactivate(&self) -> Result<()> {
        // SAFETY: active and not processing, on the main thread.
        unsafe { self.component.setActive(0) };
        self.activate()
    }

    fn take_timing_change(&self) -> bool {
        self.timing_changed.swap(false, Ordering::AcqRel)
    }

    fn gui_open(&self, parent: u64) -> Result<GuiSize> {
        let controller = self
            .controller
            .as_ref()
            .context("this plugin has no window")?;
        self.catch_up();
        let (view, size) = View::open(controller, parent)?;
        *lock(&self.view) = Some(view);
        Ok(size)
    }

    fn gui_resize(&self, width: u32, height: u32) -> Result<GuiSize> {
        match lock(&self.view).as_ref() {
            Some(view) => view.resize(width, height),
            None => bail!("the plugin's window is not open"),
        }
    }

    fn gui_close(&self) {
        let view = lock(&self.view).take();
        drop(view);
    }

    fn gui_idle(&self) {
        // An open view shows what automation is doing.
        if lock(&self.view).is_some() {
            self.catch_up();
        }
        vst3_gui::idle();
    }

    fn gui_events(&self) -> GuiEvents {
        let params: Vec<(u32, f64)> = self
            .handler
            .take_edits()
            .into_iter()
            .filter_map(|(id, value)| Some((id, self.params.get(&id)?.value(value))))
            .collect();
        GuiEvents {
            resize: vst3_gui::take_resize(),
            flush: !params.is_empty(),
            params,
            closed: false,
        }
    }

    fn processor(self: Arc<Self>, max_block: usize, _: f64) -> Box<dyn Processor> {
        Box::new(Vst3Processor::new(self, max_block))
    }
}

impl Drop for Vst3 {
    fn drop(&mut self) {
        // The host process leaves without running destructors; this is for a
        // load that fails part of the way.
        self.gui_close();
        // SAFETY: undoing `load`, on the thread that did it.
        unsafe {
            self.component.setActive(0);
            if let Some(c) = self.controller.as_ref().filter(|_| self.separate) {
                c.terminate();
            }
            self.component.terminate();
        }
    }
}
