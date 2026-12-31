//! VST3: plugin bundles, the copies made of their plugins, and how the render plays them.
//!
//! A [`Module`] is one loaded `.vst3` file and lists the audio classes it offers. An [`Instance`]
//! is one copy: its component (the sound) and its edit controller (the parameters and the editor),
//! connected, set up and shown on the main thread ([`crate::main_thread`]); the render plays it
//! through [`Vst3`] on the audio thread, handing it its notes and the edits its editor made since
//! the last block. Guarded calls use the platform crash guard where available.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use loopcraft_audio::hosted::{Change, Control, Note, Param, Plugin as Played, Saver, Touch, Transport};
use vst3::Steinberg::Linux::{FileDescriptor, IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait, TimerInterval};
use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0, BusDirections_, BusInfo, Chord, ControllerNumbers_, CtrlNumber, Event, Event_, Event__type0, FrameRate,
    IAttributeList, IAttributeListTrait, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentHandler, IComponentHandlerTrait, IComponentTrait,
    IConnectionPoint, IConnectionPointTrait, IEditController, IEditControllerTrait, IEventList, IEventListTrait, IHostApplication, IHostApplicationTrait,
    IMessage, IMessageTrait, IMidiMapping, IMidiMappingTrait, IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait, MediaTypes_,
    NoteOffEvent, NoteOnEvent, ParamID, ParamValue, ParameterInfo, ParameterInfo_, PolyPressureEvent, ProcessContext, ProcessContext_, ProcessData,
    ProcessModes_, ProcessSetup, SpeakerArr, SpeakerArrangement, String128, SymbolicSampleSizes_, ViewType,
};
use vst3::Steinberg::{
    FIDString, FUnknown, IBStream, IBStream_, IBStreamTrait, IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewContentScaleSupport,
    IPlugViewContentScaleSupportTrait, IPlugViewTrait, IPluginBaseTrait, IPluginFactory, IPluginFactory2, IPluginFactory2Trait, IPluginFactory3,
    IPluginFactory3Trait, IPluginFactoryTrait, PClassInfo, PClassInfo2, TUID, ViewRect, int32, int64, kInvalidArgument, kNotImplemented, kOutOfMemory,
    kPlatformTypeHWND, kPlatformTypeNSView, kPlatformTypeX11EmbedWindowID, kResultFalse, kResultOk, kResultTrue, tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper, Interface};

use crate::{guard, main_thread};

/// An audio class a bundle offers.
#[derive(Clone, Debug)]
pub struct Descriptor {
    /// Its class id, as 32 hex digits.
    pub id: String,
    pub name: String,
    pub vendor: String,
    /// It plays notes; else it is an effect.
    pub instrument: bool,
}

/// One loaded plugin bundle.
pub struct Module {
    /// `None` only while the module is let go: released before the bundle is told so.
    factory: Option<ComPtr<IPluginFactory>>,
    /// The host the factory was told of (`IPluginFactory3::setHostContext`), kept as long as the factory.
    pub(crate) host: ComWrapper<Host>,
    pub path: PathBuf,
    pub plugins: Vec<Descriptor>,
    /// The bundle's binary, closed last; `None` for a module that is part of this program (a test's).
    library: Option<Box<dyn Binary>>,
    pub(crate) crashed: AtomicU32,
}

/// A bundle's binary as it is loaded: told it is let go by [`Binary::exit`], closed as it is dropped.
pub trait Binary: Send + Sync {
    /// Calls the bundle's exit function, if it has one.
    fn exit(&self);
}

impl Binary for libloading::Library {
    fn exit(&self) {
        let name: &[u8] = if cfg!(windows) { b"ExitDll\0" } else { b"ModuleExit\0" };
        // SAFETY: the bundle's own exit function, by the name every VST3 binary exports it under.
        unsafe {
            if let Ok(exit) = self.get::<unsafe extern "system" fn() -> bool>(name) {
                exit();
            }
        }
    }
}

// SAFETY: a factory may be asked for classes and instances from any thread (VST3's own rule for
// it); the rest is plain data.
unsafe impl Send for Module {}
// SAFETY: as above.
unsafe impl Sync for Module {}

static MODULES: Mutex<Vec<(PathBuf, Weak<Module>)>> = Mutex::new(Vec::new());
/// Bundles whose code crashed as they loaded, by path, and why. The crash left each loaded as it
/// was, so none is loaded again in this process: its code would run again on top of it.
static CRASHED: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

/// The one name of the library that loads for the bundle at `path`, however the path is written:
/// another case, a link or a `..` in it still names the same library. As written for a path that
/// has none.
fn named(path: &Path) -> PathBuf {
    binary(path).ok().and_then(|file| std::fs::canonicalize(file).ok()).unwrap_or_else(|| path.to_path_buf())
}

/// Notes that the bundle at `path` crashed as it loaded, and says so.
fn crashed_as_it_loaded(path: &Path, code: u32) -> String {
    let why = format!("{} crashed as it loaded: {}", path.display(), guard::describe(code));
    CRASHED.lock().unwrap_or_else(PoisonError::into_inner).push((named(path), why.clone()));
    why
}

/// A C character as its byte. `c_char` is `i8` on some targets and `u8` on others, so this
/// reinterprets the bits instead of casting (where it is `u8` already, a cast is a needless one).
pub(crate) fn byte(c: std::ffi::c_char) -> u8 {
    u8::from_ne_bytes(c.to_ne_bytes())
}

/// The text in a fixed C string field of the plugin's.
fn field(chars: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|c| **c != 0).map(|c| byte(*c)).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A class id as 32 hex digits, and back.
pub fn hex(cid: &TUID) -> String {
    cid.iter().map(|b| format!("{:02X}", byte(*b))).collect()
}

fn from_hex(text: &str) -> Option<TUID> {
    let mut cid: TUID = [0; 16];
    if text.len() != 32 {
        return None;
    }
    for (i, slot) in cid.iter_mut().enumerate() {
        *slot = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()? as std::ffi::c_char;
    }
    Some(cid)
}

/// The library inside the bundle at `path` that the system loads: a bundle's binary for this
/// system, or the file itself (a bare `.vst3` file on Windows).
fn binary(path: &Path) -> Result<PathBuf, String> {
    if !path.is_dir() {
        return Ok(path.to_path_buf());
    }
    let name = path.file_stem().unwrap_or_default();
    let found = if cfg!(windows) {
        path.join("Contents")
            .join(if cfg!(target_arch = "aarch64") {
                "arm64-win"
            } else if cfg!(target_arch = "x86") {
                "x86-win"
            } else {
                "x86_64-win"
            })
            .join(path.file_name().unwrap_or_default())
    } else if cfg!(target_os = "linux") || cfg!(target_os = "freebsd") {
        path.join("Contents").join(format!("{}-linux", std::env::consts::ARCH)).join(name).with_extension("so")
    } else if cfg!(target_os = "macos") {
        // The executable the bundle names (`CFBundleExecutable`), which need not share its name.
        #[cfg(target_os = "macos")]
        let named = mac::executable(path);
        #[cfg(not(target_os = "macos"))]
        let named = None;
        named.unwrap_or_else(|| path.join("Contents").join("MacOS").join(name))
    } else {
        return Err(format!("{}: VST3 plugins load on Windows, macOS and Linux", path.display()));
    };
    if found.is_file() { Ok(found) } else { Err(format!("{} has no binary for this system", path.display())) }
}

/// A macOS VST3 binary is started with its bundle (`bundleEntry`), which it holds until it is told
/// it goes (`bundleExit`).
#[cfg(target_os = "macos")]
pub(crate) mod mac {
    use std::ffi::c_void;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(allocator: *const c_void, buffer: *const u8, length: isize, is_directory: u8) -> *const c_void;
        fn CFBundleCreate(allocator: *const c_void, url: *const c_void) -> *mut c_void;
        fn CFBundleCopyExecutableURL(bundle: *mut c_void) -> *const c_void;
        fn CFURLGetFileSystemRepresentation(url: *const c_void, resolve_against_base: u8, buffer: *mut u8, length: isize) -> u8;
        fn CFRelease(object: *const c_void);
    }

    /// A `CFBundleRef`, released when dropped.
    struct Bundle(*mut c_void);

    impl Bundle {
        /// The bundle at `path`, or `None` when it is no bundle macOS can read.
        fn open(path: &Path) -> Option<Bundle> {
            let bytes = path.as_os_str().as_bytes();
            let length = isize::try_from(bytes.len()).ok()?;
            // SAFETY: plain CoreFoundation constructors given a byte buffer that outlives the call;
            // the URL is released once the bundle is made from it.
            unsafe {
                let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), length, 1);
                if url.is_null() {
                    return None;
                }
                let bundle = CFBundleCreate(std::ptr::null(), url);
                CFRelease(url);
                // Made only when there is one: a `Bundle` of nothing would release nothing as it drops.
                (!bundle.is_null()).then(|| Bundle(bundle))
            }
        }
    }

    /// The executable the bundle at `path` names in its `Info.plist`, when it is a bundle that names
    /// one. Nothing of the bundle's code is loaded to find it.
    pub fn executable(path: &Path) -> Option<PathBuf> {
        let bundle = Bundle::open(path)?;
        let mut buffer = vec![0_u8; 4096];
        // SAFETY: the bundle's own URL for its executable, released once it is read into a buffer
        // of the length handed over.
        unsafe {
            let url = CFBundleCopyExecutableURL(bundle.0);
            if url.is_null() {
                return None;
            }
            let read = CFURLGetFileSystemRepresentation(url, 1, buffer.as_mut_ptr(), buffer.len() as isize);
            CFRelease(url);
            if read == 0 {
                return None;
            }
        }
        let end = buffer.iter().position(|b| *b == 0)?;
        buffer.truncate(end);
        Some(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
    }

    impl Drop for Bundle {
        fn drop(&mut self) {
            // SAFETY: the reference `CFBundleCreate` handed us, released once.
            unsafe { CFRelease(self.0) }
        }
    }

    /// A started macOS binary and the bundle it was handed. The library closes before the bundle
    /// is released (fields drop in order).
    pub struct Started {
        library: libloading::Library,
        _bundle: Bundle,
    }

    // SAFETY: the bundle object is only released, once, as `Started` drops; the library is `Send`
    // and `Sync` already.
    unsafe impl Send for Started {}
    // SAFETY: as above.
    unsafe impl Sync for Started {}

    impl Started {
        /// Starts `library`, loaded from the bundle at `path`, handing it the bundle.
        ///
        /// # Safety
        /// Runs the plugin's entry function: call it under the crash guard.
        pub unsafe fn start(library: libloading::Library, path: &Path) -> Result<Started, String> {
            let bundle = Bundle::open(path).ok_or_else(|| format!("{} is no bundle macOS can read", path.display()))?;
            // SAFETY: the entry function every macOS VST3 binary exports, given its own bundle. A
            // binary without all three functions VST3 asks of one on macOS is refused before any of
            // its code runs, so that every bundle started is also told it goes.
            unsafe {
                let missing = || format!("{} is no VST3 plugin for macOS", path.display());
                library.get::<unsafe extern "C" fn() -> bool>(b"bundleExit\0").map_err(|_| missing())?;
                library.get::<super::GetFactory>(b"GetPluginFactory\0").map_err(|_| missing())?;
                let entry = library.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"bundleEntry\0").map_err(|_| missing())?;
                if !entry(bundle.0) {
                    return Err(format!("{} would not start", path.display()));
                }
            }
            Ok(Started { library, _bundle: bundle })
        }

        pub fn library(&self) -> &libloading::Library {
            &self.library
        }
    }

    impl super::Binary for Started {
        fn exit(&self) {
            // SAFETY: the bundle's own exit function, by the name every macOS VST3 binary exports it under.
            unsafe {
                if let Ok(exit) = self.library.get::<unsafe extern "C" fn() -> bool>(b"bundleExit\0") {
                    exit();
                }
            }
        }
    }
}

/// The function a VST3 binary hands its factory out by.
type GetFactory = unsafe extern "system" fn() -> *mut IPluginFactory;

/// Starts `library`, loaded from the bundle at `path`, by its system's entry function, and finds
/// its factory.
///
/// # Safety
/// Runs the plugin's entry function: call it under the crash guard.
#[cfg(target_os = "macos")]
unsafe fn start(library: libloading::Library, path: &Path) -> Result<(Box<dyn Binary>, GetFactory), String> {
    // SAFETY: as this function's.
    let started = unsafe { mac::Started::start(library, path)? };
    // SAFETY: the factory function every VST3 binary exports; the pointer is used only while
    // `started` keeps the library loaded.
    let get = unsafe { *started.library().get::<GetFactory>(b"GetPluginFactory\0").map_err(|_| format!("{} is no VST3 plugin", path.display()))? };
    Ok((Box::new(started), get))
}

/// As the macOS version, by the entry functions of Windows and Linux.
///
/// # Safety
/// Runs the plugin's entry function: call it under the crash guard.
#[cfg(not(target_os = "macos"))]
unsafe fn start(library: libloading::Library, path: &Path) -> Result<(Box<dyn Binary>, GetFactory), String> {
    // SAFETY: the entry and factory functions every VST3 binary exports, by the names of this system;
    // the factory pointer is used only while the returned binary keeps the library loaded.
    unsafe {
        let get = *library.get::<GetFactory>(b"GetPluginFactory\0").map_err(|_| format!("{} is no VST3 plugin", path.display()))?;
        if cfg!(windows) {
            if let Ok(init) = library.get::<unsafe extern "system" fn() -> bool>(b"InitDll\0")
                && !init()
            {
                return Err(format!("{} would not start", path.display()));
            }
        } else if let Ok(entry) = library.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"ModuleEntry\0")
            && !entry(ptr::null_mut())
        {
            return Err(format!("{} would not start", path.display()));
        }
        Ok((Box::new(library), get))
    }
}

impl Module {
    /// The bundle at `path`, loaded now or shared with the copies that loaded it before.
    pub fn open(path: &Path) -> Result<Arc<Module>, String> {
        Module::open_with(path, || {
            let file = binary(path)?;
            // SAFETY: loading a plugin runs its initialisers and its entry functions, by the names
            // every VST3 binary exports them under; all of it under the guard.
            guard::call(|| unsafe {
                let library = libloading::Library::new(&file).map_err(|e| format!("{}: {e}", path.display()))?;
                let (binary, get) = start(library, path)?;
                let Some(factory) = ComPtr::from_raw(get()) else {
                    binary.exit();
                    return Err(format!("{} offers no plugins", path.display()));
                };
                Module::with_factory(factory, path, Some(binary))
            })
            .map_err(|code| crashed_as_it_loaded(path, code))?
        })
    }

    /// The bundle at `path`, shared with the copies that loaded it before, else loaded by `load`,
    /// unless it crashed as it loaded before.
    pub(crate) fn open_with(path: &Path, load: impl FnOnce() -> Result<Arc<Module>, String>) -> Result<Arc<Module>, String> {
        let name = named(path);
        let mut open = MODULES.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|(_, module)| module.strong_count() > 0);
        if let Some(module) = open.iter().find(|(at, _)| *at == name).and_then(|(_, module)| module.upgrade()) {
            return Ok(module);
        }
        if let Some((_, why)) = CRASHED.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(at, _)| *at == name) {
            return Err(why.clone());
        }
        let module = load()?;
        open.push((name, Arc::downgrade(&module)));
        Ok(module)
    }

    /// The audio classes `factory` offers, as the bundle at `path` whose binary is `library`.
    pub fn with_factory(factory: ComPtr<IPluginFactory>, path: &Path, library: Option<Box<dyn Binary>>) -> Result<Arc<Module>, String> {
        // A factory that takes a host context is told ours before anything else is asked of it.
        let host = ComWrapper::new(Host);
        if let (Some(third), Some(context)) = (factory.cast::<IPluginFactory3>(), host.as_com_ref::<IHostApplication>()) {
            let context = context.as_ptr().cast::<FUnknown>();
            // SAFETY: the factory's own call, with our host, which `Module` keeps alive as long as the
            // factory. A factory that refuses it carries on as one without.
            if let Err(code) = guard::call(|| unsafe { third.setHostContext(context) }) {
                // A bundle that crashed is not called again: it stays loaded, as the crash left it.
                let _ = std::mem::ManuallyDrop::new((third, factory, library, host));
                return Err(crashed_as_it_loaded(path, code));
            }
        }
        let second = factory.cast::<IPluginFactory2>();
        // SAFETY: the factory's own listing, with plain structs it fills.
        let plugins = unsafe {
            let count = factory.countClasses().clamp(0, 1024);
            (0..count)
                .filter_map(|i| {
                    // A newer factory can still offer a class through just its original interface.
                    let mut extended: PClassInfo2 = std::mem::zeroed();
                    let (category, cid, name, vendor, sub) = if second.as_ref().is_some_and(|factory| factory.getClassInfo2(i, &mut extended) == kResultOk) {
                        (field(&extended.category), extended.cid, field(&extended.name), field(&extended.vendor), field(&extended.subCategories))
                    } else {
                        let mut info: PClassInfo = std::mem::zeroed();
                        if factory.getClassInfo(i, &mut info) != kResultOk {
                            return None;
                        }
                        (field(&info.category), info.cid, field(&info.name), String::new(), String::new())
                    };
                    (category == "Audio Module Class").then(|| Descriptor {
                        id: hex(&cid),
                        name,
                        vendor,
                        instrument: sub.split('|').any(|s| s == "Instrument"),
                    })
                })
                .collect()
        };
        Ok(Arc::new(Module { factory: Some(factory), host, path: path.to_path_buf(), plugins, library, crashed: AtomicU32::new(0) }))
    }

    /// An object of class `cid` from the factory, as interface `I`.
    fn create<I: Interface>(&self, cid: &TUID) -> Result<Option<ComPtr<I>>, u32> {
        let mut object: *mut c_void = ptr::null_mut();
        let Some(factory) = self.factory.as_ref() else { return Ok(None) };
        // SAFETY: the factory makes the object; `ComPtr` takes the reference it hands back.
        let made = guard::call(|| unsafe { factory.createInstance(cid.as_ptr(), I::IID.as_ptr().cast(), &mut object) })?;
        if made != kResultOk {
            return Ok(None);
        }
        // SAFETY: a new reference to an object of interface `I`, as asked.
        Ok(unsafe { ComPtr::from_raw(object.cast::<I>()) })
    }
}

impl Module {
    /// Lets `module` go now, as dropping it does, and says whether the bundle's code crashed: a scan
    /// leaves such a bundle out. One that something else still holds is let go later, with it.
    pub fn close(module: Arc<Module>) -> Result<(), String> {
        let Ok(mut module) = Arc::try_unwrap(module) else { return Ok(()) };
        module.unload().map_err(|code| format!("{} crashed and was left loaded: {}", module.path.display(), guard::describe(code)))
    }

    /// Releases the factory, tells the bundle it is let go and closes its library, each under the
    /// guard. A bundle whose code crashed, before or on the way, is not called again: it stays
    /// loaded as the crash left it, and the crash is the error.
    fn unload(&mut self) -> Result<(), u32> {
        let Some(library) = self.library.take() else { return Ok(()) };
        // Nothing here is let go but step by step below: what a crash stops short of stays as it is.
        let mut held = std::mem::ManuallyDrop::new((self.factory.take(), library, self.host.clone()));
        let crashed = self.crashed.load(Ordering::Acquire);
        if crashed != 0 {
            return Err(crashed);
        }
        // The factory is released while its code is still there, then the bundle is told it is let
        // go, and its library is closed last, each step only once the one before it did not crash.
        // (Left to go as a field, the factory would be released after the library is closed: a call
        // into code no longer there.)
        let factory = held.0.take();
        guard::call(move || drop(factory)).and_then(|()| guard::call(|| held.1.exit()))?;
        let (_, library, _host) = std::mem::ManuallyDrop::into_inner(held);
        // Closing it runs the bundle's own unloading code too.
        guard::call(move || drop(library))
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // A crash here has nobody to tell: [`Module::close`] is for whoever needs to know.
        let _ = self.unload();
    }
}

/// The folders VST3 plugins are installed in, the user's first.
pub fn folders() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        v.extend(env("LOCALAPPDATA").map(|dir| dir.join("Programs").join("Common").join("VST3")));
        v.extend(env("COMMONPROGRAMFILES").map(|dir| dir.join("VST3")));
    } else if cfg!(target_os = "macos") {
        v.extend(env("HOME").map(|home| home.join("Library/Audio/Plug-Ins/VST3")));
        v.push(PathBuf::from("/Library/Audio/Plug-Ins/VST3"));
    } else {
        v.extend(env("HOME").map(|home| home.join(".vst3")));
        v.extend(["/usr/lib/vst3", "/usr/local/lib/vst3"].map(PathBuf::from));
    }
    v
}

/// The VST3 plugins in `folders` and the folders under them (a bundle is not looked inside).
pub fn files(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut open: Vec<(PathBuf, usize)> = folders.iter().map(|dir| (dir.clone(), 0)).collect();
    while let Some((dir, depth)) = open.pop() {
        for item in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = item.path();
            if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vst3")) {
                out.push(path);
            } else if path.is_dir() && depth < 8 {
                open.push((path, depth + 1));
            }
        }
    }
    out.sort();
    out
}

thread_local! {
    /// The thread is rendering audio.
    static AUDIO: Cell<bool> = const { Cell::new(false) };
}

/// The host as the plugin sees it.
pub(crate) struct Host;

impl Class for Host {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for Host {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        let mut text = [0u16; 128];
        for (slot, unit) in text.iter_mut().zip("LoopCraft".encode_utf16()) {
            *slot = unit;
        }
        // SAFETY: the caller supplies storage for String128, possibly uninitialized.
        unsafe { name.write(text) };
        kResultOk
    }

    unsafe fn createInstance(&self, cid: *mut TUID, iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        if obj.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: where the plugin wants the object, which may hold nothing yet: written, not read.
        unsafe { obj.write(ptr::null_mut()) };
        // The two objects a host makes for a plugin: a message (how a separate controller and its
        // component talk) and an attribute list. The class and the interface asked for are the same.
        // SAFETY: each id, when given, is 16 bytes of the plugin's.
        let asks = |want: &TUID| [cid, iid].iter().all(|id| !id.is_null() && unsafe { **id } == *want);
        let made = if asks(&interface_id::<IMessage>()) {
            ComWrapper::new(Message::default()).to_com_ptr::<IMessage>().map(|p| p.into_raw().cast())
        } else if asks(&interface_id::<IAttributeList>()) {
            ComWrapper::new(Attributes::default()).to_com_ptr::<IAttributeList>().map(|p| p.into_raw().cast())
        } else {
            None
        };
        match made {
            Some(made) => {
                // SAFETY: as above.
                unsafe { obj.write(made) };
                kResultOk
            }
            None => kNotImplemented,
        }
    }
}

/// Interface `I`'s id, as a class id.
fn interface_id<I: Interface>() -> TUID {
    let mut id: TUID = [0; 16];
    for (slot, byte) in id.iter_mut().zip(I::IID.iter()) {
        *slot = *byte as std::ffi::c_char;
    }
    id
}

/// The most memory one attribute list keeps for a plugin: its ids, its values and the slots that hold
/// them, as allocated. A value that would take it past this is refused before anything is read or
/// allocated for it.
pub(crate) const LIST_BUDGET: usize = 64 << 20;
/// What each slot of a list costs besides its id and its contents.
const SLOT: usize = std::mem::size_of::<(Vec<u8>, Attribute)>();
/// The longest id of an attribute or a message, in bytes: a longer one is refused.
const MAX_ID_BYTES: usize = 1024;
/// The longest text a plugin may keep under one id, in UTF-16 units without the nul.
const MAX_TEXT_UNITS: usize = 1 << 19;

/// The bytes of the plugin's C string `id`, read no further than `MAX_ID_BYTES` and its nul; `None`
/// when it is missing or longer.
fn bounded_id<'a>(id: *const std::ffi::c_char) -> Option<&'a [u8]> {
    if id.is_null() {
        return None;
    }
    // SAFETY: the plugin's nul-ended id, read a byte at a time up to its nul or the limit, and lent
    // only for the call it came with.
    unsafe {
        let len = (0..=MAX_ID_BYTES).find(|&i| *id.add(i) == 0)?;
        Some(std::slice::from_raw_parts(id.cast::<u8>(), len))
    }
}

/// A value in an attribute list.
enum Attribute {
    Int(i64),
    Float(f64),
    /// UTF-16, without its ending nul.
    Text(Vec<u16>),
    Bytes(Vec<u8>),
}

impl Attribute {
    /// The memory its contents hold, as allocated.
    fn size(&self) -> usize {
        match self {
            Attribute::Int(_) | Attribute::Float(_) => 0,
            Attribute::Text(text) => text.capacity() * 2,
            Attribute::Bytes(bytes) => bytes.capacity(),
        }
    }
}

/// An attribute list the host made for a plugin: values by id, kept as long as the list.
#[derive(Default)]
pub(crate) struct Attributes {
    values: Mutex<Vec<(Vec<u8>, Attribute)>>,
}

/// The memory `values` holds, as allocated, leaving out the value in slot `skip`.
fn retained(values: &[(Vec<u8>, Attribute)], capacity: usize, skip: Option<usize>) -> usize {
    let held: usize = values.iter().enumerate().filter(|(i, _)| Some(*i) != skip).map(|(_, (k, v))| k.capacity() + v.size()).sum();
    held.saturating_add(capacity.saturating_mul(SLOT))
}

impl Attributes {
    /// The memory the list holds, as allocated.
    #[cfg(test)]
    pub(crate) fn retained(&self) -> usize {
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        retained(&values, values.capacity(), None)
    }

    /// Keeps under `id` the value `make` builds, whose contents take `size` bytes. A value that
    /// would take the list past its budget, or that cannot be allocated, is refused, and the value
    /// the id held is kept. `make` runs only once the value fits, and may refuse it too.
    fn set(&self, id: *const std::ffi::c_char, size: usize, make: impl FnOnce() -> Result<Attribute, tresult>) -> tresult {
        let Some(key) = bounded_id(id) else { return kInvalidArgument };
        let mut values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        let at = values.iter().position(|(k, _)| k.as_slice() == key);
        // A new id takes a slot, and its bytes: the slots are grown by exactly one when full.
        let (key_cost, slots) = match at {
            Some(_) => (0, values.capacity()),
            None => (key.len(), values.capacity().max(values.len() + 1)),
        };
        if retained(&values, slots, at).saturating_add(key_cost).saturating_add(size) > LIST_BUDGET {
            return kOutOfMemory;
        }
        let value = match make() {
            Ok(value) => value,
            Err(refused) => return refused,
        };
        match at.and_then(|i| values.get_mut(i)) {
            Some((_, slot)) => *slot = value,
            None => {
                let mut owned = Vec::new();
                if owned.try_reserve_exact(key.len()).is_err() || values.try_reserve_exact(1).is_err() {
                    return kOutOfMemory;
                }
                owned.extend_from_slice(key);
                values.push((owned, value));
                // The allocator may hand over more than was asked: what it holds past the budget is
                // given back, with the new value.
                if retained(&values, values.capacity(), None) > LIST_BUDGET {
                    values.pop();
                    values.shrink_to_fit();
                    return kOutOfMemory;
                }
            }
        }
        kResultOk
    }

    /// What `read` makes of the value under `id`; `kResultFalse` when there is none it reads.
    fn get(&self, id: *const std::ffi::c_char, read: impl FnOnce(&Attribute) -> bool) -> tresult {
        let Some(key) = bounded_id(id) else { return kInvalidArgument };
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        match values.iter().find(|(k, _)| k.as_slice() == key) {
            Some((_, value)) if read(value) => kResultOk,
            _ => kResultFalse,
        }
    }
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: *const std::ffi::c_char, value: int64) -> tresult {
        self.set(id, 0, || Ok(Attribute::Int(value)))
    }

    unsafe fn getInt(&self, id: *const std::ffi::c_char, value: *mut int64) -> tresult {
        if value.is_null() {
            return kInvalidArgument;
        }
        self.get(id, |v| {
            let Attribute::Int(n) = v else { return false };
            // SAFETY: where the plugin wants the value, which may hold nothing yet: written, not read.
            unsafe { value.write(*n) };
            true
        })
    }

    unsafe fn setFloat(&self, id: *const std::ffi::c_char, value: f64) -> tresult {
        self.set(id, 0, || Ok(Attribute::Float(value)))
    }

    unsafe fn getFloat(&self, id: *const std::ffi::c_char, value: *mut f64) -> tresult {
        if value.is_null() {
            return kInvalidArgument;
        }
        self.get(id, |v| {
            let Attribute::Float(x) = v else { return false };
            // SAFETY: as in `getInt`.
            unsafe { value.write(*x) };
            true
        })
    }

    unsafe fn setString(&self, id: *const std::ffi::c_char, string: *const u16) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: the plugin's nul-ended UTF-16 text, read a unit at a time up to its nul or one past
        // the limit. Text with no nul within the limit is refused whole, never kept cut.
        let Some(len) = (0..=MAX_TEXT_UNITS).find(|&i| unsafe { *string.add(i) } == 0) else { return kOutOfMemory };
        self.set(id, len * 2, || {
            let mut text = Vec::new();
            text.try_reserve_exact(len).map_err(|_| kOutOfMemory)?;
            // SAFETY: the `len` units before the nul just found.
            text.extend_from_slice(unsafe { std::slice::from_raw_parts(string, len) });
            Ok(Attribute::Text(text))
        })
    }

    unsafe fn getString(&self, id: *const std::ffi::c_char, string: *mut u16, size_in_bytes: u32) -> tresult {
        let room = size_in_bytes as usize / 2;
        if string.is_null() || room == 0 {
            return kInvalidArgument;
        }
        self.get(id, |v| {
            let Attribute::Text(text) = v else { return false };
            let mut n = text.len().min(room - 1);
            // Cut text keeps its last character whole: never the first half of a surrogate pair.
            if n < text.len() && n > 0 && (0xD800..0xDC00).contains(&text[n - 1]) {
                n -= 1;
            }
            // SAFETY: `room` units are the plugin's to fill; `n` of them and the nul after fit.
            unsafe {
                ptr::copy_nonoverlapping(text.as_ptr(), string, n);
                *string.add(n) = 0;
            }
            true
        })
    }

    unsafe fn setBinary(&self, id: *const std::ffi::c_char, data: *const c_void, size_in_bytes: u32) -> tresult {
        let size = size_in_bytes as usize;
        if size > 0 && data.is_null() {
            return kInvalidArgument;
        }
        self.set(id, size, || {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size).map_err(|_| kOutOfMemory)?;
            if size > 0 {
                // SAFETY: the plugin's `size_in_bytes` bytes, copied once they fit the list.
                bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size) });
            }
            Ok(Attribute::Bytes(bytes))
        })
    }

    unsafe fn getBinary(&self, id: *const std::ffi::c_char, data: *mut *const c_void, size_in_bytes: *mut u32) -> tresult {
        if data.is_null() || size_in_bytes.is_null() {
            return kInvalidArgument;
        }
        // The bytes stay where they are, in the list, until the value is set again or the list goes.
        self.get(id, |v| {
            let Attribute::Bytes(bytes) = v else { return false };
            // SAFETY: where the plugin wants the bytes' place and size, which may hold nothing yet:
            // written, not read. The list holds no more than `LIST_BUDGET`, so the size fits.
            unsafe {
                data.write(bytes.as_ptr().cast());
                size_in_bytes.write(bytes.len() as u32);
            }
            true
        })
    }
}

/// A message the host made for a plugin: its id and its attribute list.
struct Message {
    id: Mutex<Option<std::ffi::CString>>,
    attributes: ComWrapper<Attributes>,
}

impl Default for Message {
    fn default() -> Message {
        Message { id: Mutex::new(None), attributes: ComWrapper::new(Attributes::default()) }
    }
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        // The text stays where it is until the id is set again or the message goes.
        self.id.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(ptr::null(), |id| id.as_ptr())
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        // An id longer than `MAX_ID_BYTES` is not taken: the message keeps the one it had.
        let id = if id.is_null() {
            None
        } else {
            let Some(bytes) = bounded_id(id) else { return };
            // Allocated fallibly; when that fails, the message keeps the id it had.
            let mut owned = Vec::new();
            if owned.try_reserve_exact(bytes.len() + 1).is_err() {
                return;
            }
            owned.extend_from_slice(bytes);
            owned.push(0);
            // One nul, at the end: the bytes stop at the first one.
            std::ffi::CString::from_vec_with_nul(owned).ok()
        };
        *self.id.lock().unwrap_or_else(PoisonError::into_inner) = id;
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        // Lent, as VST3 has it: the message keeps the list.
        self.attributes.as_com_ref::<IAttributeList>().map_or(ptr::null_mut(), |list| list.as_ptr())
    }
}

/// What the editor changed, for the next block to hand the component: (parameter, value 0..1).
type Edits = Arc<Mutex<Vec<(ParamID, ParamValue)>>>;

static RESTART_PENDING: AtomicBool = AtomicBool::new(false);

/// Drain on the app thread after idle. The per-instance flag remains set until replacement.
pub fn take_restart() -> bool {
    RESTART_PENDING.swap(false, Ordering::AcqRel)
}

/// The host's side of a controller: its editor's edits, on their way to the component.
#[derive(Default)]
struct Handler {
    edits: Edits,
    remap: AtomicBool,
    refresh: AtomicBool,
    remeasure: AtomicBool,
    ready: AtomicBool,
    restart: Arc<AtomicBool>,
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

/// The most edits held for the next block; past it the oldest are dropped.
const MAX_EDITS: usize = 512;

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        self.queue_edit(id, value)
    }

    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        use vst3::Steinberg::Vst::RestartFlags_ as change;
        let mapping = i64::from(change::kMidiCCAssignmentChanged);
        let values = i64::from(change::kParamValuesChanged);
        let latency = i64::from(change::kLatencyChanged);
        let rebuild = i64::from(
            change::kReloadComponent
                | change::kIoChanged
                | change::kParamTitlesChanged
                | change::kIoTitlesChanged
                | change::kParamIDMappingChanged
                | change::kRoutingInfoChanged,
        );
        let flags = i64::from(flags);
        if flags & (mapping | rebuild | values | latency) == 0 {
            return kResultFalse;
        }
        // Never re-enter the plugin from this callback. Setup already queries these
        // properties, and export copies do not participate in live replacement.
        if !self.ready.load(Ordering::Acquire) {
            return kResultOk;
        }
        if flags & latency != 0 {
            self.remeasure.store(true, Ordering::Release);
        }
        if flags & values != 0 {
            self.refresh.store(true, Ordering::Release);
        }
        if flags & mapping != 0 {
            self.remap.store(true, Ordering::Release);
        }
        if flags & rebuild != 0 && !self.restart.swap(true, Ordering::AcqRel) {
            RESTART_PENDING.store(true, Ordering::Release);
        }
        crate::wake();
        kResultOk
    }
}

impl Handler {
    fn queue_edit(&self, id: ParamID, value: ParamValue) -> tresult {
        if !value.is_finite() {
            return kInvalidArgument;
        }
        let value = value.clamp(0.0, 1.0);
        let mut edits = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        match edits.iter().position(|(at, _)| *at == id) {
            Some(i) => {
                if let Some(edit) = edits.get_mut(i) {
                    edit.1 = value;
                }
            }
            None if edits.len() < MAX_EDITS => edits.push((id, value)),
            None => return kResultFalse,
        }
        kResultOk
    }
}

/// A stream over bytes in memory, for states.
struct Stream {
    bytes: RefCell<Vec<u8>>,
    at: Cell<usize>,
    /// It was handed more than a state may be, which it did not take.
    full: Cell<bool>,
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl Stream {
    fn of(bytes: Vec<u8>) -> ComWrapper<Stream> {
        ComWrapper::new(Stream { bytes: RefCell::new(bytes), at: Cell::new(0), full: Cell::new(false) })
    }
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, count: int32, read: *mut int32) -> tresult {
        let bytes = self.bytes.borrow();
        let at = self.at.get().min(bytes.len());
        let n = usize::try_from(count).unwrap_or(0).min(bytes.len() - at);
        if buffer.is_null() && n > 0 {
            return kInvalidArgument;
        }
        // SAFETY: the plugin has room for `count` bytes at `buffer`.
        unsafe {
            if let Some(now) = bytes.get(at..at + n) {
                ptr::copy_nonoverlapping(now.as_ptr(), buffer.cast::<u8>(), n);
            }
            if let Some(read) = read.as_mut() {
                *read = n as int32;
            }
        }
        self.at.set(at + n);
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, count: int32, written: *mut int32) -> tresult {
        let n = usize::try_from(count).unwrap_or(0);
        let mut bytes = self.bytes.borrow_mut();
        let at = self.at.get().min(bytes.len());
        if at + n > loopcraft_project::hosted::MAX_STATE {
            self.full.set(true);
            return kInvalidArgument;
        }
        if buffer.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: the plugin hands `count` bytes at `buffer`.
        let new = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), n) };
        if bytes.len() < at + n {
            bytes.resize(at + n, 0);
        }
        if let Some(room) = bytes.get_mut(at..at + n) {
            room.copy_from_slice(new);
        }
        self.at.set(at + n);
        // SAFETY: where the plugin wants the count, if anywhere.
        if let Some(written) = unsafe { written.as_mut() } {
            *written = n as int32;
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let len = self.bytes.borrow().len() as int64;
        #[allow(clippy::unnecessary_cast)] // C enum is u32 on Unix, i32 on Windows MSVC.
        let base = match mode as u32 {
            m if m == IBStream_::IStreamSeekMode_::kIBSeekSet as u32 => 0,
            m if m == IBStream_::IStreamSeekMode_::kIBSeekCur as u32 => self.at.get() as int64,
            m if m == IBStream_::IStreamSeekMode_::kIBSeekEnd as u32 => len,
            _ => return kInvalidArgument,
        };
        let to = base.saturating_add(pos).clamp(0, len);
        self.at.set(to as usize);
        // SAFETY: where the plugin wants the place, if anywhere.
        if let Some(result) = unsafe { result.as_mut() } {
            *result = to;
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        // SAFETY: as above.
        match unsafe { pos.as_mut() } {
            Some(pos) => {
                *pos = self.at.get() as int64;
                kResultOk
            }
            None => kInvalidArgument,
        }
    }
}

/// The notes of one block.
struct Events {
    /// Zero for the read-only input list or outside process().
    writable: Cell<usize>,
    list: RefCell<Vec<Event>>,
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
        let Some(found) = usize::try_from(index).ok().and_then(|i| list.get(i)) else { return kInvalidArgument };
        if e.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: the plugin supplies room for an Event but need not initialize it first.
        unsafe { e.write(*found) };
        kResultOk
    }

    unsafe fn addEvent(&self, e: *mut Event) -> tresult {
        if e.is_null() || self.writable.get() == 0 {
            return kResultFalse;
        }
        // SAFETY: IEventList receives a readable event for the duration of this call.
        let event = unsafe { *e };
        if event.busIndex != 0 || event.sampleOffset as usize >= self.writable.get() || midi_bytes(&event).is_none() {
            return kInvalidArgument;
        }
        let mut list = self.list.borrow_mut();
        if list.len() == list.capacity() {
            return kResultFalse;
        }
        list.push(event);
        kResultOk
    }
}

/// Only fixed-size events survive the process call. In particular, never retain a
/// plug-in's temporary data buffers or text pointers.
fn midi_bytes(event: &Event) -> Option<[u8; 3]> {
    use Event_::EventTypes_ as kind;
    let note = |status: u8, channel: i16, pitch: i16, value: f32| {
        if !(0..16).contains(&channel) || !(0..128).contains(&pitch) || !value.is_finite() {
            return None;
        }
        let minimum = if status == 0x90 && value > 0.0 { 1.0 } else { 0.0 };
        Some([status | channel as u8, pitch as u8, (value * 127.0).round().clamp(minimum, 127.0) as u8])
    };
    // SAFETY: the VST3 type tag selects the active, pointer-free union member.
    unsafe {
        match i64::from(event.r#type) {
            t if t == i64::from(kind::kNoteOnEvent) => {
                let n = event.__field0.noteOn;
                note(0x90, n.channel, n.pitch, n.velocity)
            }
            t if t == i64::from(kind::kNoteOffEvent) => {
                let n = event.__field0.noteOff;
                note(0x80, n.channel, n.pitch, n.velocity)
            }
            t if t == i64::from(kind::kPolyPressureEvent) => {
                let n = event.__field0.polyPressure;
                note(0xa0, n.channel, n.pitch, n.pressure)
            }
            t if t == i64::from(kind::kLegacyMIDICCOutEvent) => {
                let cc = event.__field0.midiCCOut;
                let ch = u8::try_from(cc.channel).ok().filter(|ch| *ch < 16)?;
                let v = u8::try_from(cc.value).ok()?;
                let second = || u8::try_from(cc.value2).ok();
                match i64::from(cc.controlNumber) {
                    0..=127 => Some([0xb0 | ch, cc.controlNumber, v]),
                    n if n == i64::from(ControllerNumbers_::kAfterTouch) => Some([0xd0 | ch, v, 0]),
                    n if n == i64::from(ControllerNumbers_::kPitchBend) => Some([0xe0 | ch, v, second()?]),
                    n if n == i64::from(ControllerNumbers_::kCtrlProgramChange) => Some([0xc0 | ch, v, 0]),
                    n if n == i64::from(ControllerNumbers_::kCtrlPolyPressure) => Some([0xa0 | ch, v, second()?]),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// The most points one parameter's queue holds in a block; past it a point is refused.
const MAX_POINTS: usize = 16;

/// One parameter's changes in a block: (frame, value 0..1) points, in room made once.
struct Queue {
    id: Cell<ParamID>,
    points: RefCell<Vec<(int32, ParamValue)>>,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

impl Queue {
    fn new() -> ComWrapper<Queue> {
        ComWrapper::new(Queue { id: Cell::new(0), points: RefCell::new(Vec::with_capacity(MAX_POINTS)) })
    }

    /// Starts the queue over for parameter `id`, with no points.
    fn reset(&self, id: ParamID) {
        self.id.set(id);
        self.points.borrow_mut().clear();
    }

    /// Adds the point (`offset`, `value`), kept in frame order: one at a frame already held takes
    /// its place. Its index; `None` once the queue is full.
    fn put(&self, offset: int32, value: ParamValue) -> Option<usize> {
        let mut points = self.points.borrow_mut();
        let at = points.partition_point(|(o, _)| *o < offset);
        if let Some(point) = points.get_mut(at).filter(|(o, _)| *o == offset) {
            point.1 = value;
        } else if points.len() < MAX_POINTS {
            points.insert(at, (offset, value));
        } else {
            return None;
        }
        Some(at)
    }

    /// Sends a jump to `value` at `frame`, the host's changes coming in frame order. The value in
    /// force before it (the last point's, else `before`) is held on the frame before, so that a
    /// plugin that ramps between points does not start toward it early. A second change at a
    /// frame takes the first's place and leaves the held value as it was. In a full queue the
    /// latest points give way until the jump fits: every point kept stays on the frame it was
    /// sent for, and the block still ends at the value last sent.
    fn jump(&self, frame: int32, value: ParamValue, before: ParamValue) {
        let mut points = self.points.borrow_mut();
        if let Some(point) = points.iter_mut().find(|(o, _)| *o == frame) {
            point.1 = value;
            return;
        }
        points.retain(|(o, _)| *o < frame);
        loop {
            let held = frame > 0 && points.last().is_none_or(|(o, _)| *o < frame - 1);
            if points.len() + 1 + usize::from(held) <= MAX_POINTS {
                if held {
                    let was = points.last().map_or(before, |p| p.1);
                    points.push((frame - 1, was));
                }
                points.push((frame, value));
                return;
            }
            points.pop();
        }
    }

    /// Adds a point as [`Queue::put`] does. With no room left, a point at or after the last takes
    /// the last one's place, so that the value a block ends on is never lost.
    fn put_newest(&self, at: int32, value: ParamValue) {
        if self.put(at, value).is_none()
            && let Some(last) = self.points.borrow_mut().last_mut().filter(|(o, _)| *o <= at)
        {
            *last = (at, value);
        }
    }
}

impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.get()
    }

    unsafe fn getPointCount(&self) -> int32 {
        self.points.borrow().len() as int32
    }

    unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        let points = self.points.borrow();
        // SAFETY: the plugin hands where to put the point.
        match (usize::try_from(index).ok().and_then(|i| points.get(i)), unsafe { offset.as_mut() }, unsafe { value.as_mut() }) {
            (Some(point), Some(offset), Some(value)) => {
                (*offset, *value) = *point;
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addPoint(&self, offset: int32, value: ParamValue, index: *mut int32) -> tresult {
        let Some(at) = self.put(offset, value) else { return kResultFalse };
        // SAFETY: where the plugin wants the point's index, if anywhere.
        if let Some(index) = unsafe { index.as_mut() } {
            *index = at as int32;
        }
        kResultOk
    }
}

/// The parameter changes of one block, either way: as many of `queues` as `count` says, each made
/// once. The host fills the ones it hands the plugin; the plugin adds to the ones it reports.
struct Changes {
    queues: Vec<ComWrapper<Queue>>,
    count: Cell<usize>,
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

impl Changes {
    fn new() -> ComWrapper<Changes> {
        ComWrapper::new(Changes { queues: (0..MAX_EDITS).map(|_| Queue::new()).collect(), count: Cell::new(0) })
    }

    /// The index of parameter `id`'s queue: the one it has, else the next free one, if any is.
    fn queue(&self, id: ParamID) -> Option<usize> {
        let count = self.count.get();
        if let Some(held) = self.queues.iter().take(count).position(|q| q.id.get() == id) {
            return Some(held);
        }
        self.queues.get(count)?.reset(id);
        self.count.set(count + 1);
        Some(count)
    }

    /// Lets go of every queue, for the next block.
    fn clear(&self) {
        self.count.set(0);
    }
}

impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.count.get() as int32
    }

    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        let found = usize::try_from(index).ok().filter(|i| *i < self.count.get()).and_then(|i| self.queues.get(i));
        found.and_then(|queue| queue.as_com_ref::<IParamValueQueue>()).map_or(ptr::null_mut(), |queue| queue.as_ptr())
    }

    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut int32) -> *mut IParamValueQueue {
        // SAFETY: the plugin hands the parameter's id.
        let Some(id) = (unsafe { id.as_ref() }) else { return ptr::null_mut() };
        let Some(at) = self.queue(*id) else { return ptr::null_mut() };
        // SAFETY: where the plugin wants the queue's index, if anywhere.
        if let Some(index) = unsafe { index.as_mut() } {
            *index = at as int32;
        }
        // SAFETY: our own lookup, of a queue now among those counted.
        unsafe { self.getParameterData(at as int32) }
    }
}

/// The kind of window VST3 editors are embedded in here.
const PLATFORM: FIDString = if cfg!(windows) {
    kPlatformTypeHWND
} else if cfg!(target_os = "macos") {
    kPlatformTypeNSView
} else {
    kPlatformTypeX11EmbedWindowID
};

/// A timer an editor asked for on Linux: what it calls, how often, and when next.
struct Timer {
    handler: ComPtr<ITimerHandler>,
    every: Duration,
    next: Instant,
}

/// A file an editor's run loop watches: the registration's own number (a handler that lets go
/// of a file and registers it again makes a new one), its handler and the file.
type Watch = (u64, ComPtr<IEventHandler>, FileDescriptor);

/// What a run loop has due ([`Frame::due`]): each watched file with something for its handler,
/// and whether that is its end; then each timer whose time has come.
type Due = (Vec<(Watch, bool)>, Vec<ComPtr<ITimerHandler>>);

/// The host's side of an editor's window: a resize the editor asks for and, on Linux, its run
/// loop (`IRunLoop`, which an editor finds through its frame): the files it watches and the
/// timers it sets, run on the main thread by [`Instance::idle`].
struct Frame {
    window: *mut c_void,
    watched: Mutex<Vec<Watch>>,
    /// The number the next registration is given.
    registrations: AtomicU64,
    timers: Mutex<Vec<Timer>>,
}

impl Frame {
    fn new(window: *mut c_void) -> Frame {
        Frame { window, watched: Mutex::new(Vec::new()), registrations: AtomicU64::new(0), timers: Mutex::new(Vec::new()) }
    }

    /// What is due now: the watched files that have something for their handler (and whether
    /// that is their end), and the timers whose time has come (set for their next time). Its
    /// locks are released before the handlers run.
    fn due(&self) -> Due {
        use crate::editor::Ready;
        let watched = self.watched.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let fds: Vec<FileDescriptor> = watched.iter().map(|(_, _, fd)| *fd).collect();
        let ready = crate::editor::readable(&fds);
        let ready = watched
            .into_iter()
            .zip(ready)
            .filter_map(|(watch, ready)| match ready {
                Ready::Nothing => None,
                Ready::Data => Some((watch, false)),
                Ready::Ended => Some((watch, true)),
            })
            .collect();
        let now = Instant::now();
        let mut timers = self.timers.lock().unwrap_or_else(PoisonError::into_inner);
        let fired = timers
            .iter_mut()
            .filter(|t| t.next <= now)
            .map(|t| {
                t.next = now + t.every;
                t.handler.clone()
            })
            .collect();
        (ready, fired)
    }

    /// Whether the registration `id` still stands: one a handler before it let go of is not
    /// called.
    fn watches(&self, id: u64) -> bool {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|(i, _, _)| *i == id)
    }

    /// Whether `handler` is still a timer's.
    fn times(&self, handler: &ComPtr<ITimerHandler>) -> bool {
        self.timers.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|t| t.handler.as_ptr() == handler.as_ptr())
    }

    /// Ends the registration `id`: its file ended, and its handler was told. The other files the
    /// handler watches stay watched, and so does one it registered again while it was told.
    fn forget(&self, id: u64) {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner).retain(|(i, _, fd)| {
            let keep = *i != id;
            if !keep {
                crate::editor::unwatch(*fd);
            }
            keep
        });
    }

    /// When its next timer is due.
    fn next(&self) -> Option<Instant> {
        self.timers.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|t| t.next).min()
    }

    /// Lets go of every handler and timer: the editor is gone.
    fn stop(&self) {
        for (_, _, fd) in std::mem::take(&mut *self.watched.lock().unwrap_or_else(PoisonError::into_inner)) {
            crate::editor::unwatch(fd);
        }
        self.timers.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Class for Frame {
    type Interfaces = (IPlugFrame, IRunLoop);
}

/// A reference of our own to the object behind `ptr`, which the editor handed us.
fn kept<I: Interface>(ptr: *mut I) -> Option<ComPtr<I>> {
    // SAFETY: a COM pointer from the editor, valid for the call; `to_com_ptr` takes a reference.
    unsafe { ComRef::from_raw(ptr) }.map(|r| r.to_com_ptr())
}

impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: FileDescriptor) -> tresult {
        let Some(handler) = kept(handler) else { return kInvalidArgument };
        let id = self.registrations.fetch_add(1, Ordering::Relaxed);
        self.watched.lock().unwrap_or_else(PoisonError::into_inner).push((id, handler, fd));
        crate::editor::watch(fd);
        kResultOk
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        let mut watched = self.watched.lock().unwrap_or_else(PoisonError::into_inner);
        watched.retain(|(_, h, fd)| {
            let keep = h.as_ptr() != handler;
            if !keep {
                crate::editor::unwatch(*fd);
            }
            keep
        });
        kResultOk
    }

    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, milliseconds: TimerInterval) -> tresult {
        let Some(handler) = kept(handler) else { return kInvalidArgument };
        let every = Duration::from_millis(milliseconds.max(1));
        let next = Instant::now() + every;
        self.timers.lock().unwrap_or_else(PoisonError::into_inner).push(Timer { handler, every, next });
        crate::editor::schedule(next);
        kResultOk
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        let mut timers = self.timers.lock().unwrap_or_else(PoisonError::into_inner);
        timers.retain(|t| t.handler.as_ptr() != handler);
        kResultOk
    }
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, size: *mut ViewRect) -> tresult {
        // SAFETY: the editor hands its view and the size it wants.
        let (Some(rect), Some(view)) = (
            unsafe { size.as_mut() },
            unsafe { ComPtr::from_raw(view) }.map(|v| {
                let kept = v.clone();
                std::mem::forget(v);
                kept
            }),
        ) else {
            return kInvalidArgument;
        };
        let Some((width, height)) = extent(rect) else { return kInvalidArgument };
        crate::editor::resize_handle(self.window, width, height);
        // SAFETY: the view the editor named, told the size it now has.
        unsafe { view.onSize(rect) };
        kResultTrue
    }
}

/// The width and height of a view's rectangle, unless it is empty or out of range: the plugin
/// fills it in.
fn extent(rect: &ViewRect) -> Option<(u32, u32)> {
    let side = |from: i32, to: i32| to.checked_sub(from).and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
    Some((side(rect.left, rect.right)?, side(rect.top, rect.bottom)?))
}

/// An editor showing: its view, the frame it talks to and the window it is in.
pub(crate) struct Editor {
    view: ComPtr<IPlugView>,
    frame: ComWrapper<Frame>,
    window: crate::editor::Window,
}

/// One copy of a plugin, set up to play at one rate.
///
/// Its fields are let go in the order they are declared: the processor before the component it
/// is part of, as VST3 wants, and its bundle last.
pub struct Instance {
    processor: ComPtr<IAudioProcessor>,
    /// Its edit controller: a class of its own, or the component itself.
    controller: Option<ComPtr<IEditController>>,
    component: ComPtr<IComponent>,
    separate: bool,
    /// The two ends of the component's connection to its controller, while they are connected.
    connected: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    _host: ComWrapper<Host>,
    handler: ComWrapper<Handler>,
    edits: Edits,
    pub name: String,
    /// Channels of each audio input and output bus; the first of each is the one played.
    ins: Vec<i32>,
    outs: Vec<i32>,
    events: bool,
    emits: bool,
    /// The exact settings accepted in setupProcessing, repeated in every process call.
    precision: i32,
    mode: i32,
    /// The parameters its controller's MIDI mapping gives the pitch wheel and channel pressure,
    /// where it names them: they reach the plugin only as those.
    bend: AtomicU64,
    pressure: AtomicU64,
    /// Last value per exposed parameter awaiting the controller on the main thread.
    feedback: Vec<AtomicU64>,
    changed: AtomicBool,
    active: AtomicBool,
    crashed: AtomicU32,
    latency: Arc<AtomicU32>,
    /// Its state was too large when last asked for ([`Instance::save`]).
    too_large: AtomicBool,
    /// Its component or controller failed to give its state when last asked ([`Instance::save`]).
    failed: AtomicBool,
    editor: Mutex<Option<Editor>>,
    /// Its parameters as its controller described them once set up, by id, and the value (0..1)
    /// each had then.
    params: Vec<Param>,
    values: Vec<ParamValue>,
    /// Last: the bundle's exit and the closing of its library must come after everything it made
    /// is released.
    module: Arc<Module>,
}

/// The most parameters read of one plugin.
const MOST_PARAMS: i32 = 1 << 16;
/// The most audio buses read of one plugin each way: a drum machine may have one per pad.
const MOST_BUSES: i32 = 64;
/// The most audio channels handed to one plugin each way, all its buses together, so that what a
/// plugin claims cannot make a copy take more memory than that. Past them its last buses are left
/// out: they are off, and VST3 lets a host leave out buses that are off at the end.
const MOST_CHANNELS: usize = 256;

// SAFETY: VST3 has a copy called from the main thread and the audio thread; which call is made on
// which is kept to here (main thread through `main_thread`, audio through `Vst3`).
unsafe impl Send for Instance {}
// SAFETY: as above.
unsafe impl Sync for Instance {}

static INSTANCES: Mutex<Vec<(u64, Weak<Instance>)>> = Mutex::new(Vec::new());
/// Handles are shared with the CLAP copies' (odd here, even there would clash): from the top half.
static NEXT: AtomicU64 = AtomicU64::new(1 << 62);

pub(crate) fn instance(handle: u64) -> Option<Arc<Instance>> {
    INSTANCES.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(h, _)| *h == handle).and_then(|(_, i)| i.upgrade())
}

/// Read only the selected dial. Some plugins perform costly unit conversions for each label.
pub fn parameter(handle: u64, id: u32) -> Option<(f64, String)> {
    if !main_thread::here() {
        return None;
    }
    let instance = instance(handle)?;
    let controller = instance.controller.as_ref()?;
    let index = instance.params.binary_search_by_key(&id, |p| p.id).ok()?;
    let param = instance.params.get(index)?;
    let mut label: String128 = [0; 128];
    // SAFETY: called on the app thread for an advertised parameter with writable String128 storage.
    let (value, formatted) = instance
        .call(|| unsafe {
            let value = controller.getParamNormalized(id);
            let formatted = value.is_finite() && controller.getParamStringByValue(id, value, &mut label) == kResultOk;
            (value, formatted)
        })
        .ok()?;
    if !value.is_finite() {
        return None;
    }
    let label = if formatted && label[0] != 0 {
        let units = label.iter().take_while(|c| **c != 0).map(|c| u16::from_ne_bytes(c.to_ne_bytes())).collect::<Vec<_>>();
        String::from_utf16_lossy(&units)
    } else if param.steps == 1 {
        if value >= 0.5 { "On".into() } else { "Off".into() }
    } else {
        format!("{:.1}%", value * 100.0)
    };
    Some((value.clamp(0.0, 1.0), label))
}

pub(crate) fn instances() -> Vec<Arc<Instance>> {
    let mut all = INSTANCES.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|(_, i)| i.strong_count() > 0);
    all.iter().filter_map(|(_, i)| i.upgrade()).collect()
}

impl Instance {
    /// Makes a copy of class `id` of `module`, in `state`, set up to play at `rate` in blocks of
    /// at most `max_block`. Main thread.
    pub fn new(module: &Arc<Module>, id: &str, state: &[u8], rate: f32, max_block: usize, instrument: bool) -> Result<Instance, String> {
        Self::routed(module, id, state, rate, max_block, instrument, 1, false)
    }

    fn routed(
        module: &Arc<Module>,
        id: &str,
        state: &[u8],
        rate: f32,
        max_block: usize,
        instrument: bool,
        outputs: u64,
        offline: bool,
    ) -> Result<Instance, String> {
        let name = module.plugins.iter().find(|d| d.id == id).map_or_else(|| id.to_string(), |d| d.name.clone());
        let cid = from_hex(id).ok_or_else(|| format!("{id} is no VST3 class id"))?;
        let host = module.host.clone();
        let edits = Arc::new(Mutex::new(Vec::with_capacity(MAX_EDITS)));
        let handler = ComWrapper::new(Handler { edits: edits.clone(), ..Handler::default() });
        let context = host.as_com_ref::<IHostApplication>().map_or(ptr::null_mut(), |h| h.as_ptr().cast::<FUnknown>());
        let stopped = |code| {
            module.crashed.store(code, Ordering::Release);
            format!("{name} crashed as it started: {}", guard::describe(code))
        };
        let component = module.create::<IComponent>(&cid).map_err(stopped)?.ok_or_else(|| format!("{} has no plugin {name}", module.path.display()))?;
        // Every call into it is guarded, its interfaces asked for too. Once it crashed, nothing it
        // made is let go: that would call its code again, outside the guard.
        macro_rules! crashed {
            ($code:expr, $($made:expr),+) => {{
                std::mem::forget(($($made,)+));
                return Err(stopped($code));
            }};
        }
        // SAFETY: a component the factory made, started as VST3 says, with our host as its context.
        let started = match guard::call(|| unsafe { component.initialize(context) }) {
            Ok(started) => started,
            Err(code) => crashed!(code, component),
        };
        if started != kResultOk {
            return Err(format!("{name} would not start"));
        }
        let processor = match guard::call(|| component.cast::<IAudioProcessor>()) {
            Ok(processor) => processor,
            Err(code) => crashed!(code, component),
        };
        let Some(processor) = processor else { return Err(format!("{name} processes no audio")) };
        // Its controller: a class of its own, or the component itself.
        let mut controller_cid: TUID = [0; 16];
        // SAFETY: the component's own answer, into a plain id.
        let named = match guard::call(|| unsafe { component.getControllerClassId(&mut controller_cid) }) {
            Ok(named) => named == kResultOk,
            Err(code) => crashed!(code, processor, component),
        };
        let own = match named.then(|| module.create::<IEditController>(&controller_cid)).transpose() {
            Ok(own) => own.flatten(),
            Err(code) => crashed!(code, processor, component),
        };
        let (controller, separate) = match own {
            Some(controller) => {
                // SAFETY: as for the component.
                match guard::call(|| unsafe { controller.initialize(context) }) {
                    Ok(ok) => ((ok == kResultOk).then_some(controller), true),
                    Err(code) => crashed!(code, controller, processor, component),
                }
            }
            None => match guard::call(|| component.cast::<IEditController>()) {
                Ok(controller) => (controller, false),
                Err(code) => crashed!(code, processor, component),
            },
        };
        let mut made = Instance {
            module: module.clone(),
            component,
            processor,
            controller,
            separate,
            connected: None,
            _host: host,
            handler,
            edits,
            name,
            ins: Vec::new(),
            outs: Vec::new(),
            events: false,
            emits: false,
            precision: 0,
            mode: 0,
            bend: AtomicU64::new(u64::MAX),
            pressure: AtomicU64::new(u64::MAX),
            feedback: Vec::new(),
            changed: AtomicBool::new(false),
            active: AtomicBool::new(false),
            crashed: AtomicU32::new(0),
            latency: Arc::default(),
            too_large: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            editor: Mutex::new(None),
            params: Vec::new(),
            values: Vec::new(),
        };
        match made.finish(state, rate, max_block, instrument, outputs, offline) {
            Ok(()) => Ok(made),
            Err(error) => {
                // A release invokes the failed plugin again. Leave those references alone.
                if made.crash().is_some() {
                    std::mem::forget(made);
                }
                Err(error)
            }
        }
    }

    fn finish(&mut self, state: &[u8], rate: f32, max_block: usize, instrument: bool, outputs: u64, offline: bool) -> Result<(), String> {
        self.connect()?;
        if let Some(controller) = &self.controller {
            let handler = self.handler.as_com_ref::<IComponentHandler>().map_or(ptr::null_mut(), |h| h.as_ptr());
            // SAFETY: the controller is told where its edits go.
            self.call(|| unsafe { controller.setComponentHandler(handler) })?;
        }
        if !state.is_empty() && !self.load(state) {
            log::warn!("{} did not take its saved state: it starts from its defaults", self.name);
        } else if state.is_empty() {
            self.sync_controller();
        }
        self.set_up(rate, max_block, instrument, outputs, offline)?;
        let params = self.read_params()?;
        let mapped = self.midi_mapping()?;
        (self.params, self.values) = params.into_iter().unzip();
        self.feedback = (0..self.params.len()).map(|_| AtomicU64::new(u64::MAX)).collect();
        self.set_mapping(mapped);
        self.handler.ready.store(!offline, Ordering::Release);
        Ok(())
    }

    fn set_mapping(&self, (bend, pressure): (Option<ParamID>, Option<ParamID>)) {
        for (slot, id) in [(&self.bend, bend), (&self.pressure, pressure)] {
            slot.store(id.map_or(u64::MAX, u64::from), Ordering::Release);
        }
    }

    /// Values cross threads as bits. The sentinel is a NaN, never a valid normalized value.
    fn feedback(&self, changes: &Changes) {
        for queue in changes.queues.iter().take(changes.count.get()) {
            if let Some(&(_, value)) = queue.points.borrow().last()
                && value.is_finite()
                && let Ok(i) = self.params.binary_search_by_key(&queue.id.get(), |p| p.id)
                && let Some(slot) = self.feedback.get(i)
            {
                slot.store(value.clamp(0.0, 1.0).to_bits(), Ordering::Release);
                self.changed.store(true, Ordering::Release);
            }
        }
    }

    fn update_controller(&self) {
        let Some(controller) = &self.controller else { return };
        if self.handler.remap.swap(false, Ordering::AcqRel)
            && let Ok(mapped) = self.midi_mapping()
        {
            self.set_mapping(mapped);
        }
        if self.handler.refresh.swap(false, Ordering::AcqRel) {
            // The controller changed a set of parameters together (for example a program).
            // Discard older processor feedback for them before sending the current values.
            for (param, slot) in self.params.iter().zip(&self.feedback) {
                slot.store(u64::MAX, Ordering::Release);
                if param.automatable {
                    // SAFETY: main thread only, and the id came from this controller.
                    let Ok(value) = self.call(|| unsafe { controller.getParamNormalized(param.id) }) else { return };
                    self.handler.queue_edit(param.id, value);
                }
            }
        }
        if !self.changed.swap(false, Ordering::AcqRel) {
            return;
        }
        for (slot, param) in self.feedback.iter().zip(&self.params) {
            if slot.load(Ordering::Acquire) == u64::MAX {
                continue;
            }
            let value = f64::from_bits(slot.swap(u64::MAX, Ordering::AcqRel));
            // SAFETY: only the main thread touches the controller, with a value for its own parameter.
            if value.is_finite() && self.call(|| unsafe { controller.setParamNormalized(param.id, value) }).is_err() {
                break;
            }
        }
    }

    /// The parameters its controller's MIDI mapping gives the pitch wheel and channel pressure on
    /// the first event bus and channel, where it has a mapping and names them. Asking for the
    /// mapping, the asks and letting it go all run under the guard: a crash in any is an error.
    /// Main thread.
    fn midi_mapping(&self) -> Result<(Option<ParamID>, Option<ParamID>), String> {
        let Some(controller) = self.controller.as_ref() else { return Ok((None, None)) };
        self.call(|| {
            let Some(mapping) = controller.cast::<IMidiMapping>() else { return (None, None) };
            let named = |number: CtrlNumber| {
                let mut id: ParamID = 0;
                // SAFETY: the controller's own answer, into a plain number.
                (unsafe { mapping.getMidiControllerAssignment(0, 0, number, &mut id) } == kResultTrue).then_some(id)
            };
            let found = (named(ControllerNumbers_::kPitchBend as CtrlNumber), named(ControllerNumbers_::kAfterTouch as CtrlNumber));
            drop(mapping);
            found
        })
    }

    /// Its parameters, as its controller describes them: those it hides left out, in order of
    /// id, their range and default in its own units, with the value (0..1) each has now. None
    /// without a controller; an error if it crashed telling them. Main thread.
    fn read_params(&self) -> Result<Vec<(Param, ParamValue)>, String> {
        use ParameterInfo_::ParameterFlags_ as flag;
        let Some(controller) = self.controller.as_ref() else { return Ok(Vec::new()) };
        // SAFETY: the controller's own answers, into plain structs it fills.
        let mut params = self.call(|| unsafe {
            (0..controller.getParameterCount().clamp(0, MOST_PARAMS))
                .filter_map(|i| {
                    let mut info: ParameterInfo = std::mem::zeroed();
                    if controller.getParameterInfo(i, &mut info) != kResultOk || info.flags & flag::kIsHidden != 0 {
                        return None;
                    }
                    let title: Vec<u16> = info.title.iter().take_while(|c| **c != 0).map(|c| u16::from_ne_bytes(c.to_ne_bytes())).collect();
                    let plain = |normal: f64| controller.normalizedParamToPlain(info.id, normal.clamp(0.0, 1.0));
                    let (min, max) = (plain(0.0), plain(1.0));
                    let (min, max) = if min.is_finite() && max.is_finite() { (min.min(max), max.max(min)) } else { (0.0, 1.0) };
                    let default = plain(info.defaultNormalizedValue);
                    let now = controller.getParamNormalized(info.id);
                    let param = Param {
                        id: info.id,
                        name: String::from_utf16_lossy(&title),
                        min,
                        max,
                        default: if default.is_finite() { default.clamp(min, max) } else { min },
                        // What the processor is handed is the controller's own 0..1, however it maps to the units.
                        normal_default: if info.defaultNormalizedValue.is_finite() { info.defaultNormalizedValue.clamp(0.0, 1.0) } else { 0.0 },
                        steps: u32::try_from(info.stepCount).unwrap_or(0),
                        automatable: info.flags & flag::kCanAutomate != 0 && info.flags & flag::kIsReadOnly == 0,
                    };
                    Some((param, if now.is_finite() { now.clamp(0.0, 1.0) } else { 0.0 }))
                })
                .collect::<Vec<_>>()
        })?;
        params.sort_by_key(|(p, _)| p.id);
        params.dedup_by_key(|(p, _)| p.id);
        Ok(params)
    }

    /// Calls into the plugin under the guard; once it crashed, never again.
    fn call<R>(&self, f: impl FnOnce() -> R) -> Result<R, String> {
        if let Some(code) = self.crash() {
            return Err(format!("{} was stopped after {}", self.name, guard::describe(code)));
        }
        guard::call(f).map_err(|code| {
            self.crashed.store(code, Ordering::Release);
            self.module.crashed.store(code, Ordering::Release);
            log::error!("{} was stopped after {}", self.name, guard::describe(code));
            format!("{} was stopped after {}", self.name, guard::describe(code))
        })
    }

    pub fn crash(&self) -> Option<u32> {
        Some(self.crashed.load(Ordering::Acquire)).filter(|code| *code != 0)
    }

    /// Connects a separate controller to its component, both ways.
    fn connect(&mut self) -> Result<(), String> {
        let Some(controller) = self.controller.as_ref().filter(|_| self.separate) else { return Ok(()) };
        let component = &self.component;
        let a = self.call(|| component.cast::<IConnectionPoint>())?;
        let b = match self.call(|| controller.cast::<IConnectionPoint>()) {
            Ok(b) => b,
            Err(error) => {
                std::mem::forget(a);
                return Err(error);
            }
        };
        let (Some(a), Some(b)) = (a, b) else { return Ok(()) };
        // SAFETY: the two ends of the plugin's own connection, connected as VST3 says.
        match self.call(|| unsafe { (a.connect(b.as_ptr()), b.connect(a.as_ptr())) }) {
            Ok(_) => self.connected = Some((a, b)),
            Err(error) => {
                std::mem::forget((a, b));
                return Err(error);
            }
        }
        Ok(())
    }

    /// Hands a separate controller the component's state, so that the two agree.
    fn sync_controller(&self) {
        let Some(controller) = self.controller.as_ref().filter(|_| self.separate) else { return };
        let stream = Stream::of(Vec::new());
        let Some(s) = stream.as_com_ref::<IBStream>() else { return };
        let component = &self.component;
        // SAFETY: the component writes its state into our stream, which the controller then reads.
        let _ = self.call(|| unsafe {
            if component.getState(s.as_ptr()) == kResultOk {
                stream.at.set(0);
                controller.setComponentState(s.as_ptr());
            }
        });
    }

    /// Picks its buses (stereo where it can be), starts the ones played and makes it active at `rate`. Main thread.
    fn set_up(&mut self, rate: f32, max_block: usize, instrument: bool, outputs: u64, offline: bool) -> Result<(), String> {
        let (component, processor) = (&self.component, &self.processor);
        let buses = |kind: i32, direction: i32| {
            // SAFETY: the component's own answers, into plain structs.
            unsafe {
                let count = component.getBusCount(kind, direction).clamp(0, MOST_BUSES);
                (0..count)
                    .map(|i| {
                        let mut info: BusInfo = std::mem::zeroed();
                        if component.getBusInfo(kind, direction, i, &mut info) == kResultOk { info.channelCount.clamp(0, 64) } else { 0 }
                    })
                    .collect::<Vec<i32>>()
            }
        };
        #[allow(clippy::unnecessary_cast)] // C enum is u32 on Unix, i32 on Windows MSVC.
        let (audio, events) = (MediaTypes_::kAudio as i32, MediaTypes_::kEvent as i32);
        #[allow(clippy::unnecessary_cast)]
        let (input, output) = (BusDirections_::kInput as i32, BusDirections_::kOutput as i32);
        let (mut ins, mut outs) = self.call(|| (buses(audio, input), buses(audio, output)))?;
        // Stereo on the buses played, as each bus has it elsewhere.
        let arrangement = |direction: i32, count: usize| -> Vec<SpeakerArrangement> {
            (0..count)
                .map(|i| {
                    let mut kept: SpeakerArrangement = 0;
                    // SAFETY: the processor's own answer, into a plain number.
                    unsafe { processor.getBusArrangement(direction, i as i32, &mut kept) };
                    if i == 0 { SpeakerArr::kStereo } else { kept }
                })
                .collect()
        };
        let (mut want_in, mut want_out) = self.call(|| (arrangement(input, ins.len()), arrangement(output, outs.len())))?;
        // SAFETY: arrangements for every bus there is, as VST3 asks.
        let arranged =
            self.call(|| unsafe { processor.setBusArrangements(want_in.as_mut_ptr(), want_in.len() as i32, want_out.as_mut_ptr(), want_out.len() as i32) })?;
        if arranged != kResultOk {
            log::info!("{} kept its own bus layout", self.name);
        }
        (ins, outs) = self.call(|| (buses(audio, input), buses(audio, output)))?;
        let (has_events, mut emits) = self.call(|| (!buses(events, input).is_empty(), !buses(events, output).is_empty()))?;
        let inputs = handed(&ins).len();
        let count = handed(&outs).len();
        if inputs != ins.len() || count != outs.len() {
            return Err(format!("{} needs more than {MOST_CHANNELS} audio channels", self.name));
        }
        if instrument && count < 64 && outputs >> count != 0 {
            return Err(format!("{} does not provide the selected output", self.name));
        }
        // A processor may implement only one precision. Keep the entire conversion bridge
        // outside the callback and retry realtime setup for effects that decline offline.
        let modes = if offline { [ProcessModes_::kOffline, ProcessModes_::kRealtime] } else { [ProcessModes_::kRealtime; 2] };
        let mut setup =
            ProcessSetup { processMode: 0, symbolicSampleSize: 0, maxSamplesPerBlock: max_block.min(i32::MAX as usize) as i32, sampleRate: f64::from(rate) };
        // SAFETY: the buses played are switched on, the rest left off; then the setup and activation, as VST3 orders them.
        let active = self.call(|| unsafe {
            for i in 0..inputs {
                // The mixer's key signal is the first auxiliary input of an effect.
                component.activateBus(audio, input, i as i32, u8::from(!instrument && i < 2));
            }
            for i in 0..count {
                let on = i == 0 || (instrument && outputs & (1u64 << i) != 0);
                let answer = component.activateBus(audio, output, i as i32, u8::from(on));
                if i > 0 && on && answer != kResultOk {
                    return false;
                }
            }
            if has_events {
                component.activateBus(events, input, 0, 1);
            }
            if emits {
                emits = component.activateBus(events, output, 0, 1) == kResultOk;
            }
            for mode in modes.into_iter().take(if offline { 2 } else { 1 }) {
                for precision in [SymbolicSampleSizes_::kSample32, SymbolicSampleSizes_::kSample64] {
                    setup.processMode = i64::from(mode) as i32;
                    setup.symbolicSampleSize = i64::from(precision) as i32;
                    let support = processor.canProcessSampleSize(setup.symbolicSampleSize);
                    if support != kResultOk && !(support == kNotImplemented && precision == SymbolicSampleSizes_::kSample32) {
                        continue;
                    }
                    if processor.setupProcessing(&mut setup) == kResultOk {
                        return component.setActive(1) == kResultOk;
                    }
                }
            }
            false
        })?;
        if !active {
            return Err(format!("{} would not play at {rate} Hz", self.name));
        }
        self.emits = emits;
        self.mode = setup.processMode;
        self.precision = setup.symbolicSampleSize;
        self.active.store(true, Ordering::Release);
        // SAFETY: the processor's own answer.
        let late = self.call(|| unsafe { processor.getLatencySamples() })?;
        self.latency.store(late, Ordering::Release);
        (self.ins, self.outs, self.events) = (ins, outs, has_events);
        Ok(())
    }

    /// Its state as it saves it: the component's, then a separate controller's. Main thread. None,
    /// with `too_large` set, where either is more than a state may be: a part of it is not its state.
    /// None too, with `failed` set, where either fails, but for a controller that has no state of
    /// its own.
    pub fn save(&self) -> Option<Vec<u8>> {
        self.too_large.store(false, Ordering::Release);
        self.failed.store(false, Ordering::Release);
        let failed = || self.failed.store(true, Ordering::Release);
        // The bytes, or what it answered instead; None where it crashed or gave too much.
        let state = |save: &dyn Fn(*mut IBStream) -> tresult| -> Option<Result<Vec<u8>, tresult>> {
            let stream = Stream::of(Vec::new());
            let s = stream.as_com_ref::<IBStream>()?;
            let saved = self.call(|| save(s.as_ptr()));
            // Also where it crashed after that.
            if stream.full.get() {
                self.too_large.store(true, Ordering::Release);
                return None;
            }
            let Ok(saved) = saved else {
                failed();
                return None;
            };
            Some(if saved == kResultOk { Ok(stream.bytes.take()) } else { Err(saved) })
        };
        let component = &self.component;
        // SAFETY: the component's own state call, into our stream.
        let own = match state(&|s| unsafe { component.getState(s) })? {
            Ok(bytes) => bytes,
            Err(answer) if answer == kNotImplemented => return None,
            Err(_) => {
                failed();
                return None;
            }
        };
        let theirs = match self.controller.as_ref().filter(|_| self.separate) {
            // SAFETY: as above, for the controller.
            Some(controller) => match state(&|s| unsafe { controller.getState(s) })? {
                Ok(bytes) => bytes,
                Err(answer) if answer == kNotImplemented => Vec::new(),
                Err(_) => {
                    failed();
                    return None;
                }
            },
            None => Vec::new(),
        };
        let state = loopcraft_project::hosted::vstpreset::pack(&own, &theirs);
        if state.is_none() {
            self.too_large.store(true, Ordering::Release);
        }
        state
    }

    /// Sets its state to the bytes saved in the project.
    fn load(&self, bytes: &[u8]) -> bool {
        let Some((own, theirs)) = loopcraft_project::hosted::vstpreset::split(bytes) else { return false };
        let read = |bytes: &[u8], load: &dyn Fn(*mut IBStream) -> tresult| {
            let stream = Stream::of(bytes.to_vec());
            stream.as_com_ref::<IBStream>().is_some_and(|s| self.call(|| load(s.as_ptr())).is_ok_and(|r| r == kResultOk))
        };
        let component = &self.component;
        // SAFETY: the component reads its state from our stream.
        let ok = read(own, &|s| unsafe { component.setState(s) });
        if let Some(controller) = self.controller.as_ref() {
            // SAFETY: the controller is told the component's state, then its own.
            read(own, &|s| unsafe { controller.setComponentState(s) });
            if self.separate && !theirs.is_empty() {
                read(theirs, &|s| unsafe { controller.setState(s) });
            }
        }
        ok
    }

    pub fn has_editor(&self) -> bool {
        crate::editor::WINDOWS && self.controller.is_some()
    }

    /// Shows its editor in a window of ours. Main thread.
    pub fn open_editor(&self, title: &str) -> Result<(), String> {
        let showing = self.editor.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(editor) = showing.as_ref().filter(|e| !e.window.closed()) {
            editor.window.raise();
            return Ok(());
        }
        drop(showing);
        self.close_editor();
        let controller = self.controller.clone().ok_or_else(|| format!("{} has no editor", self.name))?;
        // SAFETY: the controller makes its editor's view; `ComPtr` takes the reference.
        let view =
            self.call(|| unsafe { ComPtr::from_raw(controller.createView(ViewType::kEditor)) })?.ok_or_else(|| format!("{} has no editor", self.name))?;
        // SAFETY: the view's own answers, into plain data.
        let (supported, rect, resizable) = self.call(|| unsafe {
            let mut rect = ViewRect { left: 0, top: 0, right: 640, bottom: 480 };
            view.getSize(&mut rect);
            (view.isPlatformTypeSupported(PLATFORM) == kResultTrue, rect, view.canResize() == kResultTrue)
        })?;
        if !supported {
            return Err(format!("{} cannot show its editor in a window of ours", self.name));
        }
        let (width, height) = (rect.right.saturating_sub(rect.left).clamp(16, 8192) as u32, rect.bottom.saturating_sub(rect.top).clamp(16, 8192) as u32);
        let mut window = crate::editor::Window::open(title, width, height, resizable)?;
        let frame = ComWrapper::new(Frame::new(window.handle()));
        let frame_ptr = frame.as_com_ref::<IPlugFrame>().map_or(ptr::null_mut(), |f| f.as_ptr());
        // SAFETY: the view is given its frame and embedded in our window, as VST3 orders it.
        let attached = self.call(|| unsafe {
            view.setFrame(frame_ptr);
            view.attached(window.handle(), PLATFORM)
        });
        if attached != Ok(kResultOk) {
            // SAFETY: as above.
            let _ = self.call(|| unsafe { view.setFrame(ptr::null_mut()) });
            // What it set its run loop to before it failed goes with it.
            frame.stop();
            return Err(attached.err().unwrap_or_else(|| format!("{} would not show its editor in a window of ours", self.name)));
        }
        if let Some((max_w, max_h)) = crate::editor::max_client_size(resizable)
            && (width > max_w || height > max_h)
        {
            // SAFETY: the attached view and all its optional interfaces are used under the guard.
            let fitted = self.call(|| unsafe {
                if resizable {
                    let mut fit = ViewRect { left: 0, top: 0, right: width.min(max_w) as i32, bottom: height.min(max_h) as i32 };
                    view.checkSizeConstraint(&mut fit);
                    if let Some(size) = extent(&fit)
                        && size.0 <= max_w
                        && size.1 <= max_h
                        && view.onSize(&mut fit) == kResultOk
                    {
                        return Some(size);
                    }
                }
                let scale = view.cast::<IPlugViewContentScaleSupport>()?;
                let factor = (max_w as f32 / width as f32).min(max_h as f32 / height as f32).clamp(0.5, 1.0);
                let mut fit = rect;
                if scale.setContentScaleFactor(factor) == kResultOk && view.getSize(&mut fit) == kResultOk { extent(&fit) } else { None }
            })?;
            if let Some((w, h)) = fitted {
                window.resize(w, h);
            }
        }
        window.show();
        *self.editor.lock().unwrap_or_else(PoisonError::into_inner) = Some(Editor { view, frame, window });
        Ok(())
    }

    pub fn editor_open(&self) -> bool {
        self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|e| !e.window.closed())
    }

    /// Takes its editor down, and the window it was in. Main thread.
    pub fn close_editor(&self) {
        let Some(editor) = self.editor.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        // SAFETY: the view is taken out of our window and let go of its frame, as VST3 orders it.
        let _ = self.call(|| unsafe {
            editor.view.removed();
            editor.view.setFrame(ptr::null_mut());
        });
        editor.frame.stop();
        if self.crash().is_some() {
            std::mem::forget(editor.view);
        }
    }

    /// Runs what its editor's run loop has due, and an editor closed by the user goes; when its
    /// run loop's next timer is due. Main thread.
    pub(crate) fn idle(&self) -> Option<Instant> {
        // Oversampling and look-ahead changes can keep the instance and its editor open.
        if self.handler.remeasure.swap(false,Ordering::AcqRel)
            // SAFETY: this query runs on the app thread after the callback has returned.
            && let Ok(delay) = self.call(|| unsafe { self.processor.getLatencySamples() })
            && self.latency.swap(delay,Ordering::AcqRel) != delay
        {
            RESTART_PENDING.store(true, Ordering::Release);
        }
        self.update_controller();
        let due = self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|e| e.frame.due());
        if let Some((files, timers)) = due {
            let frame = || self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|e| e.frame.clone());
            for ((id, handler, fd), ended) in files {
                // One that a handler before it let go of is not called.
                if !frame().is_some_and(|f| f.watches(id)) {
                    continue;
                }
                // SAFETY: a handler the editor registered, called on the main thread as VST3 asks.
                let _ = self.call(|| unsafe { handler.onFDIsSet(fd) });
                if ended && let Some(f) = frame() {
                    f.forget(id);
                }
            }
            for handler in timers {
                if !frame().is_some_and(|f| f.times(&handler)) {
                    continue;
                }
                // SAFETY: as above.
                let _ = self.call(|| unsafe { handler.onTimer() });
            }
        }
        // A window the user resized: its editor is told the size, as far as it takes it, and the
        // window is made the size it took, or the one it still has when it refuses.
        let resized = self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|e| e.window.user_size().map(|size| (e.view.clone(), size)));
        if let Some((view, (width, height))) = resized {
            let side = |n: u32| i32::try_from(n).unwrap_or(i32::MAX);
            // SAFETY: the editor's view, asked on the main thread to fit the size, then given it.
            let has = self.call(|| unsafe {
                let mut rect = ViewRect { left: 0, top: 0, right: side(width), bottom: side(height) };
                view.checkSizeConstraint(&mut rect);
                let has = view.onSize(&mut rect) == kResultOk || view.getSize(&mut rect) == kResultOk;
                has.then_some(rect)
            });
            if let Ok(has) = has
                && let Some(editor) = self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
            {
                match has.as_ref().and_then(extent) {
                    Some((width, height)) => editor.window.resize(width, height),
                    None => editor.window.revert(),
                }
            }
        }
        let closed = self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|e| e.window.closed() || self.crash().is_some());
        if closed {
            self.close_editor();
        }
        self.editor.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|e| e.frame.next())
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.close_editor();
        let active = self.active.load(Ordering::Acquire);
        let (component, controller, connected, separate) = (&self.component, self.controller.as_ref(), self.connected.take(), self.separate);
        // SAFETY: the last use of the plugin, on the main thread ([`Vst3`] posts it there), taken
        // down as VST3 orders it. One that crashed is left as it is.
        let _ = self.call(|| unsafe {
            if active {
                component.setActive(0);
            }
            if let Some((a, b)) = &connected {
                a.disconnect(b.as_ptr());
                b.disconnect(a.as_ptr());
            }
            if let (Some(controller), true) = (controller, separate) {
                controller.setComponentHandler(ptr::null_mut());
                controller.terminate();
            }
            component.terminate();
        });
    }
}

/// The channels of each of `buses` handed over: every bus, up to [`MOST_CHANNELS`] all told.
fn handed(buses: &[i32]) -> Vec<usize> {
    let mut total = 0;
    buses
        .iter()
        .map(|n| (*n).max(0) as usize)
        .take_while(|n| {
            total += n;
            total <= MOST_CHANNELS
        })
        .collect()
}

/// Lays out `buses` with `channels` each, in order, as the next channels of `ptrs`.
fn lay<T>(buses: &mut Vec<AudioBusBuffers>, ptrs: &mut [*mut T], channels: &[usize], wrap: impl Fn(*mut *mut T) -> AudioBusBuffers__type0) {
    buses.clear();
    let mut at = 0;
    for count in channels {
        let count = (*count).min(ptrs.len().saturating_sub(at));
        let first = ptrs.get_mut(at..).filter(|_| count > 0).map_or(ptr::null_mut(), <[_]>::as_mut_ptr);
        buses.push(AudioBusBuffers { numChannels: count as i32, silenceFlags: 0, __field0: wrap(first) });
        at += count;
    }
}

/// Conversion storage for processors requiring 64-bit samples. Both planes and the pointer
/// tables are allocated once. Rebuild the pointers each block in case the processor rewrote them.
struct Wide {
    input: Vec<Vec<f64>>,
    output: Vec<Vec<f64>>,
    ins: Vec<*mut f64>,
    outs: Vec<*mut f64>,
}

impl Wide {
    fn new(ins: usize, outs: usize, frames: usize) -> Self {
        let plane = |count| (0..count).map(|_| vec![0.0; frames]).collect();
        Self { input: plane(ins), output: plane(outs), ins: Vec::with_capacity(ins), outs: Vec::with_capacity(outs) }
    }

    fn prepare<'a>(&mut self, sources: impl Iterator<Item = &'a Vec<f32>>, frames: usize) {
        self.ins.clear();
        self.outs.clear();
        for (dst, src) in self.input.iter_mut().zip(sources) {
            for (d, s) in dst.iter_mut().zip(src).take(frames) {
                *d = f64::from(*s);
            }
            self.ins.push(dst.as_mut_ptr());
        }
        for dst in &mut self.output {
            dst[..frames].fill(0.0);
            self.outs.push(dst.as_mut_ptr());
        }
    }

    fn copy_to<'a>(&self, targets: impl Iterator<Item = &'a mut [f32]>, frames: usize) {
        for (src, dst) in self.output.iter().zip(targets) {
            for (d, s) in dst.iter_mut().zip(src).take(frames) {
                let sample = *s as f32;
                *d = if sample.is_finite() { sample } else { 0.0 };
            }
        }
    }
}

/// A copy of a VST3 plugin as the render plays it.
pub struct Vst3 {
    instance: Option<Arc<Instance>>,
    handle: u64,
    instrument: bool,
    processing: bool,
    /// The rate it plays at.
    rate: f64,
    events: ComWrapper<Events>,
    emitted: ComWrapper<Events>,
    changes: ComWrapper<Changes>,
    /// The parameter changes it reports in a block.
    reported: ComWrapper<Changes>,
    /// The parameter changes of the next block.
    pending: Vec<Change>,
    /// The value (0..1) each of its parameters was last sent, in the order of `Instance::params`:
    /// where a change jumps from.
    last: Vec<ParamValue>,
    /// The sound handed to an effect, and room for output channels past the render's two.
    input: Vec<Vec<f32>>,
    extra: Vec<Vec<f32>>,
    /// Additional buses, including the mixer key input and routable instrument outputs.
    aux_in: Vec<Vec<f32>>,
    aux_out: Vec<Vec<f32>>,
    rendered: usize,
    wide: Option<Wide>,
    max_block: usize,
    /// The channels of each bus handed over ([`handed`]).
    in_layout: Vec<usize>,
    out_layout: Vec<usize>,
    /// Every channel of every bus, bus by bus, and the buses as a block hands them over.
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    in_buses: Vec<AudioBusBuffers>,
    out_buses: Vec<AudioBusBuffers>,
}

// SAFETY: the pointers it holds point into its own buffers, used only by the one thread that holds it.
unsafe impl Send for Vst3 {}

/// Makes a copy of class `id` of the bundle at `path` for the render. Any thread: the making
/// itself is done on the main thread.
pub fn load(path: &Path, id: &str, state: &[u8], rate: f32, max_block: usize) -> Result<Box<dyn Played>, String> {
    load_routed(path, id, state, rate, max_block, 1, false)
}

pub(crate) fn load_routed(path: &Path, id: &str, state: &[u8], rate: f32, max_block: usize, outputs: u64, offline: bool) -> Result<Box<dyn Played>, String> {
    let (path, id, state) = (path.to_path_buf(), id.to_string(), state.to_vec());
    main_thread::run(move || {
        let module = Module::open(&path)?;
        let instrument = module.plugins.iter().find(|d| d.id == id).is_some_and(|d| d.instrument);
        let instance = Instance::routed(&module, &id, &state, rate, max_block, instrument, outputs, offline)?;
        Ok(Box::new(Vst3::new(instance, instrument, rate, max_block)) as Box<dyn Played>)
    })?
}

impl Vst3 {
    fn new(instance: Instance, instrument: bool, rate: f32, max_block: usize) -> Vst3 {
        let ins = instance.ins.first().copied().unwrap_or(0).max(0) as usize;
        let outs = instance.outs.first().copied().unwrap_or(0).max(0) as usize;
        let (in_layout, out_layout) = (handed(&instance.ins), handed(&instance.outs));
        let handle = NEXT.fetch_add(1, Ordering::Relaxed);
        let last = instance.values.clone();
        let wide = (i64::from(instance.precision) == i64::from(SymbolicSampleSizes_::kSample64))
            .then(|| Wide::new(in_layout.iter().sum(), out_layout.iter().sum(), max_block));
        let instance = Arc::new(instance);
        INSTANCES.lock().unwrap_or_else(PoisonError::into_inner).push((handle, Arc::downgrade(&instance)));
        let room = |n: usize| (0..n).map(|_| vec![0.0; max_block]).collect::<Vec<_>>();
        Vst3 {
            handle,
            instrument,
            processing: false,
            rate: f64::from(rate),
            events: ComWrapper::new(Events { writable: Cell::new(0), list: RefCell::new(Vec::with_capacity(1024)) }),
            emitted: ComWrapper::new(Events { writable: Cell::new(0), list: RefCell::new(Vec::with_capacity(if instance.emits { 1024 } else { 0 })) }),
            instance: Some(instance),
            changes: Changes::new(),
            reported: Changes::new(),
            pending: Vec::with_capacity(MAX_EDITS),
            last,
            input: room(ins),
            extra: room(outs.saturating_sub(2)),
            rendered: 0,
            wide,
            max_block,
            aux_in: room(in_layout.iter().skip(1).sum()),
            aux_out: room(out_layout.iter().skip(1).sum()),
            in_ptrs: Vec::with_capacity(in_layout.iter().sum()),
            out_ptrs: Vec::with_capacity(out_layout.iter().sum::<usize>().max(2)),
            in_buses: Vec::with_capacity(in_layout.len()),
            out_buses: Vec::with_capacity(out_layout.len()),
            in_layout,
            out_layout,
        }
    }
}

/// Where the song is, as VST3 tells a plugin playing at `rate`: its tempo, signature, play state
/// and position in samples and in quarter notes, including the active loop.
fn context_of(t: &Transport, rate: f64) -> ProcessContext {
    use ProcessContext_::StatesAndFlags_ as flag;
    let music = |quarters: f64| if quarters.is_finite() { quarters } else { 0.0 };
    #[allow(clippy::unnecessary_cast)] // C enum is u32 on Unix, i32 on Windows MSVC.
    let known = (flag::kTempoValid | flag::kTimeSigValid | flag::kProjectTimeMusicValid | flag::kBarPositionValid) as u32;
    #[allow(clippy::unnecessary_cast)]
    let playing = if t.playing { flag::kPlaying as u32 } else { 0 };
    #[allow(clippy::unnecessary_cast)]
    let cycling = if t.cycle.is_some() { (flag::kCycleActive | flag::kCycleValid) as u32 } else { 0 };
    ProcessContext {
        state: known | playing | cycling,
        sampleRate: rate,
        // The render's own count of frames: one played is one more, however the seconds round.
        projectTimeSamples: t.samples.max(0),
        systemTime: 0,
        continousTimeSamples: 0,
        projectTimeMusic: music(t.quarters),
        barPositionMusic: music(t.bar_start),
        cycleStartMusic: t.cycle.map_or(0.0, |c| music(c.start)),
        cycleEndMusic: t.cycle.map_or(0.0, |c| music(c.end)),
        tempo: if t.tempo.is_finite() && t.tempo > 0.0 { t.tempo } else { 120.0 },
        timeSigNumerator: i32::try_from(t.beats.max(1)).unwrap_or(i32::MAX),
        timeSigDenominator: i32::try_from(t.unit.max(1)).unwrap_or(i32::MAX),
        chord: Chord { keyNote: 0, rootNote: 0, chordMask: 0 },
        smpteOffsetSubframes: 0,
        frameRate: FrameRate { framesPerSecond: 0, flags: 0 },
        samplesToNextClock: 0,
    }
}

/// Copy a stereo feed into a negotiated bus without assuming the source spans the block.
fn feed(bus: &mut [Vec<f32>], frames: usize, [l, r]: [&[f32]; 2]) {
    let n = frames.min(l.len()).min(r.len());
    let mono = bus.len() == 1;
    for (channel, side) in bus.iter_mut().enumerate() {
        let out = &mut side[..frames];
        if mono {
            for ((sample, a), b) in out.iter_mut().zip(l).zip(r) {
                *sample = (a + b) * 0.5;
            }
        } else if channel < 2 {
            let src = if channel == 0 { l } else { r };
            out[..n].copy_from_slice(&src[..n]);
        } else {
            out.fill(0.0);
        }
        out[n..].fill(0.0);
    }
}

impl Vst3 {
    fn block(&mut self, notes: &[Note], transport: &Transport, l: &mut [f32], r: &mut [f32], key: [&[f32]; 2]) {
        self.rendered = 0;
        let Some(instance) = self.instance.as_ref().filter(|i| i.crash().is_none()) else {
            if self.instrument {
                l.fill(0.0);
                r.fill(0.0);
            }
            self.pending.clear();
            return;
        };
        let frames = [&self.input, &self.extra, &self.aux_in, &self.aux_out]
            .into_iter()
            .fold(l.len().min(r.len()).min(self.max_block), |frames, room| frames.min(room.first().map_or(usize::MAX, Vec::len)));
        if frames == 0 {
            self.pending.clear();
            return;
        }
        AUDIO.with(|audio| audio.set(true));
        let processor = &instance.processor;
        if !self.processing {
            // SAFETY: an active plugin, on the thread that renders it.
            self.processing = matches!(instance.call(|| unsafe { processor.setProcessing(1) }), Ok(kResultOk | kNotImplemented));
            if !self.processing {
                AUDIO.with(|audio| audio.set(false));
                self.pending.clear();
                if self.instrument {
                    l.fill(0.0);
                    r.fill(0.0);
                }
                return;
            }
        }
        let mut context = context_of(transport, self.rate);
        // The notes, as VST3 events on the event bus.
        {
            let mut list = self.events.list.borrow_mut();
            list.clear();
            // Channel pressure and the pitch wheel are no events in VST3: they go as parameters, below.
            let sent = |n: &&Note| n.vel.is_finite() && (n.at as usize) < frames && instance.events && matches!(n.touch, Touch::Key | Touch::Pressure);
            let room = list.capacity();
            list.extend(notes.iter().filter(sent).take(room).map(|n| {
                let pitch = i16::from(n.key.min(127));
                let (kind, body) = if n.touch == Touch::Pressure {
                    let pressed = PolyPressureEvent { channel: 0, pitch, pressure: n.vel.clamp(0.0, 1.0), noteId: -1 };
                    (Event_::EventTypes_::kPolyPressureEvent, Event__type0 { polyPressure: pressed })
                } else if n.vel > 0.0 {
                    let on = NoteOnEvent { channel: 0, pitch, tuning: 0.0, velocity: n.vel.clamp(0.0, 1.0), length: 0, noteId: n.note_id };
                    (Event_::EventTypes_::kNoteOnEvent, Event__type0 { noteOn: on })
                } else {
                    let off = NoteOffEvent { channel: 0, pitch, velocity: 0.0, noteId: n.note_id, tuning: 0.0 };
                    (Event_::EventTypes_::kNoteOffEvent, Event__type0 { noteOff: off })
                };
                Event {
                    busIndex: 0,
                    sampleOffset: n.at as i32,
                    ppqPosition: if transport.playing && self.rate > 0.0 {
                        context.projectTimeMusic + f64::from(n.at) * context.tempo / (60.0 * self.rate)
                    } else {
                        context.projectTimeMusic
                    },
                    flags: Event_::EventFlags_::kIsLive as u16,
                    r#type: kind as u16,
                    __field0: body,
                }
            }));
        }
        // The edits its editor made since the last block, at its start.
        self.changes.clear();
        if let Ok(mut edits) = instance.edits.try_lock() {
            for (id, value) in edits.drain(..) {
                if let Some(queue) = self.changes.queue(id).and_then(|at| self.changes.queues.get(at)) {
                    queue.jump(0, value, value);
                }
                if let Ok(at) = instance.params.binary_search_by_key(&id, |p| p.id)
                    && let Some(was) = self.last.get_mut(at)
                {
                    *was = value;
                }
            }
        }
        // The automation's, on the block's frames, to the parameters it may change. A change is a
        // jump: the value it comes from stays to the frame before (a plugin that ramps between
        // points would otherwise start toward it early).
        let end = frames as int32 - 1;
        for c in self.pending.drain(..) {
            let Ok(at) = instance.params.binary_search_by_key(&c.id, |p| p.id) else { continue };
            if !c.value.is_finite() || !instance.params[at].automatable {
                continue;
            }
            let (frame, value) = (int32::try_from(c.at).unwrap_or(int32::MAX).min(end), f64::from(c.value.clamp(0.0, 1.0)));
            if let Some(queue) = self.changes.queue(c.id).and_then(|q| self.changes.queues.get(q)) {
                queue.jump(frame, value, self.last.get(at).copied().unwrap_or(value));
            }
            if let Some(was) = self.last.get_mut(at) {
                *was = value;
            }
        }
        // The pitch wheel and channel pressure, at their frames, on the parameters its MIDI
        // mapping gives them; a plugin without one is not handed them.
        for n in notes.iter().filter(|n| (n.at as usize) < frames && n.vel.is_finite()) {
            let (id, value) = match n.touch {
                Touch::Bend => (u32::try_from(instance.bend.load(Ordering::Acquire)).ok(), (f64::from(n.vel.clamp(-1.0, 1.0)) + 1.0) * 0.5),
                Touch::ChannelPressure => (u32::try_from(instance.pressure.load(Ordering::Acquire)).ok(), f64::from(n.vel.clamp(0.0, 1.0))),
                Touch::Key | Touch::Pressure => continue,
            };
            if let Some(queue) = id.and_then(|id| self.changes.queue(id)).and_then(|at| self.changes.queues.get(at)) {
                queue.put_newest(n.at as int32, value);
            }
        }
        // Room for parameter feedback, including plugin meters.
        self.reported.clear();

        let ins = self.input.len();
        feed(&mut self.input, frames, if self.instrument { [&[], &[]] } else { [l, r] });
        self.in_ptrs.clear();
        self.in_ptrs.extend(self.input.iter_mut().map(|side| side.as_mut_ptr()));
        // An inactive input still gets valid, freshly cleared buffers.
        let aux = self.in_layout.get(1).copied().unwrap_or_default().min(self.aux_in.len());
        let (first, rest) = self.aux_in.split_at_mut(aux);
        feed(first, frames, key);
        for side in rest.iter_mut().chain(&mut self.aux_out) {
            side[..frames].fill(0.0);
        }
        self.in_ptrs.extend(self.aux_in.iter_mut().map(|side| side.as_mut_ptr()));
        let declared = instance.outs.first().copied().unwrap_or(0).max(0) as usize;
        self.out_ptrs.clear();
        if declared > 0 {
            self.out_ptrs.push(l.as_mut_ptr());
        }
        if declared > 1 {
            self.out_ptrs.push(r.as_mut_ptr());
        }
        self.out_ptrs.extend(self.extra.iter_mut().map(|side| side.as_mut_ptr()));
        self.out_ptrs.extend(self.aux_out.iter_mut().map(|side| side.as_mut_ptr()));
        // Every bus it has is handed over with the channels it is arranged for, as VST3 asks: a
        // plugin may play nothing until it is.
        if let Some(wide) = &mut self.wide {
            wide.prepare(self.input.iter().chain(&self.aux_in), frames);
            let wrap = |channels| AudioBusBuffers__type0 { channelBuffers64: channels };
            lay(&mut self.in_buses, &mut wide.ins, &self.in_layout, wrap);
            lay(&mut self.out_buses, &mut wide.outs, &self.out_layout, wrap);
        } else {
            let wrap = |channels| AudioBusBuffers__type0 { channelBuffers32: channels };
            lay(&mut self.in_buses, &mut self.in_ptrs, &self.in_layout, wrap);
            lay(&mut self.out_buses, &mut self.out_ptrs, &self.out_layout, wrap);
        }
        let (events, changes, reported) =
            (self.events.as_com_ref::<IEventList>(), self.changes.as_com_ref::<IParameterChanges>(), self.reported.as_com_ref::<IParameterChanges>());
        self.emitted.list.borrow_mut().clear();
        self.emitted.writable.set(if instance.emits { frames } else { 0 });
        let mut data = ProcessData {
            processMode: instance.mode,
            symbolicSampleSize: instance.precision,
            numSamples: frames as i32,
            numInputs: self.in_buses.len() as i32,
            numOutputs: self.out_buses.len() as i32,
            inputs: if self.in_buses.is_empty() { ptr::null_mut() } else { self.in_buses.as_mut_ptr() },
            outputs: if self.out_buses.is_empty() { ptr::null_mut() } else { self.out_buses.as_mut_ptr() },
            inputParameterChanges: changes.map_or(ptr::null_mut(), |c| c.as_ptr()),
            outputParameterChanges: reported.map_or(ptr::null_mut(), |c| c.as_ptr()),
            inputEvents: events.map_or(ptr::null_mut(), |e| e.as_ptr()),
            outputEvents: self.emitted.as_com_ref::<IEventList>().filter(|_| instance.emits).map_or(ptr::null_mut(), |e| e.as_ptr()),
            processContext: &mut context,
        };
        if self.instrument || declared == 0 {
            l[..frames].fill(0.0);
            r[..frames].fill(0.0);
        }
        // SAFETY: an active, processing plugin on the render's thread; every buffer and list named
        // in `data` lives until the call returns.
        let done = instance.call(|| unsafe { processor.process(&mut data) });
        self.emitted.writable.set(0);
        AUDIO.with(|audio| audio.set(false));
        match done {
            Ok(kResultOk) => {
                if let Some(wide) = &self.wide {
                    let main = [&mut *l, &mut *r].into_iter().take(declared.min(2));
                    let rest = self.extra.iter_mut().chain(&mut self.aux_out).map(Vec::as_mut_slice);
                    wide.copy_to(main.chain(rest), frames);
                }
                self.rendered = frames;
                instance.feedback(&self.changes);
                instance.feedback(&self.reported);
                if declared == 1 {
                    r[..frames].copy_from_slice(&l[..frames]);
                }
            }
            _ => {
                l[..frames].fill(0.0);
                r[..frames].fill(0.0);
                if !self.instrument && ins > 0 {
                    for (out, side) in [&mut *l, &mut *r].into_iter().zip(self.input.iter().cycle()) {
                        out[..frames].copy_from_slice(&side[..frames]);
                    }
                }
            }
        }
    }
}

impl Played for Vst3 {
    fn process(&mut self, notes: &[Note], transport: &Transport, l: &mut [f32], r: &mut [f32]) {
        self.block(notes, transport, l, r, [&[], &[]]);
    }

    fn process_effect(&mut self, transport: &Transport, l: &mut [f32], r: &mut [f32], key: [&[f32]; 2]) {
        self.block(&[], transport, l, r, key);
    }

    fn output_count(&self) -> usize {
        self.out_layout.len()
    }

    fn output(&self, bus: usize) -> Option<[&[f32]; 2]> {
        let channels = *self.out_layout.get(bus)?;
        if self.rendered == 0 || bus == 0 || channels == 0 {
            return None;
        }
        let start = self.out_layout.get(1..bus)?.iter().sum::<usize>();
        let side = |i: usize| self.aux_out.get(i)?.get(..self.rendered);
        Some([side(start)?, side(start + usize::from(channels > 1))?])
    }

    fn emits_midi(&self) -> bool {
        self.instance.as_ref().is_some_and(|i| i.emits)
    }

    fn visit_midi(&self, send: &mut dyn FnMut(usize, [u8; 3])) {
        if self.rendered > 0 {
            for event in self.emitted.list.borrow().iter() {
                if let Some(bytes) = midi_bytes(event) {
                    send(event.sampleOffset as usize, bytes);
                }
            }
        }
    }

    fn restart_flag(&self) -> Option<Arc<AtomicBool>> {
        Some(self.instance.as_ref()?.handler.restart.clone())
    }

    fn control(&self) -> Option<Control> {
        let weak = Arc::downgrade(self.instance.as_ref()?);
        Some(Arc::new(move |id, value| {
            let weak = weak.clone();
            main_thread::run(move || {
                let instance = weak.upgrade().ok_or("the plugin has been unloaded")?;
                let Some(controller) = &instance.controller else { return Err("the plugin has no controller".to_string()) };
                let valid = instance.params.binary_search_by_key(&id, |p| p.id).ok().and_then(|n| instance.params.get(n)).is_some_and(|p| p.automatable);
                if !valid || !value.is_finite() {
                    return Err("invalid plugin parameter or value".to_string());
                }
                let value = f64::from(value.clamp(0.0, 1.0));
                // SAFETY: the live controller is called on the main thread with a normalized value.
                if instance.call(|| unsafe { controller.setParamNormalized(id, value) })? != kResultOk {
                    return Err("the plugin declined this parameter change".to_string());
                }
                if instance.handler.queue_edit(id, value) != kResultOk {
                    return Err("too many pending plugin edits".to_string());
                }
                Ok(())
            })?
        }))
    }

    fn silence(&mut self) {
        let Some(instance) = self.instance.as_ref() else { return };
        if self.processing {
            let processor = &instance.processor;
            // SAFETY: the render's thread; stopping lets the plugin drop what it holds.
            let _ = instance.call(|| unsafe { processor.setProcessing(0) });
            self.processing = false;
        }
    }

    fn save(&mut self) -> Option<Vec<u8>> {
        self.saver().and_then(|read| read())
    }

    fn too_large(&self) -> bool {
        self.instance.as_ref().is_some_and(|instance| instance.too_large.load(Ordering::Acquire))
    }

    fn failed(&self) -> bool {
        self.instance.as_ref().is_some_and(|instance| instance.failed.load(Ordering::Acquire))
    }

    fn saver(&self) -> Option<Saver> {
        let instance = self.instance.clone()?;
        Some(Box::new(move || main_thread::run(move || instance.save()).ok().flatten()))
    }

    fn handle(&self) -> u64 {
        self.handle
    }

    fn live_latency(&self) -> Option<Arc<AtomicU32>> {
        Some(self.instance.as_ref()?.latency.clone())
    }

    fn latency(&self) -> usize {
        self.instance.as_ref().map_or(0, |instance| instance.latency.load(Ordering::Acquire) as usize)
    }

    fn params(&self) -> Vec<Param> {
        self.instance.as_ref().map_or_else(Vec::new, |instance| instance.params.clone())
    }

    fn automate(&mut self, changes: &[Change]) {
        self.pending.clear();
        let room = self.pending.capacity();
        self.pending.extend(changes.iter().take(room).copied());
    }
}

impl Drop for Vst3 {
    fn drop(&mut self) {
        self.silence();
        if let Some(instance) = self.instance.take() {
            let handle = self.handle;
            main_thread::post(move || {
                if instance.crash().is_some() {
                    INSTANCES.lock().unwrap_or_else(PoisonError::into_inner).retain(|(id, _)| *id != handle);
                    instance.close_editor();
                    std::mem::forget(instance);
                }
            });
        }
    }
}

/// Keeps `module` among the bundles loaded now, by its path: a test's plugins, part of this program.
#[cfg(test)]
pub(crate) fn remember(module: &Arc<Module>) {
    MODULES.lock().unwrap_or_else(PoisonError::into_inner).push((module.path.clone(), Arc::downgrade(module)));
}

#[cfg(test)]
mod host_tests {
    use super::*;

    #[test]
    fn restart_flags_are_combined_and_initial_setup_does_not_schedule_a_second_load() {
        use vst3::Steinberg::Vst::RestartFlags_ as flags;
        let handler = Handler::default();
        let mask = i64::from(flags::kIoChanged | flags::kLatencyChanged | flags::kMidiCCAssignmentChanged | flags::kParamValuesChanged) as i32;
        // SAFETY: direct calls on a live handler with integer flags.
        unsafe {
            assert_eq!(handler.restartComponent(mask), kResultOk);
            assert!(!handler.restart.load(Ordering::Acquire));
            handler.ready.store(true, Ordering::Release);
            assert_eq!(handler.restartComponent(0), kResultFalse);
            assert_eq!(handler.restartComponent(mask), kResultOk);
        }
        assert!(handler.restart.load(Ordering::Acquire));
        assert!(handler.refresh.load(Ordering::Acquire));
        assert!(handler.remeasure.load(Ordering::Acquire));
        assert!(handler.remap.load(Ordering::Acquire));
    }

    #[test]
    fn output_list_only_accepts_valid_short_events_in_the_current_block() {
        let events = Events { writable: Cell::new(0), list: RefCell::new(Vec::with_capacity(1)) };
        let mut event = Event {
            busIndex: 0,
            sampleOffset: 2,
            ppqPosition: 0.0,
            flags: 0,
            r#type: Event_::EventTypes_::kPolyPressureEvent as u16,
            __field0: Event__type0 { polyPressure: PolyPressureEvent { channel: 5, pitch: 72, pressure: 0.5, noteId: -1 } },
        };
        // SAFETY: the event stays live throughout each call.
        unsafe {
            assert_eq!(events.addEvent(&mut event), kResultFalse);
            events.writable.set(2);
            assert_eq!(events.addEvent(&mut event), kInvalidArgument);
            event.sampleOffset = 1;
            event.busIndex = 1;
            assert_eq!(events.addEvent(&mut event), kInvalidArgument);
            event.busIndex = 0;
            assert_eq!(events.addEvent(&mut event), kResultOk);
            assert_eq!(events.addEvent(&mut event), kResultFalse);
        }
        assert_eq!(midi_bytes(&events.list.borrow()[0]), Some([0xa5, 72, 64]));
        event.r#type = Event_::EventTypes_::kDataEvent as u16;
        assert_eq!(midi_bytes(&event), None);
    }

    #[test]
    fn wide_buffers_do_not_leak_samples_from_earlier_blocks_or_overwrite_the_tail() {
        let mut wide = Wide::new(1, 1, 4);
        let input = vec![0.5, -0.25, 1.0, 0.0];
        wide.prepare(std::iter::once(&input), 4);
        assert_eq!(wide.input[0], [0.5, -0.25, 1.0, 0.0]);
        wide.output[0].copy_from_slice(&[0.25, f64::INFINITY, 0.5, 1.0]);
        let mut samples = [1.0; 4];
        wide.copy_to(std::iter::once(&mut samples[..]), 3);
        assert_eq!(samples, [0.25, 0.0, 0.5, 1.0]);
        wide.prepare(std::iter::once(&input), 2);
        assert_eq!(&wide.output[0][..2], &[0.0, 0.0]);
    }
}

#[cfg(test)]
mod run_loop_tests {
    use super::*;

    #[test]
    fn a_size_no_window_can_have_is_not_taken_for_one() {
        let rect = |left, right| ViewRect { left, top: 0, right, bottom: 100 };
        assert_eq!(extent(&rect(20, 320)), Some((300, 100)));
        assert_eq!(extent(&rect(0, 0)), None);
        assert_eq!(extent(&rect(10, -10)), None);
        assert_eq!(extent(&rect(i32::MIN, i32::MAX)), None, "out of range, not an overflow");
    }

    /// An editor's handler that does nothing with what it is told.
    struct Quiet;

    impl Class for Quiet {
        type Interfaces = (IEventHandler,);
    }

    impl IEventHandlerTrait for Quiet {
        unsafe fn onFDIsSet(&self, _fd: FileDescriptor) {}
    }

    /// The registration numbers standing for `fd`.
    fn registrations(frame: &Frame, fd: FileDescriptor) -> Vec<u64> {
        frame.watched.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|(_, _, f)| *f == fd).map(|(id, _, _)| *id).collect()
    }

    #[test]
    fn a_file_that_ends_lets_go_of_that_file_only() {
        let frame = Frame::new(ptr::null_mut());
        let quiet = ComWrapper::new(Quiet);
        let handler = quiet.to_com_ptr::<IEventHandler>().unwrap();
        // SAFETY: a live handler, kept by the frame for as long as it watches.
        unsafe {
            assert_eq!(frame.registerEventHandler(handler.as_ptr(), 1001), kResultOk);
            assert_eq!(frame.registerEventHandler(handler.as_ptr(), 1002), kResultOk);
        }
        let (first, second) = (registrations(&frame, 1001)[0], registrations(&frame, 1002)[0]);
        frame.forget(first);
        assert!(!frame.watches(first));
        assert!(frame.watches(second), "the handler's other file is still watched");
        // SAFETY: as above.
        assert_eq!(unsafe { frame.unregisterEventHandler(handler.as_ptr()) }, kResultOk);
        assert!(!frame.watches(second));
    }

    #[test]
    fn a_file_registered_again_while_its_end_is_told_stays_watched() {
        let frame = Frame::new(ptr::null_mut());
        let quiet = ComWrapper::new(Quiet);
        let handler = quiet.to_com_ptr::<IEventHandler>().unwrap();
        // SAFETY: a live handler, kept by the frame for as long as it watches.
        assert_eq!(unsafe { frame.registerEventHandler(handler.as_ptr(), 1003) }, kResultOk);
        let ended = registrations(&frame, 1003)[0];
        // Told of the end, the handler lets go and registers a new file under the same number.
        // SAFETY: as above.
        unsafe {
            assert_eq!(frame.unregisterEventHandler(handler.as_ptr()), kResultOk);
            assert_eq!(frame.registerEventHandler(handler.as_ptr(), 1003), kResultOk);
        }
        frame.forget(ended);
        assert_eq!(registrations(&frame, 1003).len(), 1, "the new registration is not the one that ended");
    }
}
