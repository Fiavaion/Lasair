//! Optional Ableton Link plugin (PRD A14, A115): Link's tempo, beat and
//! phase for the Beat operator's `link` source, shared with other Link
//! apps on the network. Link is GPL-2.0-or-later, so this crate (and only
//! this crate) is GPL-2.0-or-later: no core crate depends on it (the test
//! below), it is outside the core `cargo deny` policy, and the app loads
//! the library it builds at run time, if it is installed
//! (`lsr-io/src/link.rs`, docs/link.md).
//!
//! The interface is this crate's own, small and versioned ([`ABI`]): C
//! functions named `lsr_link_*` over Link's C wrapper (`abl_link`). Built
//! without Link's source (packaging/link/fetch-link.sh) it is a stub:
//! [`lsr_link_new`] gives null and [`lsr_link_about`] says why.
//!
//! A handle is used by one thread at a time; the app's side keeps it
//! behind a lock.

use std::ffi::{c_char, c_void};

/// The interface's version. The app refuses a plugin of another; change
/// it with any change to a function or to [`LsrLinkState`].
pub const ABI: u32 = 1;

/// The session as of a moment, from [`lsr_link_state`].
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LsrLinkState {
    /// Beats a minute.
    pub tempo: f64,
    /// Beats on the session's timeline, aligned to `quantum`.
    pub beat: f64,
    /// Position in the current `quantum` beats (0 to `quantum`).
    pub phase: f64,
    /// Other Link apps in the session.
    pub peers: u64,
    /// Link is on (1) for this app.
    pub enabled: u8,
    /// The session's transport plays (start/stop sync).
    pub playing: u8,
}

// The app's `lsr_io::link::LinkState` has this layout too.
const _: () = assert!(std::mem::size_of::<LsrLinkState>() == 40);
const _: () = assert!(std::mem::offset_of!(LsrLinkState, peers) == 24);
const _: () = assert!(std::mem::offset_of!(LsrLinkState, playing) == 33);

/// The interface version this library implements.
#[unsafe(no_mangle)]
pub extern "C" fn lsr_link_abi() -> u32 {
    ABI
}

/// What this library is, NUL-terminated and static: the Link version and
/// licence, or why it has no Link in it.
#[unsafe(no_mangle)]
pub extern "C" fn lsr_link_about() -> *const c_char {
    #[cfg(link)]
    const ABOUT: &str = concat!(
        "Ableton Link 4.1.1, GPL-2.0-or-later (Lasair's Link plugin, ",
        env!("CARGO_PKG_VERSION"),
        ")\0"
    );
    #[cfg(not(link))]
    const ABOUT: &str =
        "built without Ableton Link's source (run packaging/link/fetch-link.sh and build again)\0";
    ABOUT.as_ptr().cast()
}

#[cfg(link)]
mod abl {
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Link {
        pub imp: *mut std::ffi::c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct State {
        pub imp: *mut std::ffi::c_void,
    }

    unsafe extern "C" {
        pub fn abl_link_create(bpm: f64) -> Link;
        pub fn abl_link_destroy(link: Link);
        pub fn abl_link_is_enabled(link: Link) -> bool;
        pub fn abl_link_enable(link: Link, enable: bool);
        pub fn abl_link_enable_start_stop_sync(link: Link, enable: bool);
        pub fn abl_link_num_peers(link: Link) -> u64;
        pub fn abl_link_clock_micros(link: Link) -> i64;
        pub fn abl_link_create_session_state() -> State;
        pub fn abl_link_destroy_session_state(state: State);
        pub fn abl_link_capture_app_session_state(link: Link, state: State);
        pub fn abl_link_commit_app_session_state(link: Link, state: State);
        pub fn abl_link_tempo(state: State) -> f64;
        pub fn abl_link_set_tempo(state: State, bpm: f64, at: i64);
        pub fn abl_link_beat_at_time(state: State, time: i64, quantum: f64) -> f64;
        pub fn abl_link_phase_at_time(state: State, time: i64, quantum: f64) -> f64;
        pub fn abl_link_is_playing(state: State) -> bool;
    }
}

/// A Link session and the session state it reads into (made once).
#[cfg(link)]
struct Session {
    link: abl::Link,
    state: abl::State,
}

/// A new session at `bpm`, off until [`lsr_link_enable`]; null when this
/// library has no Link in it.
#[unsafe(no_mangle)]
pub extern "C" fn lsr_link_new(bpm: f64) -> *mut c_void {
    #[cfg(link)]
    {
        // SAFETY: plain constructors; the handles are freed in
        // `lsr_link_free`.
        let s = unsafe {
            let link = abl::abl_link_create(bpm.clamp(20.0, 999.0));
            abl::abl_link_enable_start_stop_sync(link, true);
            Session {
                link,
                state: abl::abl_link_create_session_state(),
            }
        };
        Box::into_raw(Box::new(s)).cast()
    }
    #[cfg(not(link))]
    {
        let _ = bpm;
        std::ptr::null_mut()
    }
}

/// Frees a session from [`lsr_link_new`] (null is ignored).
///
/// # Safety
/// `session` is null or from [`lsr_link_new`], not freed before and not
/// used after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_link_free(session: *mut c_void) {
    #[cfg(link)]
    if !session.is_null() {
        // SAFETY: from `lsr_link_new` (the caller's promise), freed once.
        let s = unsafe { Box::from_raw(session.cast::<Session>()) };
        // SAFETY: the handles were made by Link and are destroyed once.
        unsafe {
            abl::abl_link_destroy_session_state(s.state);
            abl::abl_link_destroy(s.link);
        }
    }
    #[cfg(not(link))]
    let _ = session;
}

/// Turns Link on (non-zero) or off for this app.
///
/// # Safety
/// `session` is from [`lsr_link_new`] and alive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_link_enable(session: *mut c_void, on: u8) {
    #[cfg(link)]
    if let Some(s) = unsafe { session.cast::<Session>().as_ref() } {
        // SAFETY: a live handle (the caller's promise).
        unsafe { abl::abl_link_enable(s.link, on != 0) };
    }
    #[cfg(not(link))]
    let _ = (session, on);
}

/// Fills `out` with the session now, its beat and phase aligned to
/// `quantum` beats (a bar); 0 if `session` or `out` is null.
///
/// # Safety
/// `session` is from [`lsr_link_new`] and alive; `out` points to a
/// writable [`LsrLinkState`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_link_state(
    session: *mut c_void,
    quantum: f64,
    out: *mut LsrLinkState,
) -> u8 {
    #[cfg(link)]
    {
        let (Some(s), Some(out)) = (unsafe { session.cast::<Session>().as_ref() }, unsafe {
            out.as_mut()
        }) else {
            return 0;
        };
        let quantum = quantum.max(1.0);
        // SAFETY: live handles (the caller's promise); the state object
        // is this session's own and read by this call only.
        unsafe {
            abl::abl_link_capture_app_session_state(s.link, s.state);
            let now = abl::abl_link_clock_micros(s.link);
            *out = LsrLinkState {
                tempo: abl::abl_link_tempo(s.state),
                beat: abl::abl_link_beat_at_time(s.state, now, quantum),
                phase: abl::abl_link_phase_at_time(s.state, now, quantum),
                peers: abl::abl_link_num_peers(s.link),
                enabled: u8::from(abl::abl_link_is_enabled(s.link)),
                playing: u8::from(abl::abl_link_is_playing(s.state)),
            };
        }
        1
    }
    #[cfg(not(link))]
    {
        let _ = (session, quantum, out);
        0
    }
}

/// Proposes `bpm` to the session (every peer follows the last change).
///
/// # Safety
/// `session` is from [`lsr_link_new`] and alive.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_link_set_tempo(session: *mut c_void, bpm: f64) {
    #[cfg(link)]
    if let Some(s) = unsafe { session.cast::<Session>().as_ref() } {
        // SAFETY: a live handle (the caller's promise).
        unsafe {
            abl::abl_link_capture_app_session_state(s.link, s.state);
            let now = abl::abl_link_clock_micros(s.link);
            abl::abl_link_set_tempo(s.state, bpm.clamp(20.0, 999.0), now);
            abl::abl_link_commit_app_session_state(s.link, s.state);
        }
    }
    #[cfg(not(link))]
    let _ = (session, bpm);
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// The `crates/` folder.
    fn crates() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/")
    }

    /// `line` without its comment: from a `#` outside a string.
    fn strip_comment(line: &str) -> &str {
        let (mut quote, mut escaped) = (None, false);
        for (i, c) in line.char_indices() {
            match quote {
                None if c == '#' => return &line[..i],
                None if c == '"' || c == '\'' => quote = Some(c),
                Some('"') if escaped => escaped = false,
                Some('"') if c == '\\' => escaped = true,
                Some(q) if c == q => quote = None,
                _ => {}
            }
        }
        line
    }

    /// Whether `line` names `name` as a whole crate name (not a prefix of
    /// a longer one).
    fn mentions(line: &str, name: &str) -> bool {
        let part = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        line.match_indices(name)
            .any(|(i, _)| !line[..i].ends_with(part) && !line[i + name.len()..].starts_with(part))
    }

    /// Whether `manifest` depends on `name`, in any form: a key, a
    /// `package =` rename, a `path =`, or a `[...dependencies.name]` table,
    /// in any dependency table (normal, dev, build, workspace,
    /// target-specific). Comments do not count.
    fn depends_on(manifest: &str, name: &str) -> bool {
        let mut in_deps = false;
        for line in manifest.lines() {
            let line = strip_comment(line).trim();
            if line.starts_with('[') {
                in_deps = line
                    .trim_matches(|c| c == '[' || c == ']')
                    .split('.')
                    .any(|seg| seg.trim().ends_with("dependencies"));
            }
            if in_deps && mentions(line, name) {
                return true;
            }
        }
        false
    }

    /// The workspace manifest and every other crate's manifest.
    fn other_manifests(me: &str) -> Vec<PathBuf> {
        let mut manifests = vec![crates().join("../Cargo.toml")];
        for entry in std::fs::read_dir(crates()).expect("read crates/") {
            let dir = entry.expect("crates/ entry").path();
            if dir.file_name().is_some_and(|n| n != me) && dir.join("Cargo.toml").is_file() {
                manifests.push(dir.join("Cargo.toml"));
            }
        }
        manifests
    }

    /// No other workspace manifest depends on this crate, so no core crate
    /// can.
    #[test]
    fn no_core_crate_depends_on_this_plugin() {
        let me = env!("CARGO_PKG_NAME");
        for m in other_manifests(me) {
            let text = std::fs::read_to_string(&m).expect("read manifest");
            assert!(
                !depends_on(&text, me),
                "{} depends on {me}: a core crate must not depend on a plugin",
                m.display()
            );
        }
    }

    #[test]
    fn dependencies_are_found_in_every_form_and_comments_are_not() {
        let me = env!("CARGO_PKG_NAME");
        for toml in [
            format!("[dependencies]\n{me} = {{ path = \"x\" }}"),
            format!("[dependencies]\n{me}.workspace = true"),
            format!("[dev-dependencies]\nplug = {{ package = \"{me}\", version = \"1\" }}"),
            format!("[build-dependencies]\nplug = {{ path = \"../{me}\" }}"),
            format!(
                "[target.'cfg(windows)'.dependencies]\n{me} = {{ path = \"x\", optional = true }}"
            ),
            format!("[workspace.dependencies]\n{me} = {{ path = \"crates/{me}\" }}"),
            format!("[dependencies.plug]\npackage = \"{me}\""),
            format!("[target.\"cfg(unix)\".dependencies.{me}]\npath = \"x\""),
        ] {
            assert!(depends_on(&toml, me), "missed:\n{toml}");
        }
        for toml in [
            format!("# {me} is a plugin\n[dependencies]\nlog = \"0.4\" # not {me}"),
            format!("[package]\ndescription = \"see {me}\"\n[dependencies]\nx = \"1\""),
            format!("[dependencies]\n{me}-extra = \"1\""),
            format!("[features]\nf = [\"{me}\"]"),
        ] {
            assert!(!depends_on(&toml, me), "false alarm:\n{toml}");
        }
    }

    /// The root manifest's `default-members` is every crate under `crates/`
    /// except the plugins, so a new core crate cannot be left out of a
    /// plain `cargo build`.
    #[test]
    fn default_members_are_every_core_crate() {
        let root =
            std::fs::read_to_string(crates().join("../Cargo.toml")).expect("read Cargo.toml");
        let mut listed = Vec::new();
        let mut inside = false;
        for line in root.lines() {
            let line = strip_comment(line);
            if !inside {
                let Some(rest) = line.trim().strip_prefix("default-members") else {
                    continue;
                };
                inside = true;
                listed.extend(quoted(rest));
                if rest.contains(']') {
                    break;
                }
            } else {
                listed.extend(quoted(line));
                if line.contains(']') {
                    break;
                }
            }
        }
        listed.sort();
        let mut core: Vec<String> = std::fs::read_dir(crates())
            .expect("read crates/")
            .map(|e| e.expect("crates/ entry").path())
            .filter(|d| d.join("Cargo.toml").is_file())
            .filter_map(|d| d.file_name()?.to_str().map(str::to_owned))
            .filter(|n| !n.starts_with("lsr-plugin-"))
            .map(|n| format!("crates/{n}"))
            .collect();
        core.sort();
        assert_eq!(listed, core, "default-members in Cargo.toml");
    }

    /// The `"..."` strings in `s`.
    fn quoted(s: &str) -> Vec<String> {
        s.split('"').skip(1).step_by(2).map(str::to_owned).collect()
    }

    /// The tests that join the network's session take turns: each would
    /// count the other's sessions.
    static NETWORK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Two sessions in one process find each other over the loopback
    /// network, and a tempo one proposes reaches the other; beats move at
    /// that tempo. Without Link's source the library says so.
    #[test]
    #[ignore = "joins the local network's Link session and moves its tempo: run with --ignored"]
    fn two_sessions_share_a_tempo() {
        use super::*;
        let _turn = NETWORK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(lsr_link_abi(), ABI);
        // SAFETY: a static NUL-terminated string.
        let about = unsafe { std::ffi::CStr::from_ptr(lsr_link_about()) };
        let a = lsr_link_new(120.0);
        if a.is_null() {
            assert!(about.to_str().unwrap().contains("without"), "{about:?}");
            eprintln!("skipping: {about:?}");
            return;
        }
        assert!(about.to_str().unwrap().contains("GPL-2.0-or-later"));
        let b = lsr_link_new(90.0);
        // SAFETY: live handles from lsr_link_new, freed at the end.
        unsafe {
            lsr_link_enable(a, 1);
            lsr_link_enable(b, 1);
            let mut st = LsrLinkState::default();
            let start = std::time::Instant::now();
            loop {
                assert_eq!(lsr_link_state(b, 4.0, &mut st), 1);
                if st.peers >= 1 {
                    break;
                }
                assert!(start.elapsed().as_secs() < 10, "the sessions never met");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            lsr_link_set_tempo(a, 133.0);
            let start = std::time::Instant::now();
            loop {
                lsr_link_state(b, 4.0, &mut st);
                // Link keeps a tempo as microseconds a beat.
                if (st.tempo - 133.0).abs() < 1e-3 {
                    break;
                }
                assert!(
                    start.elapsed().as_secs() < 10,
                    "tempo {} never reached b",
                    st.tempo
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert_eq!(st.enabled, 1);
            assert!((0.0..4.0).contains(&st.phase), "{st:?}");
            let before = st.beat;
            std::thread::sleep(std::time::Duration::from_millis(450));
            lsr_link_state(b, 4.0, &mut st);
            let beats = st.beat - before;
            // 0.45 s at 133 BPM is about one beat.
            assert!((0.8..1.3).contains(&beats), "{beats} beats in 0.45 s");
            lsr_link_free(a);
            lsr_link_free(b);
        }
    }

    /// A session still meets a new one after another ended just as the two
    /// were meeting. On Windows a message sent to an app that has closed
    /// comes back as an error of the sender's socket.
    #[test]
    #[ignore = "joins the local network's Link session: run with --ignored"]
    fn a_session_that_ends_leaves_the_others_hearing() {
        use super::*;
        let _turn = NETWORK.lock().unwrap_or_else(|e| e.into_inner());
        let wait = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
        let start = |bpm| {
            let s = lsr_link_new(bpm);
            // SAFETY: a live handle, or null, which is ignored.
            unsafe { lsr_link_enable(s, 1) };
            s
        };
        let mut deaf = Vec::new();
        for round in 0..30_u64 {
            // Either may be there first, and it ends after 0 to 90 ms.
            let (stays, goes) = if round % 2 == 0 {
                let goes = start(97.0);
                (start(120.0), goes)
            } else {
                (start(120.0), start(97.0))
            };
            if stays.is_null() {
                return;
            }
            wait(round / 2 % 10 * 10);
            // SAFETY: live handles from lsr_link_new, each freed once.
            unsafe {
                lsr_link_free(goes);
                wait(200);
                let comes = start(90.0);
                let mut st = LsrLinkState::default();
                let began = std::time::Instant::now();
                // The one that comes finds no other than the one that stays.
                while st.peers == 0 && began.elapsed().as_secs() < 4 {
                    wait(20);
                    lsr_link_state(comes, 4.0, &mut st);
                }
                if st.peers == 0 {
                    deaf.push(round);
                }
                lsr_link_free(comes);
                lsr_link_free(stays);
            }
        }
        assert!(deaf.is_empty(), "not met in rounds {deaf:?} of 30");
    }
}
