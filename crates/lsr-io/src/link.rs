//! Ableton Link through the optional plugin (FR-S4, PRD A14, A115). Link is
//! GPL-2.0-or-later, so it is never in Lasair's own build: the plugin
//! (`crates/lsr-plugin-link`, docs/link.md) is a library of its own that
//! this module loads at run time, the first time a Beat operator follows
//! Link. Nothing of Link is linked into the app.
//!
//! The plugin is looked for, in order, in the folder `LASAIR_PLUGINS`
//! names, next to the app's executable (and in a macOS bundle's
//! `Contents/PlugIns`), and in the per-user folder's `Plugins`
//! (`~/Library/Application Support/Lasair/Plugins` on macOS). A library of
//! another interface version ([`ABI`]) is refused. Loading a library runs
//! its code: only a plugin you installed is in those folders.

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The plugin interface this build speaks (`lsr_plugin_link::ABI`).
pub const ABI: u32 = 1;

/// The plugin's file name on this platform.
pub const FILE: &str = if cfg!(target_os = "macos") {
    "liblsr_plugin_link.dylib"
} else if cfg!(windows) {
    "lsr_plugin_link.dll"
} else {
    "liblsr_plugin_link.so"
};

/// The session as of a moment (`lsr_plugin_link::LsrLinkState`, same
/// layout: 40 bytes, checked below and in the plugin).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LinkState {
    /// Beats a minute.
    pub tempo: f64,
    /// Beats on the session's timeline, aligned to the quantum asked for.
    pub beat: f64,
    /// Position in the quantum (0 to quantum).
    pub phase: f64,
    /// Other Link apps in the session.
    pub peers: u64,
    pub enabled: u8,
    pub playing: u8,
}

const _: () = assert!(std::mem::size_of::<LinkState>() == 40);
const _: () = assert!(std::mem::offset_of!(LinkState, peers) == 24);
const _: () = assert!(std::mem::offset_of!(LinkState, playing) == 33);

type AbiFn = unsafe extern "C" fn() -> u32;
type AboutFn = unsafe extern "C" fn() -> *const c_char;
type NewFn = unsafe extern "C" fn(f64) -> *mut c_void;
type FreeFn = unsafe extern "C" fn(*mut c_void);
type EnableFn = unsafe extern "C" fn(*mut c_void, u8);
type StateFn = unsafe extern "C" fn(*mut c_void, f64, *mut LinkState) -> u8;
type TempoFn = unsafe extern "C" fn(*mut c_void, f64);

/// A loaded plugin: its library and its functions.
pub struct Plugin {
    // Keeps the functions below valid.
    _lib: libloading::Library,
    path: PathBuf,
    about: String,
    new: NewFn,
    free: FreeFn,
    enable: EnableFn,
    state: StateFn,
    tempo: TempoFn,
}

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugin")
            .field("path", &self.path)
            .field("about", &self.about)
            .finish_non_exhaustive()
    }
}

/// Where the plugin is looked for, in order.
pub fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = std::env::var_os("LASAIR_PLUGINS").filter(|d| !d.is_empty()) {
        dirs.push(PathBuf::from(d));
    }
    if let Some(exe) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_owned))
    {
        if cfg!(target_os = "macos") {
            // A bundle keeps plugins in Contents/PlugIns, beside MacOS.
            dirs.push(exe.join("../PlugIns"));
        }
        dirs.push(exe);
    }
    if let Some(d) = lsr_core::user_data::config_dir() {
        dirs.push(d.join("Plugins"));
    }
    dirs
}

impl Plugin {
    /// Loads the plugin at `path` and checks its interface.
    pub fn load(path: &Path) -> Result<Self, String> {
        let shown = path.display();
        // SAFETY: loading a library runs its initialisers; it is the
        // plugin the user installed where only plugins are looked for.
        let lib = unsafe { libloading::Library::new(path) }
            .map_err(|e| format!("{shown}: cannot load: {e}"))?;
        // SAFETY: the symbols are the plugin interface's, with these
        // signatures (checked by the interface version first).
        unsafe {
            let abi = *lib
                .get::<AbiFn>(b"lsr_link_abi\0")
                .map_err(|e| format!("{shown}: not a Lasair Link plugin: {e}"))?;
            let version = abi();
            if version != ABI {
                return Err(format!(
                    "{shown}: plugin interface {version}, this Lasair speaks {ABI}: install the \
                     plugin built with this version"
                ));
            }
            let get = |name: &[u8]| {
                lib.get::<*const c_void>(name)
                    .map(|s| *s)
                    .map_err(|e| format!("{shown}: {e}"))
            };
            let about: AboutFn = std::mem::transmute(get(b"lsr_link_about\0")?);
            let new: NewFn = std::mem::transmute(get(b"lsr_link_new\0")?);
            let free: FreeFn = std::mem::transmute(get(b"lsr_link_free\0")?);
            let enable: EnableFn = std::mem::transmute(get(b"lsr_link_enable\0")?);
            let state: StateFn = std::mem::transmute(get(b"lsr_link_state\0")?);
            let tempo: TempoFn = std::mem::transmute(get(b"lsr_link_set_tempo\0")?);
            let about = CStr::from_ptr(about()).to_string_lossy().into_owned();
            Ok(Self {
                _lib: lib,
                path: path.to_owned(),
                about,
                new,
                free,
                enable,
                state,
                tempo,
            })
        }
    }

    /// The first plugin found in [`search_dirs`].
    pub fn find() -> Result<Self, String> {
        let dirs = search_dirs();
        for d in &dirs {
            let p = d.join(FILE);
            if p.is_file() {
                return Self::load(&p);
            }
        }
        Err(format!(
            "Ableton Link is an optional plugin, and {FILE} is not installed: put it in {} \
             and start Lasair again (docs/link.md)",
            dirs.last().map_or_else(
                || "the app's Plugins folder".into(),
                |d| d.display().to_string()
            )
        ))
    }

    /// Where it was loaded from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The plugin's own line: the Link version and its licence.
    pub fn about(&self) -> &str {
        &self.about
    }

    /// A session at `bpm`, on.
    pub fn session(self, bpm: f64) -> Result<Session, String> {
        // SAFETY: the plugin's constructor; freed in `Session::drop`.
        let handle = unsafe { (self.new)(bpm) };
        if handle.is_null() {
            return Err(format!("{}: {}", self.path.display(), self.about));
        }
        // SAFETY: a live handle.
        unsafe { (self.enable)(handle, 1) };
        Ok(Session {
            plugin: self,
            handle: Mutex::new(Handle(handle)),
        })
    }
}

/// A plugin session handle; used under [`Session`]'s lock only.
struct Handle(*mut c_void);

// SAFETY: the plugin's handle may move between threads; the lock makes
// one thread at a time use it.
unsafe impl Send for Handle {}

/// The app's Link session.
pub struct Session {
    plugin: Plugin,
    handle: Mutex<Handle>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("plugin", &self.plugin)
            .finish_non_exhaustive()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let h = self.handle.get_mut().unwrap_or_else(|e| e.into_inner());
        // SAFETY: freed once, here.
        unsafe { (self.plugin.free)(h.0) };
    }
}

impl Session {
    /// The session now, its beat and phase aligned to `quantum` beats.
    /// Allocates nothing.
    pub fn state(&self, quantum: f64) -> LinkState {
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = LinkState::default();
        // SAFETY: a live handle under the lock; `st` is writable.
        unsafe { (self.plugin.state)(h.0, quantum, &mut st) };
        st
    }

    /// Proposes `bpm` to every app in the session.
    pub fn set_tempo(&self, bpm: f64) {
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a live handle under the lock.
        unsafe { (self.plugin.tempo)(h.0, bpm) };
    }

    pub fn plugin(&self) -> &Plugin {
        &self.plugin
    }
}

static SESSION: OnceLock<Result<Session, String>> = OnceLock::new();
static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What [`session`] has to say.
#[derive(Debug, Clone, Copy)]
pub enum Joining {
    /// The session, joined.
    Ready(&'static Session),
    /// The plugin is being loaded and the session started, on a worker:
    /// ask again on a later frame.
    Waiting,
    /// No session: why (no plugin, another interface version).
    Failed(&'static str),
}

/// The app's Link session. The first call starts loading the plugin and
/// joining Link on a worker thread and returns [`Joining::Waiting`]: a
/// library is opened from disk and Link's threads started there, never in
/// the caller's frame (rule 1). Later calls answer without waiting. A
/// failure is kept until the app restarts (a plugin installed meanwhile
/// counts then).
pub fn session() -> Joining {
    if let Some(r) = SESSION.get() {
        return match r {
            Ok(s) => Joining::Ready(s),
            Err(e) => Joining::Failed(e),
        };
    }
    if !STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        let spawned = std::thread::Builder::new()
            .name("lsr-link-join".into())
            .spawn(|| {
                SESSION.get_or_init(|| Plugin::find().and_then(|p| p.session(120.0)));
            });
        if let Err(e) = spawned {
            let _ = SESSION.set(Err(format!("cannot start joining Link: {e}")));
        }
    }
    Joining::Waiting
}

/// [`session`], from the plugin at `path` rather than the search folders,
/// joined on this thread (tests, tools): if no session was made yet. The
/// session made first wins.
pub fn session_from(path: &Path) -> Result<&'static Session, &'static str> {
    STARTED.store(true, std::sync::atomic::Ordering::Release);
    SESSION
        .get_or_init(|| Plugin::load(path).and_then(|p| p.session(120.0)))
        .as_ref()
        .map_err(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_plugin_says_where_it_goes() {
        let e = Plugin::load(Path::new("/nonexistent/liblsr_plugin_link.dylib")).unwrap_err();
        assert!(e.contains("cannot load"), "{e}");
        let dirs = search_dirs();
        assert!(dirs.iter().any(|d| d.ends_with("Plugins")), "{dirs:?}");
    }

    /// The plugin built in this workspace, if it is (`cargo build -p
    /// lsr-plugin-link`): it loads, speaks this interface and says what
    /// it is; with Link in it, a session runs.
    #[test]
    fn the_workspace_plugin_loads() {
        let lib = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            })
            .join(FILE);
        if !lib.is_file() {
            eprintln!("skipping: {} is not built", lib.display());
            return;
        }
        let p = Plugin::load(&lib).unwrap();
        assert!(!p.about().is_empty());
        if p.about().contains("without") {
            assert!(p.session(120.0).is_err());
        }
    }

    /// A session from the workspace's plugin runs. It joins the local
    /// network's Link session (and would move its tempo), so it runs only
    /// when asked: `cargo test -p lsr-io --lib link:: -- --ignored` (CI's
    /// Link job does).
    #[test]
    #[ignore = "joins the local network's Link session"]
    fn the_workspace_plugin_runs_a_session() {
        let lib = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            })
            .join(FILE);
        let p = Plugin::load(&lib).unwrap();
        let s = p.session(97.0).unwrap();
        let st = s.state(4.0);
        assert_eq!(st.enabled, 1);
        assert!(st.tempo > 0.0, "{st:?}");
        assert!((0.0..4.0).contains(&st.phase), "{st:?}");
    }
}
