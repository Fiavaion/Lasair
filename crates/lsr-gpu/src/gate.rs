//! Whose turn it is on the GPU's queue while a surface is configured.
//!
//! The app draws from two threads on one device (the editor and the show,
//! PRD A78). `Surface::configure` waits until the device has finished all
//! that was submitted, and wgpu 30 fails it ("Failed to wait for GPU to
//! come idle before reconfiguring the Surface") when another thread
//! submitted during that wait. It then also drops the `map_async`
//! callbacks it had collected ([`crate::MAP_LOST`]). So configures and
//! submits take turns:
//!
//! - a thread that submits is in a section ([`submitting`]) for as long as
//!   it may submit;
//! - a thread that configures a surface takes the gate alone
//!   ([`configuring`]): it waits until no other thread is in a section,
//!   and no section starts until it is done.
//!
//! A section costs a lock taken and released twice and allocates nothing,
//! so the show is in one for every frame. A thread that holds the gate may
//! ask again: the inner request does nothing.
//!
//! There is one gate for the process, as there is one device. A thread
//! that submits outside a section can still make a configure fail, so a
//! caller keeps its retry.

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

#[derive(Debug)]
struct State {
    /// Threads in a section.
    submitting: u32,
    /// A thread has the gate alone.
    configuring: bool,
    /// Threads waiting to have it alone: no section starts meanwhile, or
    /// a busy submitter would keep them out for ever.
    waiting: u32,
}

#[derive(Debug)]
struct Gate {
    state: Mutex<State>,
    changed: Condvar,
}

/// What a thread holds of the gate it uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Held {
    Nothing,
    Section,
    Alone,
}

thread_local! {
    static HELD: Cell<Held> = const { Cell::new(Held::Nothing) };
}

static GATE: Gate = Gate::new();

impl Gate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                submitting: 0,
                configuring: false,
                waiting: 0,
            }),
            changed: Condvar::new(),
        }
    }

    /// The counts are whole whenever the lock is free, so a holder that
    /// panicked left nothing half done.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a section, once no thread configures or waits to.
    fn enter_section(&self) {
        let mut state = self.lock();
        while state.configuring || state.waiting > 0 {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.submitting += 1;
        HELD.set(Held::Section);
    }

    /// Takes the gate alone, once no thread is in a section; `false` if
    /// that took longer than `patience`.
    fn enter_alone(&self, patience: Duration) -> bool {
        let mut state = self.lock();
        state.waiting += 1;
        state = self
            .changed
            .wait_timeout_while(state, patience, |s| s.submitting > 0 || s.configuring)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        state.waiting -= 1;
        if state.submitting > 0 || state.configuring {
            drop(state);
            // Sections that waited for this thread may start.
            self.changed.notify_all();
            return false;
        }
        state.configuring = true;
        HELD.set(Held::Alone);
        true
    }

    /// Lets go of what this thread holds.
    fn leave(&self) {
        let wake = {
            let mut state = self.lock();
            match HELD.replace(Held::Nothing) {
                Held::Nothing => false,
                Held::Section => {
                    state.submitting -= 1;
                    // Only a thread that waits to configure waits for this.
                    state.waiting > 0
                }
                Held::Alone => {
                    state.configuring = false;
                    true
                }
            }
        };
        if wake {
            self.changed.notify_all();
        }
    }

    fn submitting(&'static self) -> Submitting {
        let took = HELD.get() == Held::Nothing;
        if took {
            self.enter_section();
        }
        Submitting {
            gate: self,
            took,
            here: PhantomData,
        }
    }

    fn configuring(&'static self, patience: Duration) -> Option<Configuring> {
        let held = HELD.get();
        if held == Held::Alone {
            return Some(Configuring {
                gate: self,
                took: false,
                resume: false,
                here: PhantomData,
            });
        }
        // A section of this thread's own is left for the configure and
        // taken up again after it.
        let resume = held == Held::Section;
        if resume {
            self.leave();
        }
        if !self.enter_alone(patience) {
            if resume {
                self.enter_section();
            }
            return None;
        }
        Some(Configuring {
            gate: self,
            took: true,
            resume,
            here: PhantomData,
        })
    }
}

/// A section: until this is dropped the thread may submit, and no other
/// thread configures a surface.
#[derive(Debug)]
#[must_use = "the section ends when this is dropped"]
pub struct Submitting {
    gate: &'static Gate,
    /// This one started the section (the thread held nothing).
    took: bool,
    /// Tied to its thread.
    here: PhantomData<*const ()>,
}

impl Drop for Submitting {
    fn drop(&mut self) {
        if self.took {
            // What was asked for inside it has been dropped first.
            debug_assert_eq!(HELD.get(), Held::Section);
            self.gate.leave();
        }
    }
}

/// The gate alone: until this is dropped no other thread is in a section.
#[derive(Debug)]
#[must_use = "the gate is free again when this is dropped"]
pub struct Configuring {
    gate: &'static Gate,
    took: bool,
    /// The thread was in a section, which goes on afterwards.
    resume: bool,
    here: PhantomData<*const ()>,
}

impl Drop for Configuring {
    fn drop(&mut self) {
        if self.took {
            debug_assert_eq!(HELD.get(), Held::Alone);
            self.gate.leave();
            if self.resume {
                self.gate.enter_section();
            }
        }
    }
}

/// Starts a section for this thread: it may submit until the result is
/// dropped. Waits while another thread configures a surface.
pub fn submitting() -> Submitting {
    GATE.submitting()
}

/// Takes the gate alone to configure a surface, waiting up to `patience`
/// for the other threads to end their sections; `None` if they did not,
/// and the configure is better tried later. A section of the calling
/// thread's own is set aside meanwhile.
pub fn configuring(patience: Duration) -> Option<Configuring> {
    GATE.configuring(patience)
}

/// The editor's thread. Its surfaces are configured and its frames
/// submitted inside eframe, in the course of one call of an event handler:
/// first a configure, if the event asks for one, then the app's frame,
/// then the painting. So the app says where in that course it is, and the
/// gate is held across the calls.
pub mod editor {
    use super::{GATE, HELD, Held};
    use std::marker::PhantomData;
    use std::time::Duration;

    /// Before eframe is handed an event it answers by configuring a
    /// surface: the gate alone, until the app's frame starts ([`frame`])
    /// or the handler returns ([`done`]). If the other threads do not end
    /// their sections within `patience` the event goes ahead all the same,
    /// and the configure may fail as it could without a gate.
    pub fn configures(patience: Duration) {
        if HELD.get() == Held::Nothing {
            // Got or not, the event is handled.
            let _ = GATE.enter_alone(patience);
        }
    }

    /// The app's frame starts: what eframe was going to configure is
    /// configured, and the gate is let go. When the result is dropped, at
    /// the end of the app's frame, a section starts: eframe paints and
    /// submits next, until [`done`].
    pub fn frame() -> ThenPaints {
        GATE.leave();
        ThenPaints(PhantomData)
    }

    /// See [`frame`]. Tied to its thread.
    #[derive(Debug)]
    #[must_use = "the painting's section starts when this is dropped"]
    pub struct ThenPaints(PhantomData<*const ()>);

    impl Drop for ThenPaints {
        fn drop(&mut self) {
            if HELD.get() == Held::Nothing {
                GATE.enter_section();
            }
        }
    }

    /// eframe's handler returned: whatever this thread held is let go.
    pub fn done() {
        GATE.leave();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;

    const LONG: Duration = Duration::from_secs(20);
    const SHORT: Duration = Duration::from_millis(30);

    /// A gate of the test's own: the tests run side by side.
    fn gate() -> &'static Gate {
        Box::leak(Box::new(Gate::new()))
    }

    #[test]
    fn a_configure_waits_for_the_sections_and_holds_new_ones_back() {
        let gate = gate();
        let section = gate.submitting();
        let configured = &*Box::leak(Box::new(AtomicBool::new(false)));
        let (alone, is_alone) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            let held = gate.configuring(LONG).expect("the section ended");
            configured.store(true, Ordering::SeqCst);
            alone.send(()).unwrap();
            released.recv().unwrap();
            drop(held);
        });
        // It waits for as long as the section lasts.
        std::thread::sleep(SHORT);
        assert!(!configured.load(Ordering::SeqCst));
        drop(section);
        is_alone.recv().unwrap();
        // And while it configures, a new section waits.
        let asked = Instant::now();
        let waiter = std::thread::spawn(move || {
            let _section = gate.submitting();
            asked.elapsed()
        });
        std::thread::sleep(SHORT);
        assert!(!waiter.is_finished());
        release.send(()).unwrap();
        assert!(waiter.join().unwrap() >= SHORT);
        other.join().unwrap();
    }

    #[test]
    fn a_configure_gives_up_after_its_patience() {
        let gate = gate();
        let section = gate.submitting();
        let other = std::thread::spawn(move || gate.configuring(SHORT).is_none());
        assert!(other.join().unwrap(), "the section never ended");
        // Nothing is left of the attempt: sections start, and a configure
        // goes through once the section is over.
        assert!(
            std::thread::spawn(move || drop(gate.submitting()))
                .join()
                .is_ok()
        );
        drop(section);
        assert!(gate.configuring(SHORT).is_some());
    }

    /// While a thread waits to configure no section starts; when it gives
    /// up, the sections that waited for it do.
    #[test]
    fn a_section_that_waited_for_a_configure_starts_when_it_gives_up() {
        let gate = gate();
        let section = gate.submitting();
        let patience = SHORT * 4;
        let configure = std::thread::spawn(move || gate.configuring(patience).is_none());
        // Let it start waiting, then ask for a section beside it.
        std::thread::sleep(SHORT);
        let (started, has_started) = mpsc::channel();
        let asked = Instant::now();
        let other = std::thread::spawn(move || {
            let _section = gate.submitting();
            started.send(asked.elapsed()).unwrap();
        });
        let waited = has_started
            .recv_timeout(LONG)
            .expect("the section never started");
        assert!(waited >= SHORT, "it waited for the configure: {waited:?}");
        assert!(configure.join().unwrap(), "the first section never ended");
        other.join().unwrap();
        drop(section);
    }

    #[test]
    fn sections_do_not_wait_for_each_other() {
        let gate = gate();
        let _section = gate.submitting();
        let other = std::thread::spawn(move || drop(gate.submitting()));
        assert!(other.join().is_ok());
    }

    /// The show configures its windows' surfaces in the middle of its
    /// frame, which is a section.
    #[test]
    fn a_thread_in_a_section_configures_and_is_in_its_section_again() {
        let gate = gate();
        let alone_elsewhere =
            move || std::thread::spawn(move || gate.configuring(SHORT).is_some()).join();
        let section = gate.submitting();
        {
            let _inner = gate.submitting();
        }
        assert_eq!(HELD.get(), Held::Section, "the inner one ended nothing");
        {
            let _alone = gate.configuring(SHORT).expect("no other thread holds it");
            assert_eq!(HELD.get(), Held::Alone);
            let _again = gate.configuring(SHORT).expect("it is this thread's");
            let _section = gate.submitting();
            assert_eq!(HELD.get(), Held::Alone);
        }
        assert_eq!(HELD.get(), Held::Section);
        assert!(!alone_elsewhere().unwrap(), "the section goes on");
        drop(section);
        assert_eq!(HELD.get(), Held::Nothing);
        assert!(alone_elsewhere().unwrap());
    }

    /// A configure that gave up leaves its thread in the section it was in.
    #[test]
    fn a_configure_that_gives_up_keeps_its_threads_section() {
        let gate = gate();
        let (entered, is_in) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let other = std::thread::spawn(move || {
            let _section = gate.submitting();
            entered.send(()).unwrap();
            released.recv().unwrap();
        });
        is_in.recv().unwrap();
        let section = gate.submitting();
        assert!(gate.configuring(SHORT).is_none());
        assert_eq!(HELD.get(), Held::Section);
        release.send(()).unwrap();
        other.join().unwrap();
        drop(section);
        assert_eq!(HELD.get(), Held::Nothing);
    }

    /// The editor's course through one of eframe's handlers. This test
    /// uses the process's gate, as the editor does; no other test of this
    /// crate does.
    #[test]
    fn the_editor_holds_the_gate_across_eframes_calls() {
        let alone_elsewhere = || std::thread::spawn(|| configuring(SHORT).is_some()).join();
        let section_elsewhere = || {
            let asked = Instant::now();
            std::thread::spawn(move || {
                let _section = submitting();
                asked.elapsed()
            })
        };
        // A resize: alone while eframe configures.
        editor::configures(SHORT);
        assert_eq!(HELD.get(), Held::Alone);
        let waiter = section_elsewhere();
        std::thread::sleep(SHORT);
        assert!(!waiter.is_finished(), "the show waits for the configure");
        // The app's frame: free.
        let frame = editor::frame();
        assert_eq!(HELD.get(), Held::Nothing);
        assert!(waiter.join().unwrap() >= SHORT);
        assert!(alone_elsewhere().unwrap());
        // Painting: a section.
        drop(frame);
        assert_eq!(HELD.get(), Held::Section);
        assert!(!alone_elsewhere().unwrap());
        // The handler returned.
        editor::done();
        assert_eq!(HELD.get(), Held::Nothing);
        assert!(alone_elsewhere().unwrap());
        // An event without a configure, and one without a frame.
        drop(editor::frame());
        assert_eq!(HELD.get(), Held::Section);
        editor::done();
        editor::configures(SHORT);
        editor::done();
        assert_eq!(HELD.get(), Held::Nothing);
        editor::done();
    }
}
