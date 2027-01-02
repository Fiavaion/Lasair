//! Ableton Link through the optional plugin (FR-S4, PRD A14, A115). Link is
//! GPL-2.0-or-later, so it is never in Lasair's own build: the plugin
//! (`crates/lsr-plugin-link`, docs/link.md) is a library of its own that
//! this module loads at run time, the first time a Beat operator follows
//! Link. Nothing of Link is linked into the app.
//!
//! The app is in the session while a Beat asks for it ([`session`]): a
//! thread of this module's own joins, leaves [`LEAVE_AFTER`] the last use,
//! and joins again at the next.
//!
//! The plugin is looked for, in order, in the folder `LASAIR_PLUGINS`
//! names, next to the app's executable (and in a macOS bundle's
//! `Contents/PlugIns`), and in the per-user folder's `Plugins`
//! (`~/Library/Application Support/Lasair/Plugins` on macOS). A library of
//! another interface version ([`ABI`]) is refused. Loading a library runs
//! its code: only a plugin you installed is in those folders.

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::Thread;
use std::time::Duration;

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

    /// A session at `bpm`, not joined yet.
    pub fn session(self, bpm: f64) -> Result<Session, String> {
        // SAFETY: the plugin's constructor; freed in `Session::drop`.
        let handle = unsafe { (self.new)(bpm) };
        if handle.is_null() {
            return Err(format!("{}: {}", self.path.display(), self.about));
        }
        Ok(Session {
            plugin: self,
            handle: Mutex::new(Handle(handle)),
        })
    }
}

/// A plugin session handle (null once ended); used under [`Session`]'s
/// lock only.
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
        self.end();
    }
}

impl Session {
    /// Joins the network's session, or leaves it: Link does it on its own
    /// thread, a moment later.
    fn enable(&self, on: bool) {
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a live handle under the lock, or null, which is ignored.
        unsafe { (self.plugin.enable)(h.0, u8::from(on)) };
    }

    /// Leaves for good, and returns when Link's threads have ended. The
    /// plugin ignores the null handle left here, so later calls do
    /// nothing.
    fn end(&self) {
        let mut h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let handle = std::mem::replace(&mut h.0, std::ptr::null_mut());
        // SAFETY: freed once: the handle is null from here on.
        unsafe { (self.plugin.free)(handle) };
    }

    /// The session now, its beat and phase aligned to `quantum` beats.
    /// Allocates nothing.
    pub fn state(&self, quantum: f64) -> LinkState {
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        let mut st = LinkState::default();
        // SAFETY: a live handle under the lock (null is ignored); `st` is
        // writable.
        unsafe { (self.plugin.state)(h.0, quantum, &mut st) };
        st
    }

    /// Proposes `bpm` to every app in the session.
    pub fn set_tempo(&self, bpm: f64) {
        let h = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: a live handle under the lock, or null, which is ignored.
        unsafe { (self.plugin.tempo)(h.0, bpm) };
    }

    pub fn plugin(&self) -> &Plugin {
        &self.plugin
    }
}

/// The session is left when nothing has asked for it for this long.
pub const LEAVE_AFTER: Duration = Duration::from_secs(2);

/// Whether the app is in the session, and when it was last asked for. The
/// show's thread only marks a use; the keeper's joins and leaves.
struct Presence {
    /// When [`session`] was last called (`midi::now_micros`).
    used: AtomicU64,
    /// Goes up at each join and each leave: odd while joined.
    turns: AtomicU32,
}

impl Presence {
    const fn new() -> Self {
        Self {
            used: AtomicU64::new(0),
            turns: AtomicU32::new(0),
        }
    }

    /// Marks a use at `now` (microseconds) and gives the number of the
    /// join, if joined.
    fn used(&self, now: u64) -> Option<u32> {
        // Before reading `turns`: a keeper that leaves meanwhile reads
        // this use after it has left, and joins again.
        self.used.store(now, Ordering::SeqCst);
        let turns = self.turns.load(Ordering::SeqCst);
        (turns % 2 == 1).then_some(turns)
    }

    /// The keeper's turn at `now`: joins or leaves with `enable` when it is
    /// time to. Gives how long nothing can change by itself; `None`: until
    /// the next use.
    fn keep(&self, now: u64, enable: impl FnOnce(bool)) -> Option<Duration> {
        let joined = self.turns.load(Ordering::SeqCst) % 2 == 1;
        let idle = Duration::from_micros(now.saturating_sub(self.used.load(Ordering::SeqCst)));
        let left = LEAVE_AFTER.checked_sub(idle).filter(|d| !d.is_zero());
        match (joined, left) {
            (true, Some(left)) => Some(left),
            (false, None) => None,
            (false, Some(left)) => {
                enable(true);
                self.turns.fetch_add(1, Ordering::SeqCst);
                Some(left)
            }
            (true, None) => {
                self.turns.fetch_add(1, Ordering::SeqCst);
                enable(false);
                // Looked at once more: a use may have come meanwhile.
                Some(Duration::ZERO)
            }
        }
    }
}

static SESSION: OnceLock<Result<Session, String>> = OnceLock::new();
static PRESENCE: Presence = Presence::new();
/// The thread that joins and leaves, once it was asked to start.
static KEEPER: OnceLock<Option<Thread>> = OnceLock::new();
/// The app is quitting: [`leave`] was called.
static ENDED: AtomicBool = AtomicBool::new(false);

/// What [`session`] has to say.
#[derive(Debug, Clone, Copy)]
pub enum Joining {
    /// The session, joined. `join` is another number each time it is
    /// joined.
    Ready {
        session: &'static Session,
        join: u32,
    },
    /// The session is being joined, on a thread of its own: ask again on a
    /// later frame.
    Waiting,
    /// No session: why (no plugin, another interface version).
    Failed(&'static str),
}

/// The app's Link session, for a caller that asks every frame it follows
/// it: [`LEAVE_AFTER`] the last call it is left. The first call, and the
/// first after it was left, has it joined on a worker thread and returns
/// [`Joining::Waiting`]: a library is opened from disk and Link's threads
/// started there, never in the caller's frame (rule 1). Later calls answer
/// without waiting. A failure is kept until the app restarts (a plugin
/// installed meanwhile counts then).
pub fn session() -> Joining {
    if ENDED.load(Ordering::SeqCst) {
        return Joining::Waiting;
    }
    let join = PRESENCE.used(crate::midi::now_micros());
    match (SESSION.get(), join) {
        (Some(Err(e)), _) => Joining::Failed(e),
        (Some(Ok(session)), Some(join)) => Joining::Ready { session, join },
        _ => {
            if let Some(keeper) = start_keeper() {
                keeper.unpark();
            }
            Joining::Waiting
        }
    }
}

/// The keeper's thread, started by the first call.
fn start_keeper() -> Option<&'static Thread> {
    KEEPER
        .get_or_init(|| {
            let spawned = std::thread::Builder::new()
                .name("lsr-link".into())
                .spawn(|| {
                    if let Ok(s) =
                        SESSION.get_or_init(|| Plugin::find().and_then(|p| p.session(120.0)))
                    {
                        keep(s);
                    }
                });
            match spawned {
                Ok(t) => Some(t.thread().clone()),
                Err(e) => {
                    let _ = SESSION.set(Err(format!("cannot start joining Link: {e}")));
                    None
                }
            }
        })
        .as_ref()
}

/// Joins and leaves `session` as it is used, until [`leave`]. Asleep while
/// the session is not used.
fn keep(session: &Session) {
    while !ENDED.load(Ordering::SeqCst) {
        match PRESENCE.keep(crate::midi::now_micros(), |on| session.enable(on)) {
            Some(d) => std::thread::park_timeout(d),
            None => std::thread::park(),
        }
    }
    // The app quit while the plugin was being loaded.
    session.end();
}

/// Leaves the session for good, at quit: the other apps are told, so they
/// stop counting this one at once. Waits for Link's threads to end; call it
/// when the show is over. Nothing happens if Link was not used.
pub fn leave() {
    ENDED.store(true, Ordering::SeqCst);
    if let Some(Ok(s)) = SESSION.get() {
        s.end();
    }
}

/// Has [`session`] use the plugin at `path` rather than one from the search
/// folders (tests, tools), loaded on this thread: if no session was made
/// yet. The session made first wins.
pub fn session_from(path: &Path) -> Result<&'static Session, &'static str> {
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

    const SECOND: u64 = 1_000_000;

    /// Runs the keeper at `now` and gives what it did to Link.
    fn keep_at(p: &Presence, now: u64) -> (Option<bool>, Option<Duration>) {
        let mut did = None;
        let wait = p.keep(now, |on| did = Some(on));
        (did, wait)
    }

    #[test]
    fn the_session_is_joined_when_used_and_left_two_seconds_after() {
        let p = Presence::new();
        let t = 100 * SECOND;
        assert_eq!(keep_at(&p, t), (None, None), "never used: asleep");
        assert_eq!(p.used(t), None, "joining is the keeper's");
        assert_eq!(keep_at(&p, t), (Some(true), Some(LEAVE_AFTER)));
        let first = p.used(t + SECOND).expect("joined");
        // Used a second ago: a second more.
        assert_eq!(
            keep_at(&p, t + 2 * SECOND),
            (None, Some(Duration::from_secs(1)))
        );
        assert_eq!(p.used(t + 2 * SECOND), Some(first), "the same join");
        // Not used for two seconds: left, once.
        assert_eq!(keep_at(&p, t + 4 * SECOND).0, Some(false));
        assert_eq!(keep_at(&p, t + 4 * SECOND), (None, None));
        // Used again: joined again, as another join.
        assert_eq!(p.used(t + 9 * SECOND), None);
        assert_eq!(keep_at(&p, t + 9 * SECOND).0, Some(true));
        assert!(p.used(t + 9 * SECOND).is_some_and(|j| j != first));
    }

    #[test]
    fn a_use_while_leaving_joins_again() {
        let p = Presence::new();
        p.used(10 * SECOND);
        keep_at(&p, 10 * SECOND);
        let mut wait = p.keep(12 * SECOND, |on| {
            assert!(!on);
            assert_eq!(p.used(12 * SECOND), None, "no longer joined");
        });
        assert_eq!(wait, Some(Duration::ZERO), "the keeper does not sleep");
        wait = p.keep(12 * SECOND, |on| assert!(on));
        assert_eq!(wait, Some(LEAVE_AFTER));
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
        s.enable(true);
        let st = s.state(4.0);
        assert_eq!(st.enabled, 1);
        assert!(st.tempo > 0.0, "{st:?}");
        assert!((0.0..4.0).contains(&st.phase), "{st:?}");
    }

    /// The app's session as another Link app sees it: there while it is
    /// used, gone about two seconds after, there again when used again, and
    /// gone at quit. Counted against the apps already on the network.
    #[test]
    #[ignore = "joins the local network's Link session"]
    fn the_apps_session_is_left_when_unused_and_at_quit() {
        let lib = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            })
            .join(FILE);
        let other = Plugin::load(&lib).unwrap().session(120.0).unwrap();
        other.enable(true);
        // Another test's session may just have ended, and Link forgets an
        // app whose goodbye was lost after 5 s only.
        std::thread::sleep(Duration::from_secs(7));
        let before = other.state(4.0).peers;
        let ready = || matches!(session(), Joining::Ready { .. });
        // Whether `other` sees `peers` within `secs`; the session is used
        // meanwhile if `using`.
        let sees = |peers: u64, secs: u64, using: bool| {
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(secs) {
                if using {
                    session();
                }
                if other.state(4.0).peers == peers {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            false
        };
        session_from(&lib).unwrap();
        assert!(!ready(), "joining is never in the caller's frame");
        if !sees(before + 1, 10, true) {
            // What each side knows, and whether one more app is heard.
            let mine = SESSION.get().and_then(|s| s.as_ref().ok()).unwrap();
            let third = Plugin::load(&lib).unwrap().session(100.0).unwrap();
            third.enable(true);
            let start = std::time::Instant::now();
            for _ in 0..8 {
                eprintln!(
                    "{:?}: before {before}, {:?}\n  the app {:?}\n  other {:?}\n  third {:?}",
                    start.elapsed(),
                    session(),
                    mine.state(4.0),
                    other.state(4.0),
                    third.state(4.0)
                );
                std::thread::sleep(Duration::from_secs(1));
            }
            panic!("the app's session was not seen");
        }
        assert!(ready());
        assert!(!sees(before, 1, false), "left too soon");
        // Link forgets an app that vanished after 5 s: sooner is a goodbye.
        assert!(sees(before, 3, false), "not left");
        assert!(sees(before + 1, 10, true), "joined again");
        assert!(ready());
        leave();
        assert!(sees(before, 2, false), "not left at quit");
        assert!(!ready());
    }
}
