//! NDI® pictures through the optional plugin (PRD A14, A122): NDI Out's
//! senders and NDI In's receivers. NDI® is a registered trademark of Vizrt
//! NDI AB (<https://ndi.video>). The plugin (`crates/lsr-plugin-ndi`,
//! docs/ndi.md) is a library of its own that this module loads at run time,
//! the first time an NDI operator cooks; it opens NDI's runtime, which the
//! user installs. Nothing of NDI is linked into the app or comes with it.
//!
//! The plugin is looked for where the Link plugin is
//! ([`crate::link::search_dirs`]); an installed Lasair has it in its bundle.
//!
//! Everything here may wait, for the disk or for NDI: call it from a worker
//! thread, never while cooking (rule 1).

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The plugin interface this build speaks (`lsr_plugin_ndi::ABI`).
pub const ABI: u32 = 1;

/// The plugin's file name on this platform.
pub const FILE: &str = if cfg!(target_os = "macos") {
    "liblsr_plugin_ndi.dylib"
} else if cfg!(windows) {
    "lsr_plugin_ndi.dll"
} else {
    "liblsr_plugin_ndi.so"
};

/// How long a failure stands before the plugin and the runtime are looked
/// for again: a runtime installed meanwhile is found without a restart.
const RETRY: Duration = Duration::from_secs(3);

/// `lsr_plugin_ndi::LsrNdiPicture`, same layout (32 bytes, checked below
/// and in the plugin).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Raw {
    width: u32,
    height: u32,
    stride: u32,
    alpha: u32,
    rate_n: u32,
    rate_d: u32,
    pixels: *const u8,
}

const _: () = assert!(size_of::<Raw>() == 32);

type AbiFn = unsafe extern "C" fn() -> u32;
type OpenFn = unsafe extern "C" fn(*mut c_char, usize) -> u8;
type SourcesFn = unsafe extern "C" fn(*mut c_char, usize);
type SendNewFn = unsafe extern "C" fn(*const c_char, *mut c_char, usize) -> *mut c_void;
type SendFn = unsafe extern "C" fn(*mut c_void, *const Raw) -> u8;
type CountFn = unsafe extern "C" fn(*mut c_void) -> u32;
type FreeFn = unsafe extern "C" fn(*mut c_void);
type RecvNewFn = unsafe extern "C" fn(*const c_char, u8) -> *mut c_void;
type RecvFn = unsafe extern "C" fn(*mut c_void, u32, *mut Raw) -> u8;
type ConnectedFn = unsafe extern "C" fn(*mut c_void) -> u8;
type StopFn = unsafe extern "C" fn();

/// The loaded plugin's functions. It stays loaded: senders and receivers
/// use it until the app ends.
struct Plugin {
    _lib: libloading::Library,
    open: OpenFn,
    sources: SourcesFn,
    send_new: SendNewFn,
    send: SendFn,
    send_receivers: CountFn,
    send_free: FreeFn,
    recv_new: RecvNewFn,
    recv: RecvFn,
    recv_connected: ConnectedFn,
    recv_free: FreeFn,
    stop: StopFn,
}

impl Plugin {
    fn load(path: &Path) -> Result<Self, String> {
        let shown = path.display();
        // SAFETY: loading a library runs its initialisers; it is the
        // plugin where only plugins are looked for.
        let lib = unsafe { libloading::Library::new(path) }
            .map_err(|e| format!("{shown}: cannot load: {e}"))?;
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: the plugin interface's function of this name has
                // the type of the field it goes to: the version, asked
                // first, says it is the same interface.
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("{shown}: not a Lasair NDI plugin: {e}"))?
            };
        }
        let abi: AbiFn = function!("lsr_ndi_abi");
        // SAFETY: takes nothing and gives a number.
        let version = unsafe { abi() };
        if version != ABI {
            return Err(format!(
                "{shown}: plugin interface {version}, this Lasair speaks {ABI}: install the \
                 plugin built with this version"
            ));
        }
        Ok(Self {
            open: function!("lsr_ndi_open"),
            sources: function!("lsr_ndi_sources"),
            send_new: function!("lsr_ndi_send_new"),
            send: function!("lsr_ndi_send"),
            send_receivers: function!("lsr_ndi_send_receivers"),
            send_free: function!("lsr_ndi_send_free"),
            recv_new: function!("lsr_ndi_recv_new"),
            recv: function!("lsr_ndi_recv"),
            recv_connected: function!("lsr_ndi_recv_connected"),
            recv_free: function!("lsr_ndi_recv_free"),
            stop: function!("lsr_ndi_stop"),
            _lib: lib,
        })
    }

    fn find() -> Result<Self, String> {
        for dir in crate::link::search_dirs() {
            let path = dir.join(FILE);
            if path.is_file() {
                return Self::load(&path);
            }
        }
        Err(format!(
            "NDI\u{ae} needs Lasair's NDI plugin, and {FILE} is not installed (docs/ndi.md)"
        ))
    }
}

/// The plugin once it was found, whether it has opened NDI's runtime, and
/// why it did not when it was last asked.
struct State {
    plugin: Option<&'static Plugin>,
    ready: bool,
    failed: Option<(Instant, String)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    plugin: None,
    ready: false,
    failed: None,
});

/// The plugin with NDI's runtime open, or why there is none.
fn plugin() -> Result<&'static Plugin, String> {
    let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if let (Some(plugin), true) = (state.plugin, state.ready) {
        return Ok(plugin);
    }
    if let Some((at, why)) = &state.failed
        && at.elapsed() < RETRY
    {
        return Err(why.clone());
    }
    let opened = state
        .plugin
        .map_or_else(
            || Plugin::find().map(|p| &*Box::leak(Box::new(p))),
            Result::Ok,
        )
        .and_then(|plugin| {
            state.plugin = Some(plugin);
            let mut text = [0; 1024];
            // SAFETY: the buffer has the size given.
            let ready = unsafe { (plugin.open)(text.as_mut_ptr(), text.len()) } != 0;
            let said = read(&text);
            if ready {
                log::info!("NDI runtime: {said}");
                Ok(plugin)
            } else {
                Err(said)
            }
        });
    state.ready = opened.is_ok();
    state.failed = opened.as_ref().err().map(|e| (Instant::now(), e.clone()));
    opened
}

/// A string the plugin wrote into `text`.
fn read(text: &[c_char]) -> String {
    // SAFETY: the plugin ends what it writes with a zero, and the buffers
    // start as zeros.
    unsafe { CStr::from_ptr(text.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn c_string(name: &str) -> Result<CString, String> {
    CString::new(name).map_err(|_| "an NDI\u{ae} name cannot hold a zero byte".to_owned())
}

/// The NDI sources on the network, by their full names, "COMPUTER (name)".
/// The first call starts looking: more come over the next seconds. Empty
/// without the plugin or the runtime.
pub fn sources() -> Vec<String> {
    let Ok(plugin) = plugin() else {
        return Vec::new();
    };
    let mut text = vec![0; 64 * 1024];
    // SAFETY: the buffer has the size given.
    unsafe { (plugin.sources)(text.as_mut_ptr(), text.len()) };
    let mut names: Vec<String> = read(&text).lines().map(str::to_owned).collect();
    names.sort();
    names
}

/// A picture of 8-bit RGBA, rows top to bottom, alpha not multiplied in.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
    /// Whether the fourth byte is alpha; without, the picture is opaque.
    pub alpha: bool,
    pub pixels: &'a [u8],
}

/// A source on the network, until it is dropped.
pub struct Sender {
    plugin: &'static Plugin,
    handle: *mut c_void,
    name: String,
}

// SAFETY: the plugin's handle may move between threads; `&mut self` keeps
// it to one at a time.
unsafe impl Send for Sender {}

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Sender {
    /// Announces a source called `name` on this computer.
    pub fn new(name: &str) -> Result<Self, String> {
        if name.trim().is_empty() {
            return Err("give the NDI\u{ae} source a name".into());
        }
        let own = c_string(name)?;
        let plugin = plugin()?;
        let mut full = [0; 1024];
        // SAFETY: a string ended with a zero, a buffer with its size.
        let handle = unsafe { (plugin.send_new)(own.as_ptr(), full.as_mut_ptr(), full.len()) };
        if handle.is_null() {
            return Err(format!(
                "NDI\u{ae} did not take the source name \"{name}\": another source of this \
                 computer may have it"
            ));
        }
        Ok(Self {
            plugin,
            handle,
            name: read(&full),
        })
    }

    /// What the others see: "COMPUTER (name)".
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Sends `picture`, as one of `rate` (a fraction) a second. Returns
    /// when NDI has compressed it.
    pub fn send(&mut self, picture: &Picture<'_>, rate: (u32, u32)) -> Result<(), String> {
        let rows = picture.stride as usize * picture.height as usize;
        if picture.pixels.len() < rows {
            return Err("the picture is smaller than its size".into());
        }
        let raw = Raw {
            width: picture.width,
            height: picture.height,
            stride: picture.stride,
            alpha: picture.alpha.into(),
            rate_n: rate.0,
            rate_d: rate.1,
            pixels: picture.pixels.as_ptr(),
        };
        // SAFETY: a live handle, and pixels for every row (checked).
        match unsafe { (self.plugin.send)(self.handle, &raw) } {
            0 => Err(format!(
                "NDI\u{ae} cannot send a picture of {}×{}",
                picture.width, picture.height
            )),
            _ => Ok(()),
        }
    }

    /// How many receive it.
    pub fn receivers(&mut self) -> u32 {
        // SAFETY: a live handle.
        unsafe { (self.plugin.send_receivers)(self.handle) }
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        // SAFETY: freed once.
        unsafe { (self.plugin.send_free)(self.handle) };
    }
}

/// Receives one source, whenever it is there, until it is dropped.
pub struct Receiver {
    plugin: &'static Plugin,
    handle: *mut c_void,
}

// SAFETY: as for [`Sender`].
unsafe impl Send for Receiver {}

impl std::fmt::Debug for Receiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Receiver").finish_non_exhaustive()
    }
}

impl Receiver {
    /// Follows `source`, a full name as in [`sources`]. `preview`: its
    /// small preview stream.
    pub fn new(source: &str, preview: bool) -> Result<Self, String> {
        let name = c_string(source)?;
        let plugin = plugin()?;
        // SAFETY: a string ended with a zero.
        let handle = unsafe { (plugin.recv_new)(name.as_ptr(), preview.into()) };
        if handle.is_null() {
            return Err(format!("NDI\u{ae} cannot receive \"{source}\""));
        }
        Ok(Self { plugin, handle })
    }

    /// The newest picture since the last call, waiting up to `wait` for
    /// one.
    pub fn picture(&mut self, wait: Duration) -> Option<Picture<'_>> {
        let mut raw = Raw {
            width: 0,
            height: 0,
            stride: 0,
            alpha: 0,
            rate_n: 0,
            rate_d: 0,
            pixels: std::ptr::null(),
        };
        let wait = wait.as_millis().min(10_000) as u32;
        // SAFETY: a live handle; `raw` is writable.
        let came = unsafe { (self.plugin.recv)(self.handle, wait, &mut raw) };
        if came == 0 || raw.pixels.is_null() {
            return None;
        }
        let len = raw.stride as usize * raw.height as usize;
        Some(Picture {
            width: raw.width,
            height: raw.height,
            stride: raw.stride,
            alpha: raw.alpha != 0,
            // SAFETY: the plugin gives `height` rows of `stride` bytes,
            // valid until its next call on the handle, which `&mut self`
            // keeps away while the picture is borrowed.
            pixels: unsafe { std::slice::from_raw_parts(raw.pixels, len) },
        })
    }

    pub fn connected(&mut self) -> bool {
        // SAFETY: a live handle.
        unsafe { (self.plugin.recv_connected)(self.handle) != 0 }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        // SAFETY: freed once.
        unsafe { (self.plugin.recv_free)(self.handle) };
    }
}

/// Stops looking for sources, at quit. Nothing happens if NDI was not used.
pub fn leave() {
    let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if let (Some(plugin), true) = (state.plugin, state.ready) {
        // SAFETY: the plugin is loaded; it does nothing without a finder.
        unsafe { (plugin.stop)() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_no_plugin_is_refused() {
        let e = Plugin::load(Path::new("/nonexistent").join(FILE).as_path());
        assert!(e.is_err_and(|e| e.contains("cannot load")));
    }

    #[test]
    fn names_ndi_cannot_take_are_refused_before_it_is_loaded() {
        assert!(Sender::new(" ").is_err_and(|e| e.contains("name")));
        assert!(Sender::new("a\0b").is_err_and(|e| e.contains("zero")));
        assert!(Receiver::new("a\0b", false).is_err());
    }

    /// The plugin built in this workspace, if it is (`cargo build -p
    /// lsr-plugin-ndi`), has this interface.
    #[test]
    fn the_workspace_plugin_loads() {
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        let lib = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(profile)
            .join(FILE);
        if !lib.is_file() {
            eprintln!("skipping: {} is not built", lib.display());
            return;
        }
        Plugin::load(&lib).unwrap();
    }
}
