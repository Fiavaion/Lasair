//! Waking the editor from another thread.
//!
//! `egui::Context::request_repaint` takes the context's lock, which the
//! editor's frame takes thousands of times. A thread that asks while the
//! editor draws finds it taken and gives its time slice away, and on a
//! computer whose cores are all busy macOS runs it again 10 ms later
//! (measured on the show's thread and the OSC listener's, and on the
//! editor's own, which they held up the same way). So another thread
//! sends the event loop a message instead, and the main thread asks egui
//! when it gets it: it is not in the editor's frame then.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use eframe::UserEvent;
use winit::event_loop::EventLoopProxy;

struct Editor {
    proxy: EventLoopProxy<UserEvent>,
    /// The editor's context, from the first thread that asked.
    ctx: OnceLock<egui::Context>,
    /// A message is on its way: one is enough.
    sent: AtomicBool,
}

static EDITOR: OnceLock<Editor> = OnceLock::new();

/// A pass number no frame of egui's has: it marks our message among
/// eframe's own.
const OURS: u64 = u64::MAX;

/// The event loop the editor runs in, before it starts.
pub fn install(proxy: EventLoopProxy<UserEvent>) {
    let _ = EDITOR.set(Editor {
        proxy,
        ctx: OnceLock::new(),
        sent: AtomicBool::new(false),
    });
}

/// Asks for a frame of the editor, from any thread. Without an event
/// loop of ours (a test), egui is asked directly.
pub fn editor(ctx: &egui::Context) {
    let Some(editor) = EDITOR.get() else {
        ctx.request_repaint();
        return;
    };
    editor.ctx.get_or_init(|| ctx.clone());
    if !editor.sent.swap(true, Ordering::AcqRel) {
        // Refused only when the event loop is gone, and the editor with it.
        let _ = editor.proxy.send_event(UserEvent::RequestRepaint {
            viewport_id: egui::ViewportId::ROOT,
            when: Instant::now(),
            cumulative_pass_nr: OURS,
        });
    }
}

/// [`editor`] for one who has no context: nothing before the first call
/// of `editor`, when a frame is on its way anyway.
pub fn again() {
    if let Some(ctx) = EDITOR.get().and_then(|editor| editor.ctx.get()) {
        editor(ctx);
    }
}

/// On the main thread, for each of the event loop's user events: whether
/// it was a message of [`editor`]'s, which is answered here and is not
/// eframe's to see.
pub fn taken(event: &UserEvent) -> bool {
    let ours = matches!(
        event,
        UserEvent::RequestRepaint {
            cumulative_pass_nr: OURS,
            ..
        }
    );
    if ours && let Some(editor) = EDITOR.get() {
        // First, so that a thread that asks from now on sends again.
        editor.sent.store(false, Ordering::Release);
        if let Some(ctx) = editor.ctx.get() {
            ctx.request_repaint();
        }
    }
    ours
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_message_is_told_from_eframes() {
        let message = |cumulative_pass_nr| UserEvent::RequestRepaint {
            viewport_id: egui::ViewportId::ROOT,
            when: Instant::now(),
            cumulative_pass_nr,
        };
        assert!(taken(&message(OURS)));
        assert!(!taken(&message(0)));
        assert!(!taken(&message(OURS - 1)));
    }

    /// Without an event loop of ours, as in every test, egui is asked.
    #[test]
    fn without_an_event_loop_egui_is_asked() {
        let ctx = egui::Context::default();
        let asked = std::sync::Arc::new(AtomicBool::new(false));
        let heard = asked.clone();
        ctx.set_request_repaint_callback(move |_| heard.store(true, Ordering::SeqCst));
        editor(&ctx);
        assert!(asked.load(Ordering::SeqCst));
    }
}
