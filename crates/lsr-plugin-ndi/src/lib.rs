//! Optional NDI plugin (PRD A14, A122): sends and receives pictures over a
//! network as NDI® sources for the NDI Out and NDI In operators. NDI® is a
//! registered trademark of Vizrt NDI AB (<https://ndi.video>).
//!
//! The NDI library is proprietary. No file of the NDI SDK is in this crate
//! or in Lasair, and nothing links it: the user installs NDI's own runtime
//! ([`RUNTIME_URL`]), and this library opens it at run time, the first time
//! an NDI operator cooks. The declarations in [`sdk`] are this crate's own,
//! of the published C interface. No core crate depends on this one (the
//! test below); the app loads the library it builds (`lsr-io/src/ndi.rs`,
//! docs/ndi.md).
//!
//! The interface is small and versioned ([`ABI`]): C functions named
//! `lsr_ndi_*`. A handle is used by one thread at a time; handles of
//! different senders and receivers are independent.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::Mutex;

mod sdk;

/// The interface's version. The app refuses a plugin of another; change
/// it with any change to a function or to [`LsrNdiPicture`].
pub const ABI: u32 = 1;

/// NDI's installer of the runtime library.
pub const RUNTIME_URL: &str = if cfg!(target_os = "macos") {
    "https://ndi.link/NDIRedistV6Apple"
} else if cfg!(windows) {
    "https://ndi.link/NDIRedistV6"
} else {
    "https://ndi.video/tools"
};

/// The largest side of a picture either way.
const MAX_SIDE: u32 = 16384;

/// A picture of 8-bit RGBA, rows top to bottom, alpha not multiplied into
/// the colours (NDI's convention and Lasair's).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct LsrNdiPicture {
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
    /// 0: the fourth byte has no meaning, the picture is opaque.
    pub alpha: u32,
    /// Pictures a second, as a fraction.
    pub rate_n: u32,
    pub rate_d: u32,
    pub pixels: *const u8,
}

const _: () = assert!(size_of::<LsrNdiPicture>() == 32);

/// The runtime, once it was opened. It stays open: its threads outlive any
/// one sender or receiver.
static RUNTIME: Mutex<Option<&'static sdk::Runtime>> = Mutex::new(None);
/// The finder behind [`lsr_ndi_sources`], from the first call on.
static FINDER: Mutex<Option<Finder>> = Mutex::new(None);

struct Finder(sdk::Handle);
// SAFETY: the finder may be used from any thread; the lock makes it one at
// a time.
unsafe impl Send for Finder {}

fn runtime() -> Option<&'static sdk::Runtime> {
    *RUNTIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the runtime is looked for, in order: the folder the environment
/// names (NDI's installer sets it on Windows), where the installer puts it,
/// and the SDK's.
fn places() -> Vec<PathBuf> {
    let mut places = Vec::new();
    for var in ["NDI_RUNTIME_DIR_V6", "NDI_RUNTIME_DIR_V5"] {
        if let Some(dir) = std::env::var_os(var).filter(|d| !d.is_empty()) {
            places.push(PathBuf::from(dir).join(sdk::LIBRARY));
        }
    }
    if cfg!(target_os = "macos") {
        places.push(PathBuf::from("/usr/local/lib").join(sdk::LIBRARY));
        places.push(PathBuf::from("/Library/NDI SDK for Apple/lib/macOS").join(sdk::LIBRARY));
    } else if cfg!(windows) {
        // The installer's folder: a running program does not see the
        // variable the installer has just set.
        if let Some(dir) = std::env::var_os("ProgramFiles") {
            let folder = PathBuf::from(dir).join("NDI").join("NDI 6 Runtime");
            places.push(folder.join("v6").join(sdk::LIBRARY));
        }
    } else if cfg!(target_os = "linux") {
        places.push(PathBuf::from("/usr/local/lib").join(sdk::LIBRARY));
        places.push(PathBuf::from("/usr/lib").join(sdk::LIBRARY));
    }
    places
}

fn open_runtime() -> Result<&'static sdk::Runtime, String> {
    let mut held = RUNTIME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(runtime) = *held {
        return Ok(runtime);
    }
    let Some(path) = places().into_iter().find(|p| p.is_file()) else {
        return Err(format!(
            "the NDI\u{ae} runtime is not installed: get it from {RUNTIME_URL} (docs/ndi.md)"
        ));
    };
    let runtime = sdk::Runtime::open(&path)?;
    let runtime: &'static sdk::Runtime = Box::leak(Box::new(runtime));
    *held = Some(runtime);
    Ok(runtime)
}

/// Writes `text` to the caller's `size` bytes at `to`, cut to fit and
/// ended with a zero.
///
/// # Safety
/// `to` is null, or valid for writes of `size` bytes.
unsafe fn give(text: &str, to: *mut c_char, size: usize) {
    if to.is_null() || size == 0 {
        return;
    }
    let mut len = text.len().min(size - 1);
    while !text.is_char_boundary(len) {
        len -= 1;
    }
    // SAFETY: `len` + 1 bytes fit, by the caller's word.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), to.cast::<u8>(), len);
        *to.add(len) = 0;
    }
}

/// # Safety
/// `text` is null or a string ended with a zero.
unsafe fn string(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller's word.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// The interface's version ([`ABI`]).
#[unsafe(no_mangle)]
pub extern "C" fn lsr_ndi_abi() -> u32 {
    ABI
}

/// Opens the NDI runtime if it is not open yet: 1 if it is there. `text`
/// (`size` bytes) gets the runtime's version, or why there is none; it may
/// be asked again after the user installed it. Reads the disk: not for a
/// render thread.
///
/// # Safety
/// `text` is null, or valid for writes of `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_open(text: *mut c_char, size: usize) -> u8 {
    let (found, said) = match open_runtime() {
        // SAFETY: the runtime is open; it gives a constant string.
        Ok(rt) => (1, unsafe { string((rt.version)()) }),
        Err(e) => (0, e),
    };
    // SAFETY: the caller's word.
    unsafe { give(&said, text, size) };
    found
}

/// The names of the NDI sources on the network now, one to a line, into
/// `text` (`size` bytes; the last ones that do not fit are left out). The
/// first call starts looking, and finds the first ones a moment later.
/// Without the runtime there are none.
///
/// # Safety
/// `text` is null, or valid for writes of `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_sources(text: *mut c_char, size: usize) {
    let mut names = String::new();
    if let Some(rt) = runtime() {
        let mut finder = FINDER.lock().unwrap_or_else(|e| e.into_inner());
        if finder.is_none() {
            // SAFETY: null asks for the defaults: local sources, all groups.
            let handle = unsafe { (rt.find_create)(std::ptr::null()) };
            *finder = (!handle.is_null()).then_some(Finder(handle));
        }
        if let Some(finder) = &*finder {
            let mut count = 0u32;
            // SAFETY: a live finder under the lock; the list is valid until
            // the next call for it, which the lock keeps away.
            let list = unsafe { (rt.find_sources)(finder.0, &mut count) };
            for i in 0..count as usize {
                if list.is_null() {
                    break;
                }
                // SAFETY: `count` entries, each with a string or null.
                let name = unsafe { string((*list.add(i)).name) };
                if name.is_empty() || names.len() + name.len() + 2 > size {
                    continue;
                }
                if !names.is_empty() {
                    names.push('\n');
                }
                names.push_str(&name);
            }
        }
    }
    // SAFETY: the caller's word.
    unsafe { give(&names, text, size) };
}

struct Sender {
    rt: &'static sdk::Runtime,
    handle: sdk::Handle,
}

/// A source called `name` on this computer, there for the network until
/// [`lsr_ndi_send_free`]; null without the runtime or when NDI refuses.
/// `full` (`size` bytes) gets the name others see, "COMPUTER (name)".
///
/// # Safety
/// `name` is a string ended with a zero; `full` is null, or valid for
/// writes of `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_send_new(
    name: *const c_char,
    full: *mut c_char,
    size: usize,
) -> *mut c_void {
    let Some(rt) = runtime() else {
        return std::ptr::null_mut();
    };
    let settings = sdk::SendCreate {
        name,
        groups: std::ptr::null(),
        // The show has its own clock: sending never waits for NDI's.
        clock_video: false,
        clock_audio: false,
    };
    // SAFETY: the settings live for the call; `name` by the caller's word.
    let handle = unsafe { (rt.send_create)(&settings) };
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: a live sender; its source name is valid as long as it is.
    unsafe {
        let source = (rt.send_name)(handle);
        let seen = if source.is_null() {
            string(name)
        } else {
            string((*source).name)
        };
        give(&seen, full, size);
    }
    Box::into_raw(Box::new(Sender { rt, handle })).cast()
}

/// Sends `picture` and returns when NDI is done with its pixels. Returns 0
/// for one that cannot be sent (no size, or rows shorter than its width).
///
/// # Safety
/// `sender` is null or from [`lsr_ndi_send_new`], used by this thread
/// only; `picture` is null, or its pixels are valid for its rows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_send(sender: *mut c_void, picture: *const LsrNdiPicture) -> u8 {
    // SAFETY: the caller's word.
    let (Some(s), Some(p)) = (unsafe { sender.cast::<Sender>().as_ref() }, unsafe {
        picture.as_ref()
    }) else {
        return 0;
    };
    let fits = |side: u32| (1..=MAX_SIDE).contains(&side);
    if !fits(p.width) || !fits(p.height) || p.stride < p.width * 4 || p.pixels.is_null() {
        return 0;
    }
    let mut frame = sdk::VideoFrame::empty();
    frame.width = p.width as i32;
    frame.height = p.height as i32;
    frame.four_cc = if p.alpha == 0 { sdk::RGBX } else { sdk::RGBA };
    frame.rate_n = p.rate_n.clamp(1, i32::MAX as u32) as i32;
    frame.rate_d = p.rate_d.clamp(1, i32::MAX as u32) as i32;
    frame.pixels = p.pixels.cast_mut();
    frame.stride = p.stride as i32;
    // SAFETY: a live sender and a frame that describes the caller's
    // pixels, which this call only reads and is done with when it returns.
    unsafe { (s.rt.send_video)(s.handle, &frame) };
    1
}

/// How many receivers `sender` has.
///
/// # Safety
/// As for [`lsr_ndi_send`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_send_receivers(sender: *mut c_void) -> u32 {
    // SAFETY: the caller's word; 0 ms does not wait.
    unsafe { sender.cast::<Sender>().as_ref() }.map_or(0, |s| {
        unsafe { (s.rt.send_connections)(s.handle, 0) }.max(0) as u32
    })
}

/// Takes the source off the network.
///
/// # Safety
/// As for [`lsr_ndi_send`], and not used after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_send_free(sender: *mut c_void) {
    if sender.is_null() {
        return;
    }
    // SAFETY: from `Box::into_raw` in `lsr_ndi_send_new`, freed once.
    unsafe {
        let s = Box::from_raw(sender.cast::<Sender>());
        (s.rt.send_destroy)(s.handle);
    }
}

struct Receiver {
    rt: &'static sdk::Runtime,
    handle: sdk::Handle,
    /// The picture given last, which is NDI's memory until it is returned.
    held: Option<sdk::VideoFrame>,
}

impl Receiver {
    fn release(&mut self) {
        if let Some(frame) = self.held.take() {
            // SAFETY: a frame of this receiver's, returned once.
            unsafe { (self.rt.recv_free_video)(self.handle, &frame) };
        }
    }
}

/// Receives the source called `source` ("COMPUTER (name)"), now or when it
/// appears, and again after it was gone. `preview` 1 takes NDI's small
/// preview stream instead of the full one. Null without the runtime.
///
/// # Safety
/// `source` is a string ended with a zero.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_recv_new(source: *const c_char, preview: u8) -> *mut c_void {
    let Some(rt) = runtime() else {
        return std::ptr::null_mut();
    };
    let own = CString::new("Lasair").expect("no zero in it");
    let settings = sdk::RecvCreate {
        source: sdk::Source {
            name: source,
            address: std::ptr::null(),
        },
        colours: sdk::COLOURS_RGBX_RGBA,
        bandwidth: if preview == 0 {
            sdk::BANDWIDTH_HIGHEST
        } else {
            sdk::BANDWIDTH_LOWEST
        },
        fields: false,
        name: own.as_ptr(),
    };
    // SAFETY: the settings and their strings live for the call.
    let handle = unsafe { (rt.recv_create)(&settings) };
    if handle.is_null() {
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(Receiver {
        rt,
        handle,
        held: None,
    }))
    .cast()
}

/// The newest picture that came since the last call, waiting up to
/// `wait_ms` for one: 1 and `picture`, whose pixels stay valid until the
/// next call or [`lsr_ndi_recv_free`]; 0 if none came. Older ones are
/// skipped.
///
/// # Safety
/// `receiver` is null or from [`lsr_ndi_recv_new`], used by this thread
/// only; `picture` is null or valid for a write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_recv(
    receiver: *mut c_void,
    wait_ms: u32,
    picture: *mut LsrNdiPicture,
) -> u8 {
    // SAFETY: the caller's word.
    let Some(r) = (unsafe { receiver.cast::<Receiver>().as_mut() }) else {
        return 0;
    };
    r.release();
    // Some answers are no picture (a change of state, the end of the
    // queue); a bound, so that a stream of those does not hold the caller.
    let mut wait = wait_ms;
    for _ in 0..32 {
        let mut frame = sdk::VideoFrame::empty();
        // SAFETY: a live receiver; audio and metadata are not asked for.
        let kind = unsafe {
            (r.rt.recv_capture)(
                r.handle,
                &mut frame,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                wait,
            )
        };
        wait = 0;
        match kind {
            sdk::FRAME_VIDEO => {
                r.release();
                r.held = Some(frame);
            }
            sdk::FRAME_STATUS | sdk::FRAME_SOURCE => {}
            _ => break,
        }
    }
    let Some(frame) = &r.held else { return 0 };
    let Some(got) = describe(frame) else {
        r.release();
        return 0;
    };
    if !picture.is_null() {
        // SAFETY: the caller's word.
        unsafe { *picture = got };
    }
    1
}

/// `frame` as the interface gives it, if it is a picture we asked for.
fn describe(frame: &sdk::VideoFrame) -> Option<LsrNdiPicture> {
    let side = |v: i32| u32::try_from(v).ok().filter(|v| (1..=MAX_SIDE).contains(v));
    let (width, height) = (side(frame.width)?, side(frame.height)?);
    let stride = u32::try_from(frame.stride)
        .ok()
        .filter(|s| *s >= width * 4)?;
    let alpha = match frame.four_cc {
        sdk::RGBA => 1,
        sdk::RGBX => 0,
        _ => return None,
    };
    (!frame.pixels.is_null()).then_some(LsrNdiPicture {
        width,
        height,
        stride,
        alpha,
        rate_n: frame.rate_n.max(0) as u32,
        rate_d: frame.rate_d.max(1) as u32,
        pixels: frame.pixels,
    })
}

/// Whether the source is there: 1 while connected to it.
///
/// # Safety
/// As for [`lsr_ndi_recv`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_recv_connected(receiver: *mut c_void) -> u8 {
    // SAFETY: the caller's word.
    unsafe { receiver.cast::<Receiver>().as_ref() }.map_or(0, |r| {
        u8::from(unsafe { (r.rt.recv_connections)(r.handle) } > 0)
    })
}

/// Stops receiving.
///
/// # Safety
/// As for [`lsr_ndi_recv`], and not used after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsr_ndi_recv_free(receiver: *mut c_void) {
    if receiver.is_null() {
        return;
    }
    // SAFETY: from `Box::into_raw` in `lsr_ndi_recv_new`, freed once.
    unsafe {
        let mut r = Box::from_raw(receiver.cast::<Receiver>());
        r.release();
        (r.rt.recv_destroy)(r.handle);
    }
}

/// Stops looking for sources. At the app's end, after every sender and
/// receiver was freed. The runtime itself stays open to the end of the
/// process, as its library does.
#[unsafe(no_mangle)]
pub extern "C" fn lsr_ndi_stop() {
    let finder = FINDER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let (Some(rt), Some(finder)) = (runtime(), finder) {
        // SAFETY: the finder was taken: nobody else has it.
        unsafe { (rt.find_destroy)(finder.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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

    #[test]
    fn text_is_cut_to_fit_and_ended() {
        let mut buffer = [1 as c_char; 6];
        // SAFETY: the buffer has the size given.
        let read = |b: &[c_char]| unsafe { string(b.as_ptr()) };
        unsafe { give("caf\u{e9}s", buffer.as_mut_ptr(), buffer.len()) };
        assert_eq!(read(&buffer), "caf\u{e9}");
        unsafe { give("abcd\u{e9}", buffer.as_mut_ptr(), buffer.len()) };
        assert_eq!(read(&buffer), "abcd", "no half a letter");
        unsafe { give("x", std::ptr::null_mut(), 9) };
        assert_eq!(unsafe { string(std::ptr::null()) }, "");
    }

    #[test]
    fn a_frame_that_is_no_picture_is_refused() {
        let pixels = [0u8; 64];
        let mut frame = sdk::VideoFrame::empty();
        assert!(describe(&frame).is_none());
        frame.width = 4;
        frame.height = 2;
        frame.stride = 32;
        frame.four_cc = sdk::RGBX;
        frame.pixels = pixels.as_ptr().cast_mut();
        let got = describe(&frame).unwrap();
        assert_eq!(
            (got.width, got.height, got.stride, got.alpha),
            (4, 2, 32, 0)
        );
        for spoil in [
            (|f| f.stride = 8) as fn(&mut sdk::VideoFrame),
            |f| f.width = -4,
            |f| f.height = 40_000,
            |f| f.four_cc = 0x5956_5955,
            |f| f.pixels = std::ptr::null_mut(),
        ] {
            let mut bad = frame;
            spoil(&mut bad);
            assert!(describe(&bad).is_none(), "{bad:?}");
        }
    }

    /// Without the runtime every function is harmless.
    #[test]
    fn null_handles_do_nothing() {
        let none = std::ptr::null_mut();
        // SAFETY: null is allowed everywhere here.
        unsafe {
            assert_eq!(lsr_ndi_send(none, std::ptr::null()), 0);
            assert_eq!(lsr_ndi_send_receivers(none), 0);
            assert_eq!(lsr_ndi_recv(none, 0, std::ptr::null_mut()), 0);
            assert_eq!(lsr_ndi_recv_connected(none), 0);
            lsr_ndi_send_free(none);
            lsr_ndi_recv_free(none);
        }
    }

    /// A picture sent is the picture received, on this computer, with the
    /// installed runtime (or the one `NDI_RUNTIME_DIR_V6` names). It
    /// announces a source on the local network, so it runs only when asked.
    #[test]
    #[ignore = "needs the NDI runtime, and announces a source on the network"]
    fn a_picture_goes_there_and_back() {
        let mut text = [0 as c_char; 512];
        let name = CString::new(format!("lsr-test-{}", std::process::id())).unwrap();
        // SAFETY: buffers with their sizes, handles used on this thread.
        unsafe {
            let there = lsr_ndi_open(text.as_mut_ptr(), text.len());
            assert_eq!(there, 1, "{}", string(text.as_ptr()));
            eprintln!("{}", string(text.as_ptr()));
            let sender = lsr_ndi_send_new(name.as_ptr(), text.as_mut_ptr(), text.len());
            assert!(!sender.is_null());
            let full = CStr::from_ptr(text.as_ptr()).to_owned();
            assert!(full.to_string_lossy().contains("(lsr-test-"), "{full:?}");
            let receiver = lsr_ndi_recv_new(full.as_ptr(), 0);
            assert!(!receiver.is_null());
            // Left half red, right half half-transparent blue; rows padded.
            let (w, h, stride) = (64u32, 32u32, 320u32);
            let mut pixels = vec![9u8; (stride * h) as usize];
            for row in pixels.chunks_mut(stride as usize) {
                for (x, px) in row[..(w * 4) as usize].chunks_mut(4).enumerate() {
                    px.copy_from_slice(if x < 32 {
                        &[255, 0, 0, 255]
                    } else {
                        &[0, 0, 255, 128]
                    });
                }
            }
            let picture = LsrNdiPicture {
                width: w,
                height: h,
                stride,
                alpha: 1,
                rate_n: 60,
                rate_d: 1,
                pixels: pixels.as_ptr(),
            };
            let started = std::time::Instant::now();
            let mut got = picture;
            loop {
                assert_eq!(lsr_ndi_send(sender, &picture), 1);
                if lsr_ndi_recv(receiver, 20, &mut got) == 1 {
                    break;
                }
                assert!(started.elapsed().as_secs() < 20, "nothing came");
            }
            assert_eq!((got.width, got.height, got.alpha), (w, h, 1));
            let near = |x: u32, want: [u8; 4]| {
                let at = (16 * got.stride + x * 4) as usize;
                let px = std::slice::from_raw_parts(got.pixels.add(at), 4);
                assert!(
                    // NDI's codec is lossy: most in a saturated blue.
                    px.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 20) && px[3] == want[3],
                    "{x}: {px:?} for {want:?}"
                );
            };
            near(8, [255, 0, 0, 255]);
            near(56, [0, 0, 255, 128]);
            assert_eq!(lsr_ndi_send_receivers(sender), 1);
            assert_eq!(lsr_ndi_recv_connected(receiver), 1);
            // Found by the finder too.
            let listed = |text: &mut [c_char]| {
                lsr_ndi_sources(text.as_mut_ptr(), text.len());
                let names = string(text.as_ptr());
                names.lines().any(|n| n == full.to_string_lossy())
            };
            let mut list = vec![0 as c_char; 65536];
            while !listed(&mut list) {
                assert!(started.elapsed().as_secs() < 30, "not listed");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            lsr_ndi_recv_free(receiver);
            lsr_ndi_send_free(sender);
            lsr_ndi_stop();
        }
    }
}
