//! The VST3 host against stand-in plugins compiled into the tests: an instrument that holds each
//! note's velocity as a level and keeps a gain as its state, and an effect that halves its input
//! and reports a delay. Each is a component and processor in one, with no controller of its own.
//! A third is the effect again with its processor apart from its component, to show the order the
//! two go in. The synth's parameters are told by an edit controller of its own. A fourth is the
//! instrument with a controller whose MIDI mapping names parameters for the pitch wheel and
//! channel pressure.

use std::cell::Cell;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use loopcraft_audio::hosted::{Change, Cycle, Note, Param, Plugin as Played, Touch, Transport};
use vst3::Steinberg::Vst::{
    AudioBusBuffers, BusDirection, BusDirections, BusDirections_, BusInfo, ControllerNumbers_, CtrlNumber, Event, Event_, IAudioProcessor,
    IAudioProcessorTrait, IComponent, IComponentHandler, IComponentTrait, IComponentVtbl, IEditController, IEditControllerTrait, IEventListTrait,
    IHostApplication, IHostApplicationTrait, IMidiMapping, IMidiMappingTrait, IParamValueQueue, IParamValueQueueTrait, IParameterChanges,
    IParameterChangesTrait, IoMode, MediaType, MediaTypes, MediaTypes_, ParamID, ParamValue, ParameterInfo, ParameterInfo_, ProcessContext, ProcessContext_,
    ProcessData, ProcessModes_, ProcessSetup, RoutingInfo, SpeakerArr, SpeakerArrangement, String128, SymbolicSampleSizes_, TChar,
};
use vst3::Steinberg::{
    FIDString, FUnknown, FUnknownVtbl, IBStream, IBStreamTrait, IPlugView, IPluginBase, IPluginBaseTrait, IPluginBaseVtbl, IPluginFactory,
    IPluginFactory2Trait, IPluginFactory3, IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, PClassInfoW, PFactoryInfo, TBool, TUID, int16,
    int32, kInvalidArgument, kNoInterface, kNotImplemented, kResultFalse, kResultOk, kResultTrue, tresult, uint32,
};
use vst3::com_scrape_types::Unknown;
use vst3::{Class, ComPtr, ComRef, ComWrapper, Interface};

use crate::vst3::{Binary, Module, byte, hex, load, remember};

const SYNTH: TUID = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
const HALF: TUID = [16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1];
const SPLIT: TUID = [9; 16];
const MAPPED: TUID = [5; 16];
/// The mapped instrument's controller class.
const MAPPING: TUID = [6; 16];
/// The instrument again, whose controller crashes when asked for its MIDI mapping, and that controller.
const BROKEN: TUID = [3; 16];
const BROKEN_MAPPING: TUID = [4; 16];
/// An instrument with an output for each of sixteen pads and one more, and an effect with a
/// sidechain input: each plays nothing in a block that does not hand over every bus it has, or
/// whose sidechain is not silent. Not listed: made by their ids.
const KIT: TUID = [13; 16];
const SIDECHAINED: TUID = [14; 16];
const MONITOR: TUID = [15; 16];

const LATE: u32 = 64;
/// The parameters the mapped instrument's controller gives the pitch wheel and channel pressure.
const BEND: ParamID = 100;
const PRESSURE: ParamID = 101;
/// The synth's edit controller.
const CONTROLLER: TUID = [7; 16];
/// An effect whose controller crashes when asked for its parameters, and that controller. Not
/// listed: it is made by its id.
const BROKEN_PARAMS: TUID = [11; 16];
const CRASHING_CONTROLLER: TUID = [12; 16];
/// A synth whose controller has more state than one may be, and that controller.
const LARGE: TUID = [76; 16];
const LARGE_CONTROLLER: TUID = [77; 16];
/// A synth whose controller fails to give its state, and that controller.
const FAILING: TUID = [78; 16];
const FAILING_CONTROLLER: TUID = [79; 16];
/// A synth whose controller has no state of its own and says so, and that controller.
const STATELESS: TUID = [80; 16];
const STATELESS_CONTROLLER: TUID = [81; 16];

/// Writes a byte more than a state may be, and answers what the stream did.
fn write_too_much(state: *mut IBStream) -> tresult {
    // SAFETY: the host passes a live stream, open until the call returns; it reads the bytes in it.
    unsafe {
        let Some(stream) = ComRef::from_raw(state) else { return kInvalidArgument };
        let mut bytes = vec![0u8; loopcraft_project::hosted::MAX_STATE + 1];
        stream.write(bytes.as_mut_ptr().cast(), bytes.len() as int32, std::ptr::null_mut())
    }
}

thread_local! {
    static WIDE_ONLY: Cell<bool> = const { Cell::new(false) };
    static REALTIME_ONLY: Cell<bool> = const { Cell::new(false) };
    static SETUP: Cell<Option<(i32,i32)>> = const {Cell::new(None)};
    /// The process context the last block played on this thread was handed, `None` for none.
    static TOLD: Cell<Option<ProcessContext>> = const { Cell::new(None) };
    /// The parameter changes the last block played on this thread was handed: id, frame, value.
    static CHANGED: std::cell::RefCell<Vec<(ParamID, int32, f64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct Stand {
    instrument: bool,
    held: std::cell::RefCell<Vec<(i32, f32)>>,
    gain: Cell<f32>,
    /// It notes in [`RELEASED`] when it goes: the split stand-in's processor.
    noted: bool,
    /// The controller class it names, when not the synth's.
    controller: Option<TUID>,
    /// Its audio input and output buses, the first of each the one played; past those, it writes
    /// over its inputs, as a plugin may.
    buses: (i32, i32),
}

impl Stand {
    fn new(instrument: bool, noted: bool) -> Stand {
        Stand::naming(instrument, noted, instrument.then_some(CONTROLLER))
    }

    fn naming(instrument: bool, noted: bool, controller: Option<TUID>) -> Stand {
        Stand { instrument, held: Default::default(), gain: Cell::new(0.5), noted, controller, buses: (i32::from(!instrument), 1) }
    }
}

/// A plugin whose controller crashed (telling its parameters or its MIDI mapping) was let go: its
/// code was called again, outside the guard, after it crashed.
#[cfg_attr(not(guarded), allow(dead_code))]
static BROKEN_RELEASED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl Drop for Stand {
    fn drop(&mut self) {
        if self.noted {
            RELEASED.lock().unwrap().push("processor");
        }
        if self.controller == Some(CRASHING_CONTROLLER) || self.controller == Some(BROKEN_MAPPING) {
            BROKEN_RELEASED.store(true, Ordering::SeqCst);
        }
    }
}

impl Class for Stand {
    type Interfaces = (IComponent, IAudioProcessor);
}

impl IPluginBaseTrait for Stand {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IComponentTrait for Stand {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        match (unsafe { class_id.as_mut() }, self.controller) {
            (Some(class_id), Some(controller)) => {
                *class_id = controller;
                kResultOk
            }
            _ => kResultFalse,
        }
    }
    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }
    unsafe fn getBusCount(&self, kind: MediaType, dir: BusDirection) -> int32 {
        // The C enums are u32 on Unix and i32 on Windows MSVC: widened to i64, both sides compare
        // alike everywhere, with no cast that one platform needs and the other finds redundant.
        let is = |media: MediaTypes, direction: BusDirections| i64::from(kind) == i64::from(media) && i64::from(dir) == i64::from(direction);
        if is(MediaTypes_::kAudio, BusDirections_::kOutput) {
            self.buses.1
        } else if is(MediaTypes_::kAudio, BusDirections_::kInput) {
            self.buses.0
        } else if is(MediaTypes_::kEvent, BusDirections_::kInput) {
            i32::from(self.instrument)
        } else {
            0
        }
    }
    unsafe fn getBusInfo(&self, kind: MediaType, dir: BusDirection, _index: int32, bus: *mut BusInfo) -> tresult {
        let Some(bus) = (unsafe { bus.as_mut() }) else { return kInvalidArgument };
        bus.mediaType = kind;
        bus.direction = dir;
        bus.channelCount = if i64::from(kind) == MediaTypes_::kAudio as i64 { 2 } else { 16 };
        kResultOk
    }
    unsafe fn getRoutingInfo(&self, _in: *mut RoutingInfo, _out: *mut RoutingInfo) -> tresult {
        kResultFalse
    }
    unsafe fn activateBus(&self, _kind: MediaType, _dir: BusDirection, _index: int32, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setActive(&self, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        let Some(stream) = (unsafe { ComRef::from_raw(state) }) else { return kInvalidArgument };
        let mut bytes = [0u8; 4];
        let mut read = 0;
        unsafe { stream.read(bytes.as_mut_ptr().cast(), 4, &mut read) };
        self.gain.set(f32::from_le_bytes(bytes));
        if read == 4 { kResultOk } else { kResultFalse }
    }
    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let Some(stream) = (unsafe { ComRef::from_raw(state) }) else { return kInvalidArgument };
        if self.gain.get() > 100.0 {
            return write_too_much(state);
        }
        let mut bytes = self.gain.get().to_le_bytes();
        let mut written = 0;
        unsafe { stream.write(bytes.as_mut_ptr().cast(), 4, &mut written) };
        kResultOk
    }
}

impl IAudioProcessorTrait for Stand {
    unsafe fn setBusArrangements(&self, _inputs: *mut SpeakerArrangement, _ins: int32, _outputs: *mut SpeakerArrangement, _outs: int32) -> tresult {
        kResultOk
    }
    unsafe fn getBusArrangement(&self, _dir: BusDirection, _index: int32, arr: *mut SpeakerArrangement) -> tresult {
        if let Some(arr) = unsafe { arr.as_mut() } {
            *arr = SpeakerArr::kStereo;
        }
        kResultOk
    }
    unsafe fn canProcessSampleSize(&self, size: int32) -> tresult {
        if WIDE_ONLY.get() && i64::from(size) != i64::from(SymbolicSampleSizes_::kSample64) { kResultFalse } else { kResultOk }
    }
    unsafe fn getLatencySamples(&self) -> uint32 {
        if self.instrument { 0 } else { LATE }
    }
    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        // SAFETY: the host provides a live process setup.
        let Some(setup) = (unsafe { setup.as_ref() }) else { return kInvalidArgument };
        if REALTIME_ONLY.get() && i64::from(setup.processMode) != i64::from(ProcessModes_::kRealtime) {
            return kResultFalse;
        }
        SETUP.set(Some((setup.processMode, setup.symbolicSampleSize)));
        kResultOk
    }
    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        unsafe {
            let data = &*data;
            TOLD.with(|told| told.set(data.processContext.as_ref().copied()));
            let frames = data.numSamples as usize;
            if i64::from(data.symbolicSampleSize) == i64::from(SymbolicSampleSizes_::kSample64) {
                if self.buses != (1, 1) || data.numInputs != 1 || data.numOutputs != 1 || SETUP.get() != Some((data.processMode, data.symbolicSampleSize)) {
                    return kResultFalse;
                }
                // SAFETY: for this setup the host supplies one double-precision stereo pair on each side.
                for c in 0..2 {
                    let src = std::slice::from_raw_parts(*(*data.inputs).__field0.channelBuffers64.add(c), frames);
                    let dst = std::slice::from_raw_parts_mut(*(*data.outputs).__field0.channelBuffers64.add(c), frames);
                    for (out, sample) in dst.iter_mut().zip(src) {
                        *out = sample * 0.5;
                    }
                }
                return kResultOk;
            }
            // Every bus it has, each with its two channels to read or write.
            let whole = |list: *mut AudioBusBuffers, count: int32, wanted: i32| {
                count == wanted
                    && (0..count as usize).all(|b| {
                        let bus = &*list.add(b);
                        bus.numChannels == 2 && !bus.__field0.channelBuffers32.is_null() && (0..2).all(|c| !(*bus.__field0.channelBuffers32.add(c)).is_null())
                    })
            };
            let (ins, outs) = self.buses;
            let extra = || (usize::from(!self.instrument)..ins as usize).flat_map(|b| (0..2).map(move |c| (b, c)));
            let side = |b: usize, c: usize| std::slice::from_raw_parts_mut(*(*data.inputs.add(b)).__field0.channelBuffers32.add(c), frames);
            // The monitor copies the key to the main bus and swaps it on its second output.
            if (ins, outs) == (2, 2) {
                if !whole(data.inputs, data.numInputs, ins) || !whole(data.outputs, data.numOutputs, outs) {
                    return kResultFalse;
                }
                for bus in 0..2 {
                    for c in 0..2 {
                        let dst = *(*data.outputs.add(bus)).__field0.channelBuffers32.add(c);
                        std::slice::from_raw_parts_mut(dst, frames).copy_from_slice(side(1, c ^ bus));
                    }
                }
                return kResultOk;
            }
            if ins + outs > 2 {
                if !(whole(data.inputs, data.numInputs, ins) && whole(data.outputs, data.numOutputs, outs))
                    || extra().any(|(b, c)| side(b, c).iter().any(|x| *x != 0.0))
                {
                    return kResultFalse;
                }
                extra().for_each(|(b, c)| side(b, c).fill(1.0));
            }
            let out: &AudioBusBuffers = &*data.outputs;
            let (l, r) = (*out.__field0.channelBuffers32, *out.__field0.channelBuffers32.add(1));
            if !self.instrument {
                let input: &AudioBusBuffers = &*data.inputs;
                let (a, b) = (*input.__field0.channelBuffers32, *input.__field0.channelBuffers32.add(1));
                // It reports its level as an output parameter, as a meter does; with nowhere to
                // report it, it plays nothing.
                let level = f64::from((*a).abs() * 0.5);
                let reported = report(data.outputParameterChanges, level, frames as int32 - 1);
                for i in 0..frames {
                    *l.add(i) = if reported { *a.add(i) * 0.5 } else { 0.0 };
                    *r.add(i) = if reported { *b.add(i) * 0.5 } else { 0.0 };
                }
                return kResultOk;
            }
            // The parameter changes, each point noted; the gain's are played at their frames.
            let mut gains = Vec::new();
            CHANGED.with_borrow_mut(Vec::clear);
            if let Some(changes) = ComRef::from_raw(data.inputParameterChanges) {
                for q in 0..changes.getParameterCount() {
                    let Some(queue) = ComRef::from_raw(changes.getParameterData(q)) else { continue };
                    for i in 0..queue.getPointCount() {
                        let (mut at, mut value) = (0, 0.0);
                        if queue.getPoint(i, &mut at, &mut value) == kResultOk {
                            CHANGED.with_borrow_mut(|changed| changed.push((queue.getParameterId(), at, value)));
                            if queue.getParameterId() == GAIN {
                                gains.push((at, value));
                            }
                        }
                    }
                }
            }
            let events = ComRef::from_raw(data.inputEvents);
            let count = events.as_ref().map_or(0, |e| e.getEventCount());
            let mut next = 0;
            for i in 0..frames {
                while next < count {
                    let mut e: Event = std::mem::zeroed();
                    if events.as_ref().map_or(kResultFalse, |list| list.getEvent(next, &mut e)) != kResultOk || e.sampleOffset as usize > i {
                        break;
                    }
                    let mut held = self.held.borrow_mut();
                    #[allow(clippy::unnecessary_cast)] // C enum is u32 on Unix, i32 on Windows MSVC.
                    if u32::from(e.r#type) == Event_::EventTypes_::kNoteOnEvent as u32 {
                        held.push((e.__field0.noteOn.noteId, e.__field0.noteOn.velocity));
                    } else {
                        held.retain(|(id, _)| *id != e.__field0.noteOff.noteId);
                    }
                    next += 1;
                }
                if let Some((_, value)) = gains.iter().rev().find(|(at, _)| *at as usize == i) {
                    self.gain.set(*value as f32 * 2.0);
                }
                let level: f32 = self.held.borrow().iter().map(|(_, v)| v * self.gain.get()).sum();
                *l.add(i) = level;
                *r.add(i) = level;
            }
            kResultOk
        }
    }
    unsafe fn getTailSamples(&self) -> uint32 {
        0
    }
}

/// The stand-in effect's meter, as a parameter it reports.
const METER: ParamID = 7;

/// The synth's parameters: its gain (0..2), a mode of four steps, one it hides and a level it
/// only reports.
const GAIN: ParamID = 11;
const MODE: ParamID = 12;
const HIDDEN: ParamID = 13;
const LEVEL: ParamID = 14;

/// The synth's edit controller: its parameters, and no state or editor of its own. A crashing
/// one crashes when asked how many it has.
struct Controller {
    crash: bool,
    /// It has more state than one may be.
    large: bool,
    /// What it answers when asked for its state, other than writing too much.
    answer: tresult,
}

impl Class for Controller {
    type Interfaces = (IEditController,);
}

impl IPluginBaseTrait for Controller {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IEditControllerTrait for Controller {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        if self.large { write_too_much(state) } else { self.answer }
    }
    unsafe fn getParameterCount(&self) -> int32 {
        if self.crash {
            // An access violation, as a plugin with a bug makes one.
            unsafe { (16 as *mut u8).write_volatile(1) };
        }
        4
    }
    unsafe fn getParameterInfo(&self, index: int32, info: *mut ParameterInfo) -> tresult {
        use ParameterInfo_::ParameterFlags_ as flag;
        let Some(info) = (unsafe { info.as_mut() }) else { return kInvalidArgument };
        let (id, title, steps, flags) = match index {
            0 => (GAIN, "Gain", 0, flag::kCanAutomate),
            1 => (MODE, "Mode", 4, flag::kCanAutomate),
            2 => (HIDDEN, "Hidden", 0, flag::kIsHidden),
            3 => (LEVEL, "Level", 0, flag::kIsReadOnly),
            _ => return kInvalidArgument,
        };
        (info.id, info.stepCount, info.defaultNormalizedValue, info.flags) = (id, steps, 0.25, flags);
        for (to, from) in info.title.iter_mut().zip(title.encode_utf16().chain([0])) {
            *to = from as TChar;
        }
        kResultOk
    }
    unsafe fn getParamStringByValue(&self, _id: ParamID, _value: ParamValue, _string: *mut String128) -> tresult {
        kResultFalse
    }
    unsafe fn getParamValueByString(&self, _id: ParamID, _string: *mut TChar, _value: *mut ParamValue) -> tresult {
        kResultFalse
    }
    unsafe fn normalizedParamToPlain(&self, id: ParamID, value: ParamValue) -> ParamValue {
        match id {
            // Not laid evenly: what a host makes of the 0..1 is the controller's to say.
            GAIN => value * value * 2.0,
            MODE => (value * 4.0).round(),
            _ => value,
        }
    }
    unsafe fn plainParamToNormalized(&self, id: ParamID, value: ParamValue) -> ParamValue {
        match id {
            GAIN => (value / 2.0).sqrt(),
            MODE => value / 4.0,
            _ => value,
        }
    }
    unsafe fn getParamNormalized(&self, _id: ParamID) -> ParamValue {
        0.25
    }
    unsafe fn setParamNormalized(&self, _id: ParamID, _value: ParamValue) -> tresult {
        kResultOk
    }
    unsafe fn setComponentHandler(&self, _handler: *mut IComponentHandler) -> tresult {
        kResultOk
    }
    unsafe fn createView(&self, _name: FIDString) -> *mut IPlugView {
        std::ptr::null_mut()
    }
}

/// Reports `level` for [`METER`] at frame `at` into a block's output changes, as a plugin does:
/// the list starts empty, a second ask for the same parameter finds its queue again, and the
/// points read back as written. False when any of it fails.
unsafe fn report(changes: *mut IParameterChanges, level: f64, at: int32) -> bool {
    let Some(changes) = (unsafe { ComRef::from_raw(changes) }) else { return false };
    unsafe {
        if changes.getParameterCount() != 0 {
            return false;
        }
        let (mut first, mut again) = (-1, -1);
        let queue = changes.addParameterData(&METER, &mut first);
        let same = changes.addParameterData(&METER, &mut again);
        let Some(queue) = ComRef::<IParamValueQueue>::from_raw(queue) else { return false };
        if same != queue.as_ptr() || first != 0 || again != 0 || changes.getParameterCount() != 1 {
            return false;
        }
        let add = |offset: int32, value: f64| {
            let mut index = -1;
            (queue.addPoint(offset, value, &mut index) == kResultOk).then_some(index)
        };
        let point = |index: int32| {
            let (mut offset, mut value) = (0, 0.0);
            (queue.getPoint(index, &mut offset, &mut value) == kResultOk).then_some((offset, value))
        };
        // The level, then an earlier point that goes before it, then that point again, replaced.
        let added = add(at, level) == Some(0) && add(0, 0.0) == Some(0) && add(0, 1.0) == Some(0);
        added && queue.getParameterId() == METER && queue.getPointCount() == 2 && point(0) == Some((0, 1.0)) && point(1) == Some((at, level))
    }
}

/// The mapped instrument's controller: no parameters of its own to show, only a MIDI mapping that
/// gives the pitch wheel [`BEND`] and channel pressure [`PRESSURE`]. A broken one crashes when
/// asked for an assignment, as a plugin with a bug does.
struct Mapping {
    broken: bool,
}

impl Class for Mapping {
    type Interfaces = (IEditController, IMidiMapping);
}

impl IPluginBaseTrait for Mapping {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IEditControllerTrait for Mapping {
    unsafe fn setComponentState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn getParameterCount(&self) -> int32 {
        0
    }
    unsafe fn getParameterInfo(&self, _index: int32, _info: *mut ParameterInfo) -> tresult {
        kInvalidArgument
    }
    unsafe fn getParamStringByValue(&self, _id: ParamID, _value: ParamValue, _string: *mut String128) -> tresult {
        kResultFalse
    }
    unsafe fn getParamValueByString(&self, _id: ParamID, _string: *mut TChar, _value: *mut ParamValue) -> tresult {
        kResultFalse
    }
    unsafe fn normalizedParamToPlain(&self, _id: ParamID, value: ParamValue) -> ParamValue {
        value
    }
    unsafe fn plainParamToNormalized(&self, _id: ParamID, value: ParamValue) -> ParamValue {
        value
    }
    unsafe fn getParamNormalized(&self, _id: ParamID) -> ParamValue {
        0.0
    }
    unsafe fn setParamNormalized(&self, _id: ParamID, _value: ParamValue) -> tresult {
        kResultOk
    }
    unsafe fn setComponentHandler(&self, _handler: *mut IComponentHandler) -> tresult {
        kResultOk
    }
    unsafe fn createView(&self, _name: FIDString) -> *mut IPlugView {
        std::ptr::null_mut()
    }
}

impl IMidiMappingTrait for Mapping {
    unsafe fn getMidiControllerAssignment(&self, bus: int32, channel: int16, number: CtrlNumber, id: *mut ParamID) -> tresult {
        if self.broken {
            // SAFETY: none, on purpose: an access violation, as a plugin with a bug makes one, for
            // the guard to catch. Only the test that loads the broken controller asks for it.
            unsafe { (16 as *mut u8).write_volatile(1) };
        }
        // SAFETY: the host passes where it wants the id, valid for the call or null; null is
        // refused here.
        let Some(id) = (unsafe { id.as_mut() }) else { return kInvalidArgument };
        // The constants are `i32` on Windows and `u32` elsewhere: compared as `i64` on both.
        let (number, bend, pressure) = (i64::from(number), ControllerNumbers_::kPitchBend as i64, ControllerNumbers_::kAfterTouch as i64);
        *id = match (bus, channel) {
            (0, 0) if number == bend => BEND,
            (0, 0) if number == pressure => PRESSURE,
            _ => return kResultFalse,
        };
        kResultTrue
    }
}

/// What the split stand-in and a noting factory let go, in the order it went.
static RELEASED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
/// Held by a test that reads [`RELEASED`], so that no other notes in it meanwhile.
static NOTING: Mutex<()> = Mutex::new(());

/// The split stand-in's component, written out by hand so that, asked for its processor, it hands
/// out an object of its own (the half effect, noted when it goes), and notes when it goes itself.
/// Its component calls are the half effect's.
#[repr(C)]
struct Component {
    vtbl: *const IComponentVtbl,
    refs: AtomicU32,
    stand: Stand,
}

impl Component {
    fn make() -> *mut c_void {
        Box::into_raw(Box::new(Component { vtbl: &COMPONENT, refs: AtomicU32::new(1), stand: Stand::new(false, false) })).cast()
    }
}

/// The stand-in behind a split component's interface pointer.
///
/// # Safety
/// `this` is a pointer [`Component::make`] handed out (or `query` handed back), and the caller
/// holds a reference to it for as long as the returned borrow is used.
unsafe fn stand<'a, T>(this: *mut T) -> &'a Stand {
    // SAFETY: every interface pointer to the component is the address of its `Box`: `Component`
    // is `repr(C)` with the vtable pointer first, and `make` and `query` hand out that address
    // itself. The host calls through it only while it holds a reference, so the `Box` is alive and
    // stays so for the call; the callbacks below use the borrow only within their own call and
    // never release, so it ends before any release can free the component. It is a shared borrow,
    // and `Stand` changes only through its `Cell` and `RefCell`, which need one caller at a time:
    // the host makes component calls (setup, state, teardown) one after another on its main
    // thread, and audio runs through the processor `query` hands out, a separate `Stand`.
    unsafe { &(*this.cast::<Component>()).stand }
}

static COMPONENT: IComponentVtbl = IComponentVtbl {
    base: IPluginBaseVtbl { base: FUnknownVtbl { queryInterface: query, addRef: add_ref, release }, initialize, terminate },
    getControllerClassId: no_controller,
    setIoMode: io_mode,
    getBusCount: bus_count,
    getBusInfo: bus_info,
    getRoutingInfo: routing_info,
    activateBus: activate_bus,
    setActive: set_active,
    setState: set_state,
    getState: get_state,
};

unsafe extern "system" fn query(this: *mut FUnknown, iid: *const TUID, obj: *mut *mut c_void) -> tresult {
    // SAFETY: the host passes an interface id and a slot for the answer, both valid for the call
    // or null; null is refused here.
    let (Some(iid), Some(obj)) = (unsafe { iid.as_ref() }, unsafe { obj.as_mut() }) else { return kInvalidArgument };
    let iid = iid.map(byte);
    if [FUnknown::IID, IPluginBase::IID, IComponent::IID].contains(&iid) {
        // SAFETY: `this` is the live component the host queried through (see `stand`); the
        // reference this takes is the one the host gets back in `obj` and releases later.
        unsafe { add_ref(this) };
        *obj = this.cast();
        kResultOk
    } else if iid == IAudioProcessor::IID {
        *obj = ComWrapper::new(Stand::new(false, true)).to_com_ptr::<IAudioProcessor>().map_or(std::ptr::null_mut(), |p| p.into_raw().cast());
        kResultOk
    } else {
        *obj = std::ptr::null_mut();
        kNoInterface
    }
}

unsafe extern "system" fn add_ref(this: *mut FUnknown) -> uint32 {
    // SAFETY: the caller holds a reference to the component (see `stand`), so its `Box` is alive;
    // the borrow ends with this statement, and the count is atomic, so other holders may count too.
    unsafe { &*this.cast::<Component>() }.refs.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn release(this: *mut FUnknown) -> uint32 {
    // SAFETY: the caller gives up a reference it holds, so the `Box` is alive until the count goes
    // down; the borrow ends with this statement, before the `Box` may be freed below.
    let left = unsafe { &*this.cast::<Component>() }.refs.fetch_sub(1, Ordering::SeqCst) - 1;
    if left == 0 {
        RELEASED.lock().unwrap().push("component");
        // SAFETY: `this` is the pointer `Box::into_raw` gave `make` (see `stand`). The count is
        // atomic, so only the release that takes it from one to nothing sees `left == 0`: that one
        // held the last reference, nobody else can reach the component, and it is freed once.
        drop(unsafe { Box::from_raw(this.cast::<Component>()) });
    }
    left
}

unsafe extern "system" fn initialize(this: *mut IPluginBase, context: *mut FUnknown) -> tresult {
    // SAFETY: the host calls through a component it holds a reference to (see `stand`), and the
    // borrow lasts only for this call. `context` is only passed on, never read.
    unsafe { stand(this).initialize(context) }
}
unsafe extern "system" fn terminate(this: *mut IPluginBase) -> tresult {
    // SAFETY: as in `initialize`.
    unsafe { stand(this).terminate() }
}
unsafe extern "system" fn no_controller(this: *mut IComponent, class_id: *mut TUID) -> tresult {
    // SAFETY: as in `initialize`.
    unsafe { stand(this).getControllerClassId(class_id) }
}
unsafe extern "system" fn io_mode(this: *mut IComponent, mode: IoMode) -> tresult {
    // SAFETY: as in `initialize`.
    unsafe { stand(this).setIoMode(mode) }
}
unsafe extern "system" fn bus_count(this: *mut IComponent, kind: MediaType, dir: BusDirection) -> int32 {
    // SAFETY: as in `initialize`.
    unsafe { stand(this).getBusCount(kind, dir) }
}
unsafe extern "system" fn bus_info(this: *mut IComponent, kind: MediaType, dir: BusDirection, index: int32, bus: *mut BusInfo) -> tresult {
    // SAFETY: `this` as in `initialize`. The stand-in only checks `bus` for null before writing
    // through it; it is the host that passes a `BusInfo` of its own, valid and lent to this call
    // alone until it returns.
    unsafe { stand(this).getBusInfo(kind, dir, index, bus) }
}
unsafe extern "system" fn routing_info(this: *mut IComponent, input: *mut RoutingInfo, output: *mut RoutingInfo) -> tresult {
    // SAFETY: as in `initialize`.
    unsafe { stand(this).getRoutingInfo(input, output) }
}
unsafe extern "system" fn activate_bus(this: *mut IComponent, kind: MediaType, dir: BusDirection, index: int32, on: TBool) -> tresult {
    // SAFETY: as in `initialize`.
    unsafe { stand(this).activateBus(kind, dir, index, on) }
}
unsafe extern "system" fn set_active(this: *mut IComponent, on: TBool) -> tresult {
    // SAFETY: as in `initialize`.
    unsafe { stand(this).setActive(on) }
}
unsafe extern "system" fn set_state(this: *mut IComponent, state: *mut IBStream) -> tresult {
    // SAFETY: `this` as in `initialize`. The stand-in only checks `state` for null before reading
    // from it; it is the host that passes a live stream it keeps open until the call returns.
    unsafe { stand(this).setState(state) }
}
unsafe extern "system" fn get_state(this: *mut IComponent, state: *mut IBStream) -> tresult {
    // SAFETY: `this` as in `initialize`. The stand-in only checks `state` for null before writing
    // to it; it is the host that passes a live stream it keeps open until the call returns.
    unsafe { stand(this).getState(state) }
}

struct Factory {
    /// It notes in [`RELEASED`] when it goes.
    noted: bool,
    /// It crashes as it goes, before noting anything.
    crashes: bool,
}

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

impl Drop for Factory {
    fn drop(&mut self) {
        if self.crashes {
            // SAFETY: none, on purpose: an access violation, as a plugin with a bug makes one, for
            // the guard to catch. Only the test that runs where calls are guarded asks for it.
            unsafe { (16 as *mut u8).write_volatile(1) };
        }
        if self.noted {
            RELEASED.lock().unwrap().push("factory");
        }
    }
}

fn name(text: &str, into: &mut [std::ffi::c_char]) {
    for (slot, b) in into.iter_mut().zip(text.bytes().chain(std::iter::once(0))) {
        *slot = b as std::ffi::c_char;
    }
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, _info: *mut PFactoryInfo) -> tresult {
        kResultFalse
    }
    unsafe fn countClasses(&self) -> int32 {
        7
    }
    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        let Some(info) = (unsafe { info.as_mut() }) else { return kInvalidArgument };
        let (cid, title, category) = match index {
            0 => (SYNTH, "Synth", "Audio Module Class"),
            1 => (HALF, "Half", "Audio Module Class"),
            2 => (SPLIT, "Split", "Audio Module Class"),
            3 => (MAPPED, "Mapped", "Audio Module Class"),
            4 => (MAPPING, "Mapped Controller", "Component Controller Class"),
            5 => (BROKEN, "Broken", "Audio Module Class"),
            6 => (BROKEN_MAPPING, "Broken Controller", "Component Controller Class"),
            _ => return kInvalidArgument,
        };
        info.cid = cid.map(|b| b as std::ffi::c_char);
        name(category, &mut info.category);
        name(title, &mut info.name);
        kResultOk
    }
    unsafe fn createInstance(&self, cid: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        let wanted = unsafe { std::slice::from_raw_parts(cid.cast::<u8>(), 16) };
        let iid = unsafe { std::slice::from_raw_parts(iid.cast::<u8>(), 16) };
        if [CONTROLLER, CRASHING_CONTROLLER, LARGE_CONTROLLER, FAILING_CONTROLLER, STATELESS_CONTROLLER].iter().any(|c| wanted == c.map(byte)) {
            if iid != IEditController::IID {
                return kResultFalse;
            }
            let crash = wanted == CRASHING_CONTROLLER.map(byte);
            let answer = match wanted {
                w if w == FAILING_CONTROLLER.map(byte) => kResultFalse,
                w if w == STATELESS_CONTROLLER.map(byte) => kNotImplemented,
                _ => kResultOk,
            };
            let made = ComWrapper::new(Controller { crash, large: wanted == LARGE_CONTROLLER.map(byte), answer })
                .to_com_ptr::<IEditController>()
                .map(|p| p.into_raw().cast());
            unsafe { *obj = made.unwrap_or(std::ptr::null_mut()) };
            return if made.is_some() { kResultOk } else { kResultFalse };
        }
        if wanted == SPLIT.map(byte) {
            if iid != IComponent::IID {
                return kResultFalse;
            }
            // SAFETY: the host passes a slot for the object, valid for the call; the one reference
            // `make` starts with is the host's, which its release gives back.
            unsafe { *obj = Component::make() };
            return kResultOk;
        }
        if wanted == MAPPING.map(byte) || wanted == BROKEN_MAPPING.map(byte) {
            if iid != IEditController::IID {
                return kResultFalse;
            }
            let mapping = Mapping { broken: wanted == BROKEN_MAPPING.map(byte) };
            // SAFETY: the host passes a slot for the object, valid for the call; the one reference
            // `into_raw` hands over is the host's, which its release gives back.
            unsafe { *obj = ComWrapper::new(mapping).to_com_ptr::<IEditController>().map_or(std::ptr::null_mut(), |p| p.into_raw().cast()) };
            return kResultOk;
        }
        let (instrument, controller) = match wanted {
            w if w == SYNTH.map(byte) => (true, Some(CONTROLLER)),
            w if w == HALF.map(byte) => (false, None),
            w if w == LARGE.map(byte) => (true, Some(LARGE_CONTROLLER)),
            w if w == FAILING.map(byte) => (true, Some(FAILING_CONTROLLER)),
            w if w == STATELESS.map(byte) => (true, Some(STATELESS_CONTROLLER)),
            w if w == BROKEN_PARAMS.map(byte) => (false, Some(CRASHING_CONTROLLER)),
            w if w == MAPPED.map(byte) => (true, Some(MAPPING)),
            w if w == BROKEN.map(byte) => (true, Some(BROKEN_MAPPING)),
            w if w == KIT.map(byte) => (true, None),
            w if w == SIDECHAINED.map(byte) || w == MONITOR.map(byte) => (false, None),
            _ => return kInvalidArgument,
        };
        let mut stand = Stand::naming(instrument, false, controller);
        match wanted {
            w if w == KIT.map(byte) => stand.buses = (0, 17),
            w if w == SIDECHAINED.map(byte) => stand.buses = (2, 1),
            w if w == MONITOR.map(byte) => stand.buses = (2, 2),
            _ => {}
        }
        let stand = ComWrapper::new(stand);
        let made: Option<*mut c_void> = if iid == IComponent::IID {
            stand.to_com_ptr::<IComponent>().map(|p| p.into_raw().cast())
        } else if iid == IPluginBase::IID {
            stand.to_com_ptr::<IPluginBase>().map(|p| p.into_raw().cast())
        } else {
            None
        };
        match made {
            Some(made) => {
                unsafe { *obj = made };
                kResultOk
            }
            None => kResultFalse,
        }
    }
}

/// A factory that takes a host context, noting what it is asked and in which order. One that
/// crashes does so as it is told the host.
struct Factory3 {
    inner: Factory,
    log: Arc<Mutex<Vec<String>>>,
    crash: bool,
}

impl Class for Factory3 {
    type Interfaces = (IPluginFactory3,);
}

impl IPluginFactoryTrait for Factory3 {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        // SAFETY: the host's pointer, handed on as it came to the factory this one wraps.
        unsafe { self.inner.getFactoryInfo(info) }
    }
    unsafe fn countClasses(&self) -> int32 {
        self.log.lock().unwrap().push("classes".into());
        // SAFETY: a call with no arguments to the factory this one wraps.
        unsafe { self.inner.countClasses() }
    }
    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        // SAFETY: the host's arguments, handed on as they came to the factory this one wraps.
        unsafe { self.inner.getClassInfo(index, info) }
    }
    unsafe fn createInstance(&self, cid: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        // SAFETY: the host's arguments, handed on as they came to the factory this one wraps.
        unsafe { self.inner.createInstance(cid, iid, obj) }
    }
}

impl IPluginFactory2Trait for Factory3 {
    unsafe fn getClassInfo2(&self, _index: int32, _info: *mut PClassInfo2) -> tresult {
        kResultFalse
    }
}

impl IPluginFactory3Trait for Factory3 {
    unsafe fn getClassInfoUnicode(&self, _index: int32, _info: *mut PClassInfoW) -> tresult {
        kResultFalse
    }
    unsafe fn setHostContext(&self, context: *mut FUnknown) -> tresult {
        if self.crash {
            // SAFETY: none, on purpose: an access violation, as a plugin with a bug makes one, for
            // the guard to catch. Only the test that runs where calls are guarded asks for it.
            unsafe { (16 as *mut u8).write_volatile(1) };
        }
        let mut name = [0u16; 128];
        // SAFETY: `context` is null or the host's object, alive for this call; `getName` fills the
        // 128 characters of `name` it is handed.
        let asked =
            unsafe { ComRef::from_raw(context) }.and_then(|c| c.cast::<IHostApplication>()).is_some_and(|host| unsafe { host.getName(&mut name) } == kResultOk);
        let name = String::from_utf16_lossy(&name[..name.iter().position(|u| *u == 0).unwrap_or(0)]);
        self.log.lock().unwrap().push(if asked { format!("host {name}") } else { "no host".into() });
        kResultOk
    }
}

/// The stand-ins as the bundle `stand.vst3`, kept loaded by the returned handle.
fn module() -> Arc<Module> {
    let factory: ComPtr<IPluginFactory> = ComWrapper::new(Factory { noted: false, crashes: false }).to_com_ptr().unwrap();
    let module = Module::with_factory(factory, Path::new("stand.vst3"), None).unwrap();
    remember(&module);
    module
}

fn copy(cid: &TUID, state: &[u8]) -> Box<dyn Played> {
    load(Path::new("stand.vst3"), &hex(&cid.map(|b| b as std::ffi::c_char)), state, 48000.0, 512).unwrap()
}

#[test]
fn the_audio_classes_are_listed_by_their_ids() {
    let module = module();
    let ids: Vec<&str> = module.plugins.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "0102030405060708090A0B0C0D0E0F10",
            "100F0E0D0C0B0A090807060504030201",
            "09090909090909090909090909090909",
            "05050505050505050505050505050505",
            "03030303030303030303030303030303"
        ]
    );
}

#[test]
#[cfg(guarded)]
fn an_instrument_whose_midi_mapping_crashes_does_not_load() {
    let _module = module();
    let made = load(Path::new("stand.vst3"), &hex(&BROKEN.map(|b| b as std::ffi::c_char)), &[], 48000.0, 512);
    let error = made.err().unwrap();
    assert!(error.contains("was stopped after"), "{error}");
    // The crashed copy is left as it is: nothing lets go of what it holds outside the guard.
    assert!(!BROKEN_RELEASED.load(Ordering::SeqCst));
}

#[test]
fn the_pitch_wheel_and_channel_pressure_reach_the_parameters_its_midi_mapping_names() {
    let _module = module();
    let mut mapped = copy(&MAPPED, &[]);
    let (mut l, mut r) = (vec![0.0; 32], vec![0.0; 32]);
    let touch = |at, vel, touch| Note { at, key: 0, vel, note_id: -1, touch };
    let notes = [
        Note { at: 0, key: 60, vel: 1.0, note_id: 0, touch: Touch::Key },
        touch(8, 0.5, Touch::Bend),
        touch(16, 0.25, Touch::ChannelPressure),
        touch(24, -1.0, Touch::Bend),
        // Past the block: not handed over.
        touch(40, 1.0, Touch::Bend),
    ];
    mapped.process(&notes, &Transport::default(), &mut l, &mut r);
    assert_eq!(CHANGED.with_borrow(Clone::clone), [(BEND, 8, 0.75), (BEND, 24, 0.0), (PRESSURE, 16, 0.25)]);
    // The notes still play beside them.
    assert!(l.iter().all(|x| *x == 0.5));
    // More wheel moves than a block holds points for: it still ends where the wheel did.
    let moves: Vec<Note> = (0..32).map(|i| touch(i, if i == 31 { 1.0 } else { 0.0 }, Touch::Bend)).collect();
    mapped.process(&moves, &Transport::default(), &mut l, &mut r);
    let points = CHANGED.with_borrow(Clone::clone);
    assert_eq!((points.len(), points.last()), (16, Some(&(BEND, 31, 1.0))));
    assert!(points.iter().all(|(id, ..)| *id == BEND));
    assert!(points.windows(2).all(|w| w[0].1 < w[1].1));
}

#[test]
fn an_instrument_without_a_midi_mapping_plays_its_notes_and_is_not_handed_the_wheel() {
    let _module = module();
    // The synth's controller has parameters, but no MIDI mapping.
    let mut synth = copy(&SYNTH, &[]);
    let (mut l, mut r) = (vec![1.0; 64], vec![1.0; 64]);
    let notes = [
        Note { at: 5, key: 0, vel: 1.0, note_id: -1, touch: Touch::Bend },
        Note { at: 10, key: 60, vel: 1.0, note_id: 0, touch: Touch::Key },
        Note { at: 20, key: 0, vel: 0.8, note_id: -1, touch: Touch::ChannelPressure },
        Note { at: 30, key: 60, vel: 0.0, note_id: 0, touch: Touch::Key },
    ];
    // Something to be replaced, so that an empty list is what the block handed it.
    CHANGED.with_borrow_mut(|changed| *changed = vec![(0, 0, 0.0)]);
    synth.process(&notes, &Transport::default(), &mut l, &mut r);
    assert_eq!((l[9], l[10], l[29], l[30]), (0.0, 0.5, 0.5, 0.0));
    assert_eq!(CHANGED.with_borrow(Clone::clone), []);
}

/// A bundle's binary, as a stand-in: notes in [`RELEASED`] when it is told it goes and when it is
/// closed.
struct Closing;

impl Binary for Closing {
    fn exit(&self) {
        RELEASED.lock().unwrap().push("exit");
    }
}

impl Drop for Closing {
    fn drop(&mut self) {
        RELEASED.lock().unwrap().push("closed");
    }
}

#[test]
fn a_bundle_is_told_it_goes_and_closed_only_once_its_factory_is_released() {
    let _noting = NOTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    RELEASED.lock().unwrap().clear();
    let factory: ComPtr<IPluginFactory> = ComWrapper::new(Factory { noted: true, crashes: false }).to_com_ptr().unwrap();
    let module = Module::with_factory(factory, Path::new("closing.vst3"), Some(Box::new(Closing))).unwrap();
    assert!(RELEASED.lock().unwrap().is_empty());
    assert_eq!(Module::close(module), Ok(()));
    assert_eq!(*RELEASED.lock().unwrap(), ["factory", "exit", "closed"]);
}

#[test]
#[cfg(guarded)]
fn a_bundle_that_crashes_as_its_factory_is_released_says_so_and_stays_loaded() {
    let _noting = NOTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    RELEASED.lock().unwrap().clear();
    let factory: ComPtr<IPluginFactory> = ComWrapper::new(Factory { noted: true, crashes: true }).to_com_ptr().unwrap();
    let module = Module::with_factory(factory, Path::new("brittle.vst3"), Some(Box::new(Closing))).unwrap();
    // What a scan is told, so it leaves the bundle out.
    let error = Module::close(module).unwrap_err();
    assert!(error.contains("crashed"), "{error}");
    // Its code is not called again: it is neither told it goes nor closed.
    assert!(RELEASED.lock().unwrap().is_empty(), "{:?}", RELEASED.lock().unwrap());
}

#[test]
#[cfg(guarded)]
fn a_scan_leaves_out_a_bundle_that_crashes_as_it_is_let_go() {
    use crate::scan::{read_answer, reply, scan_files, vst3_found};
    let _noting = NOTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = std::env::temp_dir().join(format!("loopcraft-brittle-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (file, cache) = (dir.join("brittle.vst3"), dir.join("plugins.json"));
    std::fs::write(&file, b"stands for the bundle").unwrap();
    // What the scanning process does with the file and prints, as the app reads it.
    let look = |path: &Path| {
        let factory: ComPtr<IPluginFactory> = ComWrapper::new(Factory { noted: false, crashes: true }).to_com_ptr().unwrap();
        let module = Module::with_factory(factory, path, Some(Box::new(Closing)))?;
        assert!(!module.plugins.is_empty(), "it lists its classes before it goes");
        read_answer(&reply(vst3_found(module, &path.to_string_lossy())))
    };
    let (found, skipped) = scan_files(look, vec![file.clone()], Some(&cache));
    assert!(found.is_empty(), "{found:?}");
    assert!(matches!(&skipped[..], [why] if why.contains("crashed")), "{skipped:?}");
    // And so it is cached: why it was left out, and none of the classes it listed.
    let kept: serde_json::Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
    let entry = &kept["entries"][0];
    assert_eq!(entry["error"].as_str(), Some(skipped[0].as_str()));
    assert_eq!(entry["found"].as_array().map(Vec::len), Some(0), "{entry}");
    // The next scan reports it from the cache, without loading it again.
    let (found, again) = scan_files(|_| panic!("looked at again"), vec![file], Some(&cache));
    assert!(found.is_empty() && again == skipped, "{found:?} {again:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_copy_that_goes_lets_its_processor_go_before_its_component() {
    let _module = module();
    let _noting = NOTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    RELEASED.lock().unwrap().clear();
    let mut split = copy(&SPLIT, &[]);
    let (mut l, mut r) = (vec![0.5f32; 32], vec![0.5f32; 32]);
    split.process(&[], &Transport::default(), &mut l, &mut r);
    assert!(l.iter().chain(&r).all(|x| (*x - 0.25).abs() < 1e-6));
    assert!(RELEASED.lock().unwrap().is_empty());
    drop(split);
    assert_eq!(*RELEASED.lock().unwrap(), ["processor", "component"]);
}

#[test]
fn the_last_copy_to_go_lets_its_plugin_go_before_its_bundle() {
    let _noting = NOTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    RELEASED.lock().unwrap().clear();
    let factory: ComPtr<IPluginFactory> = ComWrapper::new(Factory { noted: true, crashes: false }).to_com_ptr().unwrap();
    let module = Module::with_factory(factory, Path::new("last.vst3"), None).unwrap();
    remember(&module);
    let split = load(Path::new("last.vst3"), &hex(&SPLIT.map(|b| b as std::ffi::c_char)), &[], 48000.0, 512).unwrap();
    // The copy holds the bundle on its own now.
    drop(module);
    assert!(RELEASED.lock().unwrap().is_empty());
    drop(split);
    assert_eq!(*RELEASED.lock().unwrap(), ["processor", "component", "factory"]);
}

#[test]
fn class_id_bytes_with_the_high_bit_set_read_as_themselves() {
    let cid: TUID = [0xFF, 0x80, 0x7F, 0, 1, 0xFE, 0xAB, 0xCD, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x81_u8].map(|b| b as std::ffi::c_char);
    assert_eq!(hex(&cid), "FF807F0001FEABCD1020304050607081");
    assert_eq!(cid.map(byte)[..2], [0xFF, 0x80]);
}

#[test]
fn an_instrument_plays_its_notes_at_their_frames_and_keeps_its_state() {
    let _module = module();
    let mut gain = vec![b'L', b'C', b'V', b'3', 4, 0, 0, 0];
    gain.extend(0.25f32.to_le_bytes());
    let mut synth = copy(&SYNTH, &gain);
    super::tests::check_staggered_releases(&mut *synth);
    assert_eq!(synth.save(), Some(gain));
    assert!(synth.handle() >= 1 << 62);
}

/// More state than one may be, the component's or its controller's alone, is no state at all.
#[test]
fn a_state_too_large_is_not_saved_in_part_and_says_so() {
    let _module = module();
    let of = |gain: f32| [&b"LCV3\x04\0\0\0"[..], &gain.to_le_bytes()].concat();
    for (cid, gain, fits) in [(&SYNTH, 0.25, true), (&SYNTH, 1000.0, false), (&LARGE, 0.25, false)] {
        let mut synth = copy(cid, &of(gain));
        assert_eq!((synth.save(), synth.too_large()), (fits.then(|| of(gain)), !fits), "gain {gain}");
    }
}

/// A controller that fails to give its state gives no state at all, not the component's alone in
/// place of the whole one last saved, and says it failed; one that has none of its own is no failure.
#[test]
fn a_state_its_controller_fails_to_give_is_not_saved_in_part() {
    let _module = module();
    let own = [&b"LCV3\x04\0\0\0"[..], &0.25f32.to_le_bytes()].concat();
    let whole = [&own[..], b"theirs"].concat();
    let mut failing = copy(&FAILING, &whole);
    assert_eq!((failing.save(), failing.too_large(), failing.failed()), (None, false, true));
    let mut stateless = copy(&STATELESS, &whole);
    assert_eq!((stateless.save(), stateless.failed()), (Some(own), false));
}

#[test]
fn export_negotiates_double_precision_and_retries_a_realtime_only_effect() {
    let _module = module();
    let id = hex(&HALF.map(|b| b as std::ffi::c_char));
    WIDE_ONLY.set(true);
    for (realtime, mode) in [(false, ProcessModes_::kOffline), (true, ProcessModes_::kRealtime)] {
        REALTIME_ONLY.set(realtime);
        let mut plugin = crate::vst3::load_routed(Path::new("stand.vst3"), &id, &[], 48000.0, 512, 1, true).unwrap();
        assert_eq!(SETUP.get(), Some((i64::from(mode) as i32, i64::from(SymbolicSampleSizes_::kSample64) as i32)));
        let (mut l, mut r) = ([0.75; 7], [-0.5; 7]);
        plugin.process(&[], &Transport::default(), &mut l, &mut r);
        assert_eq!(l, [0.375; 7]);
        assert_eq!(r, [-0.25; 7]);
    }
    WIDE_ONLY.set(false);
    REALTIME_ONLY.set(false);
}

#[test]
fn an_effect_works_on_what_it_is_handed_and_says_how_late_it_is() {
    let _module = module();
    let mut half = copy(&HALF, &[]);
    // Twice: each block hands it the changes it reports anew, empty.
    for _ in 0..2 {
        let (mut l, mut r) = (vec![0.8f32; 32], vec![-0.4f32; 32]);
        half.process(&[], &Transport::default(), &mut l, &mut r);
        assert!(l.iter().all(|x| (*x - 0.4).abs() < 1e-6) && r.iter().all(|x| (*x + 0.2).abs() < 1e-6));
    }
    assert_eq!(half.latency(), LATE as usize);
}

#[test]
fn key_and_extra_output_are_independent_and_last_one_block() {
    let _module = module();
    let mut monitor = copy(&MONITOR, &[]);
    let (mut l, mut r) = ([0.0; 4], [0.0; 4]);
    let key = [[0.25, 0.0, -0.5, 0.0], [0.0, 0.5, 0.0, -0.25]];
    assert!(monitor.output(1).is_none());
    monitor.process_effect(&Transport::default(), &mut l, &mut r, [&key[0], &key[1]]);
    assert_eq!([l, r], key);
    assert_eq!(monitor.output(1).unwrap(), [key[1].as_slice(), key[0].as_slice()]);
    assert!(monitor.output(0).is_none() && monitor.output(2).is_none());
    monitor.process(&[], &Transport::default(), &mut l[..2], &mut r[..2]);
    assert_eq!(monitor.output(1).unwrap(), [&[0.0; 2][..], &[0.0; 2][..]]);
}

#[test]
fn a_linked_parameter_accepts_only_live_automatable_edits() {
    let _module = module();
    let mut synth = copy(&SYNTH, &[]);
    let send = synth.control().unwrap();
    assert!(send(LEVEL, 0.5).is_err());
    assert!(send(GAIN, f32::NAN).is_err());
    send(GAIN, 0.1).unwrap();
    send(GAIN, 0.75).unwrap();
    let (mut l, mut r) = ([0.0; 8], [0.0; 8]);
    synth.process(&[], &Transport::default(), &mut l, &mut r);
    CHANGED.with_borrow(|changes| assert_eq!(changes.as_slice(), &[(GAIN, 0, 0.75)]));
    synth.process(&[], &Transport::default(), &mut l, &mut r);
    CHANGED.with_borrow(|changes| assert!(changes.is_empty()));
    drop(synth);
    assert!(send(GAIN, 0.2).is_err());
}

#[test]
fn a_plugin_with_more_buses_than_are_played_is_handed_every_one() {
    let _module = module();
    // Seventeen outputs, more than the host once read.
    let mut kit = copy(&KIT, &[]);
    let (mut l, mut r) = (vec![0.0f32; 32], vec![0.0f32; 32]);
    kit.process(&[Note { at: 0, key: 60, vel: 1.0, note_id: 0, touch: Touch::Key }], &Transport::default(), &mut l, &mut r);
    assert!(l.iter().chain(&r).all(|x| *x > 0.0), "the kit played its note");
    // A sidechain nobody feeds: silence each block, though the effect wrote over it in the last.
    let mut ducked = copy(&SIDECHAINED, &[]);
    for block in 0..2 {
        let (mut l, mut r) = (vec![0.8f32; 32], vec![-0.4f32; 32]);
        ducked.process(&[], &Transport::default(), &mut l, &mut r);
        assert!(l.iter().zip(&r).all(|(a, b)| a.abs() < 0.8 && b.abs() < 0.4), "the effect worked on its input in block {block}");
    }
}

#[test]
#[allow(clippy::unnecessary_cast)] // C enum is u32 on Unix, i32 on Windows MSVC.
fn a_plugin_is_told_where_the_song_is() {
    use ProcessContext_::StatesAndFlags_ as flag;
    let _module = module();
    let mut half = copy(&HALF, &[]);
    let (mut l, mut r) = (vec![0.0f32; 32], vec![0.0f32; 32]);
    // Playing at 90 BPM in 3/4, a quarter note into the fourth bar (its first beat at 9 quarters).
    let at = Transport {
        playing: true,
        tempo: 90.0,
        beats: 3,
        unit: 4,
        quarters: 10.0,
        bar_start: 9.0,
        bar: 3,
        seconds: 10.0 * 60.0 / 90.0,
        samples: 320_000,
        cycle: None,
    };
    half.process(&[], &at, &mut l, &mut r);
    let Some(told) = TOLD.with(Cell::get) else { panic!("a process context is handed over") };
    let known = (flag::kTempoValid | flag::kTimeSigValid | flag::kProjectTimeMusicValid | flag::kBarPositionValid) as u32;
    assert_eq!(told.state, known | flag::kPlaying as u32);
    assert_eq!((told.sampleRate, told.tempo, told.timeSigNumerator, told.timeSigDenominator), (48000.0, 90.0, 3, 4));
    assert_eq!((told.projectTimeMusic, told.barPositionMusic, told.projectTimeSamples), (10.0, 9.0, 320_000));
    assert_eq!(told.state & flag::kContTimeValid as u32, 0, "no clock but the song's is told");
    let cycling = (flag::kCycleActive | flag::kCycleValid) as u32;
    assert_eq!((told.state & cycling, told.cycleStartMusic, told.cycleEndMusic), (0, 0.0, 0.0), "no loop");

    // Going round a loop over the third and fourth bars: told, in quarter notes, as bounds to go by.
    let cycle = Cycle { start: 6.0, end: 12.0, start_seconds: 4.0, end_seconds: 8.0 };
    half.process(&[], &Transport { cycle: Some(cycle), ..at }, &mut l, &mut r);
    let Some(told) = TOLD.with(Cell::get) else { panic!("a process context is handed over") };
    assert_eq!(told.state, known | flag::kPlaying as u32 | cycling);
    assert_eq!((told.cycleStartMusic, told.cycleEndMusic), (6.0, 12.0));

    // Stopped, and with what makes no sense in it: told as standing still, never as a nonsense time.
    let broken = Transport { tempo: f64::NAN, quarters: f64::INFINITY, seconds: f64::NAN, samples: -5, beats: 0, unit: 0, ..Transport::default() };
    half.process(&[], &broken, &mut l, &mut r);
    let Some(told) = TOLD.with(Cell::get) else { panic!("a process context is handed over") };
    assert_eq!(told.state, known, "not playing");
    assert_eq!((told.tempo, told.projectTimeMusic, told.projectTimeSamples, told.timeSigNumerator, told.timeSigDenominator), (120.0, 0.0, 0, 1, 1));
}

#[test]
fn a_plugin_lists_the_parameters_its_controller_tells() {
    let _module = module();
    let synth = copy(&SYNTH, &[]);
    // Each default 0.25 of the controller's 0..1; the gain's units are its square, twice over.
    let param = |id, name: &str, max, default, steps| Param { id, name: name.into(), min: 0.0, max, default, normal_default: 0.25, steps, automatable: true };
    let level = Param { automatable: false, ..param(LEVEL, "Level", 1.0, 0.25, 0) };
    assert_eq!(synth.params(), vec![param(GAIN, "Gain", 2.0, 0.125, 0), param(MODE, "Mode", 4.0, 1.0, 4), level]);
    assert!(copy(&HALF, &[]).params().is_empty(), "a plugin with no controller has none");
}

#[test]
fn a_parameter_change_reaches_the_processor_at_its_frame_and_only_in_its_block() {
    let _module = module();
    let mut synth = copy(&SYNTH, &[]);
    let note = [Note { at: 0, key: 60, vel: 1.0, note_id: 0, touch: Touch::Key }];
    // The gain to its top at frame 10; the mode one past the block's end lands on its last frame;
    // the hidden, read-only and unknown parameters are not sent. Each change is a jump: the value
    // it comes from (0.25 as the controller said) holds to the frame before.
    synth.automate(&[
        Change { id: GAIN, at: 10, value: 1.0 },
        Change { id: HIDDEN, at: 11, value: 1.0 },
        Change { id: LEVEL, at: 12, value: 1.0 },
        Change { id: 99, at: 13, value: 1.0 },
        Change { id: MODE, at: 40, value: 0.5 },
    ]);
    let (mut l, mut r) = (vec![0.0; 32], vec![0.0; 32]);
    synth.process(&note, &Transport::default(), &mut l, &mut r);
    assert_eq!((l[9], l[10]), (0.5, 2.0), "the gain changed at its frame");
    assert_eq!(CHANGED.with_borrow(Clone::clone), vec![(GAIN, 9, 0.25), (GAIN, 10, 1.0), (MODE, 30, 0.25), (MODE, 31, 0.5)]);
    synth.process(&[], &Transport::default(), &mut l, &mut r);
    assert!(CHANGED.with_borrow(Vec::is_empty), "a change is for its block only");
}

#[test]
fn a_parameter_changed_more_often_than_its_queue_holds_ends_at_its_last_value() {
    let _module = module();
    let mut synth = copy(&SYNTH, &[]);
    let note = [Note { at: 0, key: 60, vel: 1.0, note_id: 0, touch: Touch::Key }];
    let changes: Vec<Change> = (0..32).map(|at| Change { id: GAIN, at, value: (at + 1) as f32 / 32.0 }).collect();
    synth.automate(&changes);
    let (mut l, mut r) = (vec![0.0; 32], vec![0.0; 32]);
    synth.process(&note, &Transport::default(), &mut l, &mut r);
    assert_eq!(CHANGED.with_borrow(|changed| changed.last().copied()), Some((GAIN, 31, 1.0)));
    assert_eq!(l[31], 2.0, "the block ends at the gain last sent");
}

#[test]
fn separate_jumps_past_what_a_queue_holds_keep_their_frames() {
    let _module = module();
    let mut synth = copy(&SYNTH, &[]);
    // Nine jumps three frames apart, two points each: the queue holds sixteen, so the eighth gives
    // way to the ninth, which still jumps from the seventh's value on its own frame.
    let changes: Vec<Change> = (0..9).map(|k| Change { id: GAIN, at: 2 + 3 * k, value: (k + 1) as f32 / 10.0 }).collect();
    synth.automate(&changes);
    let (mut l, mut r) = (vec![0.0; 32], vec![0.0; 32]);
    synth.process(&[], &Transport::default(), &mut l, &mut r);
    let value = |k: u32| f64::from((k + 1) as f32 / 10.0);
    let mut expected = vec![];
    let mut was = 0.25;
    for k in (0..7).chain([8]) {
        let at = (2 + 3 * k) as i32;
        expected.extend([(GAIN, at - 1, was), (GAIN, at, value(k))]);
        was = value(k);
    }
    assert_eq!(CHANGED.with_borrow(Clone::clone), expected);
}

#[test]
fn a_second_change_on_a_frame_leaves_the_value_before_it_alone() {
    let _module = module();
    let mut synth = copy(&SYNTH, &[]);
    // Two at frame 10, and two past the end that both land on the last frame.
    synth.automate(&[
        Change { id: GAIN, at: 10, value: 0.5 },
        Change { id: GAIN, at: 10, value: 1.0 },
        Change { id: MODE, at: 40, value: 0.5 },
        Change { id: MODE, at: 50, value: 1.0 },
    ]);
    let (mut l, mut r) = (vec![0.0; 32], vec![0.0; 32]);
    synth.process(&[], &Transport::default(), &mut l, &mut r);
    assert_eq!(CHANGED.with_borrow(Clone::clone), vec![(GAIN, 9, 0.25), (GAIN, 10, 1.0), (MODE, 30, 0.25), (MODE, 31, 1.0)]);
}

#[test]
#[cfg(guarded)]
fn a_plugin_whose_controller_crashes_telling_its_parameters_does_not_load() {
    let _module = module();
    let made = load(Path::new("stand.vst3"), &hex(&BROKEN_PARAMS.map(|b| b as std::ffi::c_char)), &[], 48000.0, 512);
    let error = made.err().unwrap();
    assert!(error.contains("was stopped after"), "{error}");
    // The crashed copy is left as it is: nothing lets go of what it holds outside the guard.
    assert!(!BROKEN_RELEASED.load(Ordering::SeqCst));
}

#[test]
fn a_factory_is_told_the_host_before_it_is_asked_for_its_classes() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let factory: ComPtr<IPluginFactory> =
        ComWrapper::new(Factory3 { inner: Factory { noted: false, crashes: false }, log: log.clone(), crash: false }).to_com_ptr().unwrap();
    let module = Module::with_factory(factory, Path::new("told.vst3"), None).unwrap();
    assert!(module.plugins.iter().any(|class| class.name == "Synth"), "the older class info is still available");
    assert_eq!(log.lock().unwrap().as_slice(), ["host LoopCraft", "classes"]);
}

#[test]
#[cfg(guarded)]
fn a_factory_that_crashes_as_it_is_told_the_host_is_left_as_it_is() {
    let _noting = NOTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    RELEASED.lock().unwrap().clear();
    let log = Arc::new(Mutex::new(Vec::new()));
    let factory: ComPtr<IPluginFactory> = ComWrapper::new(Factory3 { inner: Factory { noted: true, crashes: false }, log, crash: true }).to_com_ptr().unwrap();
    let error = Module::with_factory(factory, Path::new("crashing.vst3"), Some(Box::new(Closing))).err().unwrap();
    assert!(error.contains("crashed as it loaded"), "{error}");
    // Nothing of it is called again: its factory is not released, nor is it told it goes or closed.
    assert!(RELEASED.lock().unwrap().is_empty());
}

/// A file standing for a bundle in a folder of its own, and the same file by another path: through
/// a folder beside it and back.
fn two_ways_to(name: &str) -> (std::path::PathBuf, [std::path::PathBuf; 2]) {
    let dir = std::env::temp_dir().join(format!("loopcraft-{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("beside")).unwrap();
    std::fs::write(dir.join("one.vst3"), b"stands for the bundle").unwrap();
    let paths = [dir.join("one.vst3"), dir.join("beside").join("..").join("one.vst3")];
    assert_ne!(paths[0], paths[1]);
    (dir, paths)
}

#[test]
fn a_bundle_is_shared_however_its_path_is_written() {
    let (dir, [path, other]) = two_ways_to("shared");
    let load = || Module::with_factory(ComWrapper::new(Factory { noted: false, crashes: false }).to_com_ptr().unwrap(), &path, None);
    let module = Module::open_with(&path, load).unwrap();
    let again = Module::open_with(&other, || panic!("loaded again")).unwrap();
    assert!(Arc::ptr_eq(&module, &again));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn two_names_for_a_folder_are_one_bundle_only_when_the_same_library_loads() {
    let dir = std::env::temp_dir().join(format!("loopcraft-names-{}", std::process::id()));
    let inside = dir.join("one.vst3").join("Contents").join(format!("{}-linux", std::env::consts::ARCH));
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir_all(dir.join("beside")).unwrap();
    // The folder has a library for each of two of its names: a bundle's is the one named as it is.
    for name in ["one", "two"] {
        std::fs::write(inside.join(name).with_extension("so"), b"stands for the library").unwrap();
    }
    let (one, two, beside) = (dir.join("one.vst3"), dir.join("two.vst3"), dir.join("beside").join("one.vst3"));
    for link in [&two, &beside] {
        std::os::unix::fs::symlink(&one, link).unwrap();
    }
    let load = |path: &Path| Module::with_factory(ComWrapper::new(Factory { noted: false, crashes: false }).to_com_ptr().unwrap(), path, None);
    let first = Module::open_with(&one, || load(&one)).unwrap();
    assert!(Arc::ptr_eq(&first, &Module::open_with(&beside, || panic!("loaded again")).unwrap()));
    assert!(!Arc::ptr_eq(&first, &Module::open_with(&two, || load(&two)).unwrap()));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_crashed_bundle_keeps_the_host_its_factory_was_told_of() {
    let _noting = NOTING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // How many hold the host once the bundle is let go, this test being one.
    let holding = |crashed: u32| {
        let factory: ComPtr<IPluginFactory> = ComWrapper::new(Factory { noted: false, crashes: false }).to_com_ptr().unwrap();
        let module = Module::with_factory(factory, Path::new("keeping.vst3"), Some(Box::new(Closing))).unwrap();
        let host = module.host.to_com_ptr::<IHostApplication>().unwrap();
        module.crashed.store(crashed, Ordering::Release);
        assert_eq!(Module::close(module).is_err(), crashed != 0);
        let host = host.as_ptr().cast::<FUnknown>();
        // SAFETY: a reference of the test's own, taken and given back.
        unsafe {
            FUnknown::add_ref(host);
            FUnknown::release(host)
        }
    };
    assert!(holding(1) > holding(0), "a factory left loaded may still call its host");
}

#[test]
#[cfg(guarded)]
fn a_bundle_that_crashed_as_it_loaded_is_not_loaded_again() {
    let (dir, [path, other]) = two_ways_to("twice");
    let loads = Cell::new(0);
    let load = || {
        loads.set(loads.get() + 1);
        let crashing = Factory3 { inner: Factory { noted: false, crashes: false }, log: Arc::default(), crash: true };
        Module::with_factory(ComWrapper::new(crashing).to_com_ptr().unwrap(), &path, None)
    };
    let first = Module::open_with(&path, load).err().unwrap();
    assert!(first.contains("crashed as it loaded"), "{first}");
    // By the same path or another to the same file, it says why the first load failed.
    for path in [&path, &other] {
        assert_eq!(Module::open_with(path, load).err().as_ref(), Some(&first));
    }
    assert_eq!(loads.get(), 1, "the bundle's code runs only the once");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "fills tens of megabytes")]
fn an_attribute_list_refuses_what_would_take_it_past_its_limits_and_keeps_what_it_had() {
    use vst3::Steinberg::Vst::{IAttributeList, IAttributeListTrait, IHostApplication, IHostApplicationTrait, IMessage, IMessageTrait};
    use vst3::Steinberg::kOutOfMemory;
    let host = ComWrapper::new(crate::vst3::Host);
    let host = host.as_com_ref::<IHostApplication>().unwrap();
    let id = |iid: &[u8; 16]| -> TUID { iid.map(|b| b as std::ffi::c_char) };
    let (mut cid, mut iid, mut obj) = (id(&IMessage::IID), id(&IMessage::IID), std::ptr::null_mut());
    // SAFETY: the host's own calls, as a plugin makes them, with buffers that outlive them.
    unsafe {
        assert_eq!(host.createInstance(&mut cid, &mut iid, &mut obj), kResultOk);
        let message = ComPtr::from_raw(obj.cast::<IMessage>()).unwrap();
        let list = ComRef::<IAttributeList>::from_raw(message.getAttributes()).unwrap();
        let read = |key: &std::ffi::CStr| {
            let mut text = [0_u16; 8];
            (list.getString(key.as_ptr(), text.as_mut_ptr(), 16), text)
        };
        let before: Vec<u16> = "kept".encode_utf16().chain([0]).collect();

        // Text with no end within the limit, whose last two units are a surrogate pair across it:
        // refused whole, and the text before stays.
        assert_eq!(list.setString(c"name".as_ptr(), before.as_ptr()), kResultOk);
        let mut long: Vec<u16> = "a".repeat((1 << 19) - 1).encode_utf16().collect();
        long.extend("😀".encode_utf16());
        long.push(0);
        assert_eq!(list.setString(c"name".as_ptr(), long.as_ptr()), kOutOfMemory);
        assert_eq!(read(c"name"), (kResultOk, [107, 101, 112, 116, 0, 0, 0, 0]), "the text before is kept");

        // An id longer than ids go is refused, by a list and by a message.
        let long_id = std::ffi::CString::new("k".repeat(1025)).unwrap();
        assert_eq!(list.setInt(long_id.as_ptr(), 1), kInvalidArgument);
        message.setMessageID(c"Engine".as_ptr());
        message.setMessageID(long_id.as_ptr());
        assert_eq!(std::ffi::CStr::from_ptr(message.getMessageID()), c"Engine", "the id before is kept");

        // A list holds 64 MiB in all: what would take it past is refused before it is read (this
        // pointer has nothing behind it), and what it holds stays.
        let big = vec![1_u8; 40 << 20];
        assert_eq!(list.setBinary(c"a".as_ptr(), big.as_ptr().cast(), big.len() as u32), kResultOk);
        let dangling = std::ptr::NonNull::<u8>::dangling().as_ptr().cast();
        assert_eq!(list.setBinary(c"b".as_ptr(), dangling, 30 << 20), kOutOfMemory);
        let (mut data, mut size) = (std::ptr::null(), 0_u32);
        assert_eq!(list.getBinary(c"b".as_ptr(), &mut data, &mut size), kResultFalse);
        assert_eq!(list.getBinary(c"a".as_ptr(), &mut data, &mut size), kResultOk);
        assert_eq!(size as usize, big.len());
        assert_eq!(read(c"name").0, kResultOk);
        // Replacing a value counts the new one in place of the old.
        let smaller = vec![2_u8; 50 << 20];
        assert_eq!(list.setBinary(c"a".as_ptr(), smaller.as_ptr().cast(), smaller.len() as u32), kResultOk);
    }
}

#[test]
#[cfg_attr(miri, ignore = "fills tens of megabytes")]
fn an_attribute_list_counts_the_slots_it_grows_against_its_limit() {
    use vst3::Steinberg::Vst::IAttributeListTrait;
    use vst3::Steinberg::kOutOfMemory;
    let list = ComWrapper::new(crate::vst3::Attributes::default());
    // One value takes nearly all of the list's room; small ones then fill it, slots and all, until
    // the next would not fit.
    let big = vec![0_u8; crate::vst3::LIST_BUDGET - 4096];
    // SAFETY: the list's own calls, with C strings and a buffer that outlive them.
    unsafe {
        assert_eq!(list.setBinary(c"big".as_ptr(), big.as_ptr().cast(), big.len() as u32), kResultOk);
        let mut refused = 0;
        for i in 0..400 {
            let key = std::ffi::CString::new(format!("n{i}")).unwrap();
            if list.setInt(key.as_ptr(), i) == kOutOfMemory {
                refused += 1;
            }
            assert!(list.retained() <= crate::vst3::LIST_BUDGET, "the list holds {} after value {i}", list.retained());
        }
        assert!(refused > 0, "the room ran out");
        // A value set again needs no new slot.
        assert_eq!(list.setInt(c"n0".as_ptr(), 7), kResultOk);
    }
}

#[test]
fn a_plugin_makes_messages_through_the_host_and_reads_back_what_it_put_in_them() {
    use std::mem::MaybeUninit;
    use vst3::Steinberg::Vst::{IAttributeList, IAttributeListTrait, IHostApplication, IHostApplicationTrait, IMessage, IMessageTrait};
    use vst3::Steinberg::kOutOfMemory;
    let host = ComWrapper::new(crate::vst3::Host);
    let host = host.as_com_ref::<IHostApplication>().unwrap();
    let id = |iid: &[u8; 16]| -> TUID { iid.map(|b| b as std::ffi::c_char) };
    // Every place the host writes to is handed over uninitialised, as plugins do.
    let make = |iid: &[u8; 16]| {
        let (mut cid, mut iid, mut obj) = (id(iid), id(iid), MaybeUninit::<*mut c_void>::uninit());
        // SAFETY: the host's own call, as a plugin makes it; `obj` is written whatever the answer.
        unsafe {
            let made = host.createInstance(&mut cid, &mut iid, obj.as_mut_ptr());
            (made, obj.assume_init())
        }
    };
    // As a separate controller tells its component something: a message, its id and its values.
    let (made, obj) = make(&IMessage::IID);
    assert_eq!(made, kResultOk, "the host made no message");
    // SAFETY: a new reference to the message the host just made.
    let message = unsafe { ComPtr::from_raw(obj.cast::<IMessage>()) }.unwrap();
    let mut blob = [0_u8; 64];
    blob[63] = 7;
    // SAFETY: the message's and its list's own calls, with C strings and buffers that outlive them.
    unsafe {
        message.setMessageID(c"Engine".as_ptr());
        let list = ComRef::from_raw(message.getAttributes()).unwrap();
        assert_eq!(list.setInt(c"voices".as_ptr(), 16), kResultOk);
        list.setInt(c"voices".as_ptr(), 32);
        list.setFloat(c"rate".as_ptr(), 48000.0);
        let name: Vec<u16> = "A😀".encode_utf16().chain([0]).collect();
        list.setString(c"name".as_ptr(), name.as_ptr());
        list.setBinary(c"shared".as_ptr(), blob.as_ptr().cast(), blob.len() as u32);
        // Too many bytes for a list: refused before they are read (this pointer has none behind
        // it), and what the id held is kept.
        let past = u32::try_from(64_usize << 20).unwrap() + 1;
        assert_eq!(list.setBinary(c"shared".as_ptr(), std::ptr::NonNull::<u8>::dangling().as_ptr().cast(), past), kOutOfMemory);
    }
    // ...and as the other half reads it.
    // SAFETY: as above; each output is read only once the host said it wrote it.
    unsafe {
        assert_eq!(std::ffi::CStr::from_ptr(message.getMessageID()), c"Engine");
        let list = ComRef::from_raw(message.getAttributes()).unwrap();
        let (mut voices, mut rate) = (MaybeUninit::<i64>::uninit(), MaybeUninit::<f64>::uninit());
        assert_eq!(list.getInt(c"voices".as_ptr(), voices.as_mut_ptr()), kResultOk);
        assert_eq!(voices.assume_init(), 32, "a value set again replaces the one before");
        assert_eq!(list.getFloat(c"rate".as_ptr(), rate.as_mut_ptr()), kResultOk);
        assert_eq!(rate.assume_init(), 48000.0);
        let mut other = MaybeUninit::<i64>::uninit();
        assert_eq!(list.getInt(c"rate".as_ptr(), other.as_mut_ptr()), kResultFalse, "a float is not read as an int");
        assert_eq!(list.getInt(c"missing".as_ptr(), other.as_mut_ptr()), kResultFalse);
        // Room for two units and the nul: the emoji's two units do not fit, and half of it is not
        // handed over.
        let mut name = [MaybeUninit::<u16>::uninit(); 3];
        assert_eq!(list.getString(c"name".as_ptr(), name.as_mut_ptr().cast(), 6), kResultOk);
        assert_eq!([name[0].assume_init(), name[1].assume_init()], ['A' as u16, 0], "text that does not fit is cut whole, and still ends");
        let (mut data, mut size) = (MaybeUninit::<*const c_void>::uninit(), MaybeUninit::<u32>::uninit());
        assert_eq!(list.getBinary(c"shared".as_ptr(), data.as_mut_ptr(), size.as_mut_ptr()), kResultOk);
        assert_eq!(std::slice::from_raw_parts(data.assume_init().cast::<u8>(), size.assume_init() as usize), &blob);
    }
    // A list on its own, which some plugins ask for; nothing else is made.
    let (made, obj) = make(&IAttributeList::IID);
    assert_eq!(made, kResultOk);
    // SAFETY: a new reference to the list the host just made.
    drop(unsafe { ComPtr::from_raw(obj.cast::<IAttributeList>()) }.unwrap());
    let (made, obj) = make(&IComponent::IID);
    assert!(made != kResultOk && obj.is_null());
}
