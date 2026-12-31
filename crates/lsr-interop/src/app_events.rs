//! What macOS asks of the app itself, not of a window: to open a project
//! double-clicked in the Finder, and to quit (Cmd+Q, the Dock, logging out).
//!
//! winit passes neither on, and ends the app at once when asked to quit, so
//! unsaved work would go without a question. AppKit asks the application's
//! delegate, which is winit's and must stay (it panics on another, whatever
//! its documentation says of 0.30), so [`install`] adds the two methods to
//! that. What was asked for is kept until the app takes it in a frame. Other systems ask
//! a window to close, or start the program with a path; there this module
//! is never told anything.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Projects asked for and not taken yet, oldest first.
static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static QUIT: AtomicBool = AtomicBool::new(false);
/// Nothing would be lost by ending now. True until the app says otherwise:
/// before its first frame there is nothing.
static MAY_QUIT: AtomicBool = AtomicBool::new(true);
static WAKE: OnceLock<fn()> = OnceLock::new();

/// The project to open, if one was asked for since the last call. Of
/// several the last counts: Lasair has one project open.
pub fn take_opened() -> Option<PathBuf> {
    let mut opened = OPENED.lock().unwrap_or_else(PoisonError::into_inner);
    let last = opened.pop();
    opened.clear();
    last
}

/// Whether quitting was asked for since the last call, and put off because
/// of [`set_may_quit`]`(false)`. The app closes as its window would.
pub fn take_quit() -> bool {
    QUIT.swap(false, Ordering::AcqRel)
}

/// Whether the app may end without a question or a wait.
pub fn set_may_quit(may: bool) {
    MAY_QUIT.store(may, Ordering::Release);
}

/// Only the delegate, and so only macOS, calls these.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn asked_to_open(paths: impl Iterator<Item = PathBuf>) {
    OPENED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(paths);
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// Returns whether the app ends now.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn asked_to_quit() -> bool {
    if MAY_QUIT.load(Ordering::Acquire) {
        return true;
    }
    QUIT.store(true, Ordering::Release);
    if let Some(wake) = WAKE.get() {
        wake();
    }
    false
}

/// Takes the application's requests. On the main thread, after the event
/// loop was made and before it runs; `wake` asks the app for a frame.
pub fn install(wake: fn()) {
    let _ = WAKE.set(wake);
    #[cfg(target_os = "macos")]
    delegate::install();
}

#[cfg(target_os = "macos")]
mod delegate {
    use objc2::ffi::class_addMethod;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{MainThreadMarker, sel};
    use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
    use objc2_foundation::{NSArray, NSURL};

    /// `application:openURLs:`
    extern "C-unwind" fn open_urls(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        urls: *mut NSArray<NSURL>,
    ) {
        // SAFETY: AppKit passes an array of URLs that lives for the call,
        // or nothing.
        let Some(urls) = (unsafe { urls.as_ref() }) else {
            return;
        };
        super::asked_to_open(
            urls.iter()
                .filter(|url| url.isFileURL())
                .filter_map(|url| Some(url.path()?.to_string().into())),
        );
    }

    /// `applicationShouldTerminate:`
    extern "C-unwind" fn should_terminate(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
    ) -> NSApplicationTerminateReply {
        if super::asked_to_quit() {
            NSApplicationTerminateReply::TerminateNow
        } else {
            NSApplicationTerminateReply::TerminateCancel
        }
    }

    pub fn install() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        let Some(delegate) = app.delegate() else {
            return;
        };
        let object: &AnyObject = (*delegate).as_ref();
        let class: *const AnyClass = object.class();
        // SAFETY: each function has the arguments and the result its
        // selector and type encoding say (`v@:@@`: nothing from two
        // objects; `Q@:@`: an unsigned integer, which the reply is, from
        // one), and is there as long as the program. Every method's
        // implementation is passed as an `Imp`. A method that the class has
        // already stays as it is.
        unsafe {
            let open: extern "C-unwind" fn(_, _, _, _) = open_urls;
            let quit: extern "C-unwind" fn(_, _, _) -> _ = should_terminate;
            class_addMethod(
                class.cast_mut(),
                sel!(application:openURLs:),
                std::mem::transmute::<
                    extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut NSArray<NSURL>),
                    Imp,
                >(open),
                c"v@:@@".as_ptr(),
            );
            class_addMethod(
                class.cast_mut(),
                sel!(applicationShouldTerminate:),
                std::mem::transmute::<
                    extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                    ) -> NSApplicationTerminateReply,
                    Imp,
                >(quit),
                c"Q@:@".as_ptr(),
            );
        }
        // AppKit looks at what a delegate answers when it is set.
        app.setDelegate(None);
        app.setDelegate(Some(&delegate));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Quitting is put off, and told to the app, only while something
    /// would be lost; of several projects the last is opened, once.
    #[test]
    fn requests_wait_for_the_app() {
        assert!(asked_to_quit(), "nothing to lose yet");
        assert!(!take_quit());
        set_may_quit(false);
        assert!(!asked_to_quit());
        assert!(take_quit());
        assert!(!take_quit(), "told once");
        set_may_quit(true);
        assert!(asked_to_quit());

        assert_eq!(take_opened(), None);
        asked_to_open(["/a.lasair", "/b.lasair"].into_iter().map(PathBuf::from));
        assert_eq!(take_opened(), Some("/b.lasair".into()));
        assert_eq!(take_opened(), None);
    }
}
