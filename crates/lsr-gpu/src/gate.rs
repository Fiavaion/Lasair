//! Whose turn it is on the GPU device.
//!
//! The app draws from two threads on one device (the editor and the show,
//! PRD A78). Two things go wrong when both are at it in the same moment.
//!
//! **A configure fails.** `Surface::configure` waits until the device has
//! finished all that was submitted, and wgpu 30 fails it ("Failed to wait
//! for GPU to come idle before reconfiguring the Surface") when another
//! thread submitted during that wait. It then also drops the `map_async`
//! callbacks it had collected ([`crate::MAP_LOST`]).
//!
//! **A frame stalls.** wgpu keeps locks for the whole device: nearly
//! every call takes one shared, `Queue::present` takes it alone. A thread
//! that finds it taken gives its time slice away (`sched_yield`), and on
//! a computer whose cores are all busy macOS runs it again 10 ms later,
//! whatever its priority. Two of those are a dropped frame.
//!
//! So the threads take turns here, where waiting is sleeping until the
//! other is done:
//!
//! - a thread that works on the device is in a section ([`working`]). Of
//!   the threads in sections one has the turn. Another waits for it, up
//!   to its patience, and then works beside it as it would without a
//!   gate: a long cook must not hold the editor, nor a slow editor the
//!   show;
//! - a thread that waits for something else, its display, steps aside
//!   meanwhile ([`aside`]);
//! - a thread that configures a surface takes the gate alone
//!   ([`configuring`]): it waits until no other thread is in a section,
//!   and no section starts until it is done.
//!
//! A section costs a lock taken and released twice and allocates nothing.
//! A thread that holds the gate may ask again: the inner request does
//! nothing.
//!
//! There is one gate for the process, as there is one device. A thread
//! that works outside a section can still make a configure fail, so a
//! caller keeps its retry.

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[derive(Debug)]
struct State {
    /// Threads in a section.
    working: u32,
    /// One of them has the turn.
    turn: bool,
    /// A thread has the gate alone.
    configuring: bool,
    /// Threads waiting to have it alone: no section starts meanwhile, or
    /// a busy thread would keep them out for ever.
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
    Section {
        /// With the turn, or beside the thread that has it.
        turn: bool,
        /// What it was started with, for when it is taken up again.
        patience: Duration,
    },
    Alone,
}

thread_local! {
    static HELD: Cell<Held> = const { Cell::new(Held::Nothing) };
    /// How long this thread has waited at the gate.
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

static GATE: Gate = Gate::new();

fn waited_since(asked: Instant) {
    WAITED.set(WAITED.get() + asked.elapsed());
}

impl Gate {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                working: 0,
                turn: false,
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

    /// Starts a section. Waits for as long as a thread configures or
    /// waits to, and then up to `patience` for the turn.
    fn enter_section(&self, patience: Duration) {
        let mut state = self.lock();
        // When this thread first had to wait, and since when for the turn.
        let (mut asked, mut for_turn) = (None, None);
        let turn = loop {
            if state.configuring || state.waiting > 0 {
                asked.get_or_insert_with(Instant::now);
                for_turn = None;
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            if !state.turn {
                break true;
            }
            let now = Instant::now();
            asked.get_or_insert(now);
            let left = patience.saturating_sub(now - *for_turn.get_or_insert(now));
            if left.is_zero() {
                break false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        state.working += 1;
        state.turn |= turn;
        drop(state);
        HELD.set(Held::Section { turn, patience });
        if let Some(asked) = asked {
            waited_since(asked);
        }
    }

    /// Takes the gate alone, once no thread is in a section; `false` if
    /// that took longer than `patience`.
    fn enter_alone(&self, patience: Duration) -> bool {
        let asked = Instant::now();
        let mut state = self.lock();
        state.waiting += 1;
        state = self
            .changed
            .wait_timeout_while(state, patience, |s| s.working > 0 || s.configuring)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        state.waiting -= 1;
        let alone = state.working == 0 && !state.configuring;
        state.configuring |= alone;
        drop(state);
        waited_since(asked);
        if alone {
            HELD.set(Held::Alone);
        } else {
            // Sections that waited for this thread may start.
            self.changed.notify_all();
        }
        alone
    }

    /// Lets go of what this thread holds.
    fn leave(&self) {
        let wake = {
            let mut state = self.lock();
            match HELD.replace(Held::Nothing) {
                Held::Nothing => false,
                Held::Section { turn, .. } => {
                    state.working -= 1;
                    if turn {
                        state.turn = false;
                    }
                    // A thread may wait for the turn, or to configure.
                    turn || state.waiting > 0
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

    fn working(&'static self, patience: Duration) -> Working {
        let took = HELD.get() == Held::Nothing;
        if took {
            self.enter_section(patience);
        }
        Working {
            gate: self,
            took,
            here: PhantomData,
        }
    }

    fn aside(&'static self) -> Aside {
        let resume = match HELD.get() {
            Held::Section { patience, .. } => Some(patience),
            Held::Nothing | Held::Alone => None,
        };
        if resume.is_some() {
            self.leave();
        }
        Aside {
            gate: self,
            resume,
            here: PhantomData,
        }
    }

    fn configuring(&'static self, patience: Duration) -> Option<Configuring> {
        // A section of this thread's own is left for the configure and
        // taken up again after it.
        let resume = match HELD.get() {
            Held::Alone => {
                return Some(Configuring {
                    gate: self,
                    took: false,
                    resume: None,
                    here: PhantomData,
                });
            }
            Held::Section { patience, .. } => Some(patience),
            Held::Nothing => None,
        };
        if resume.is_some() {
            self.leave();
        }
        if !self.enter_alone(patience) {
            if let Some(patience) = resume {
                self.enter_section(patience);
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

/// A section: until this is dropped the thread works on the device, and
/// no other thread configures a surface.
#[derive(Debug)]
#[must_use = "the section ends when this is dropped"]
pub struct Working {
    gate: &'static Gate,
    /// This one started the section (the thread held nothing).
    took: bool,
    /// Tied to its thread.
    here: PhantomData<*const ()>,
}

impl Drop for Working {
    fn drop(&mut self) {
        if self.took {
            // What was asked for inside it has been dropped first.
            debug_assert!(matches!(HELD.get(), Held::Section { .. }));
            self.gate.leave();
        }
    }
}

/// A section set aside: it goes on when this is dropped.
#[derive(Debug)]
#[must_use = "the section goes on when this is dropped"]
pub struct Aside {
    gate: &'static Gate,
    /// The patience of the section the thread was in, if it was in one.
    resume: Option<Duration>,
    here: PhantomData<*const ()>,
}

impl Drop for Aside {
    fn drop(&mut self) {
        if let Some(patience) = self.resume {
            debug_assert_eq!(HELD.get(), Held::Nothing);
            self.gate.enter_section(patience);
        }
    }
}

/// The gate alone: until this is dropped no other thread is in a section.
#[derive(Debug)]
#[must_use = "the gate is free again when this is dropped"]
pub struct Configuring {
    gate: &'static Gate,
    took: bool,
    /// The thread was in a section with this patience, which goes on
    /// afterwards.
    resume: Option<Duration>,
    here: PhantomData<*const ()>,
}

impl Drop for Configuring {
    fn drop(&mut self) {
        if self.took {
            debug_assert_eq!(HELD.get(), Held::Alone);
            self.gate.leave();
            if let Some(patience) = self.resume {
                self.gate.enter_section(patience);
            }
        }
    }
}

/// Starts a section for this thread: it works on the device until the
/// result is dropped. Waits while another thread configures a surface,
/// and then up to `patience` for the turn; after that it goes ahead
/// beside the thread that has it.
pub fn working(patience: Duration) -> Working {
    GATE.working(patience)
}

/// Sets this thread's section aside for a wait that is not for the
/// device (a surface's next picture, which comes with the display): the
/// other thread has its turn meanwhile. The section goes on, as it was
/// started, when the result is dropped. Outside a section this does
/// nothing.
pub fn aside() -> Aside {
    GATE.aside()
}

/// Takes the gate alone to configure a surface, waiting up to `patience`
/// for the other threads to end their sections; `None` if they did not,
/// and the configure is better tried later. A section of the calling
/// thread's own is set aside meanwhile.
pub fn configuring(patience: Duration) -> Option<Configuring> {
    GATE.configuring(patience)
}

/// How long this thread has waited at the gate, in all, since it
/// started. A frame's share is the difference of two readings.
pub fn waited() -> Duration {
    WAITED.get()
}

/// The editor's thread. Its surfaces are configured and its frames
/// painted inside eframe, in the course of one call of an event handler:
/// first a configure, if the event asks for one, then the app's frame,
/// then the painting, which uploads, waits for the display, draws and
/// presents. So the app says where in that course it is, and the gate is
/// held across the calls.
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
    /// the end of the app's frame, a section starts with `patience` for
    /// the turn: eframe uploads the frame next, until [`waits`].
    pub fn frame(patience: Duration) -> ThenPaints {
        GATE.leave();
        ThenPaints(patience, PhantomData)
    }

    /// See [`frame`]. Tied to its thread.
    #[derive(Debug)]
    #[must_use = "the painting's section starts when this is dropped"]
    pub struct ThenPaints(Duration, PhantomData<*const ()>);

    impl Drop for ThenPaints {
        fn drop(&mut self) {
            draws(self.0);
        }
    }

    /// eframe has uploaded the frame and waits for its display next: the
    /// section is over. A gate held alone stays held.
    pub fn waits() {
        if matches!(HELD.get(), Held::Section { .. }) {
            GATE.leave();
        }
    }

    /// eframe draws and presents next: a section, with `patience` for
    /// the turn, until [`done`].
    pub fn draws(patience: Duration) {
        if HELD.get() == Held::Nothing {
            GATE.enter_section(patience);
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

    use super::*;

    const LONG: Duration = Duration::from_secs(20);
    const SHORT: Duration = Duration::from_millis(30);

    /// A gate of the test's own: the tests run side by side.
    fn gate() -> &'static Gate {
        Box::leak(Box::new(Gate::new()))
    }

    /// Whether this thread is in a section, and has the turn in it.
    fn turn() -> Option<bool> {
        match HELD.get() {
            Held::Section { turn, .. } => Some(turn),
            Held::Nothing | Held::Alone => None,
        }
    }

    #[test]
    fn a_configure_waits_for_the_sections_and_holds_new_ones_back() {
        let gate = gate();
        let section = gate.working(LONG);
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
        // And while it configures, a new section waits, whatever its
        // patience for the turn.
        let asked = Instant::now();
        let waiter = std::thread::spawn(move || {
            let _section = gate.working(Duration::ZERO);
            (asked.elapsed(), turn())
        });
        std::thread::sleep(SHORT);
        assert!(!waiter.is_finished());
        release.send(()).unwrap();
        let (waited, turn) = waiter.join().unwrap();
        assert!(waited >= SHORT);
        assert_eq!(turn, Some(true));
        other.join().unwrap();
    }

    #[test]
    fn a_configure_gives_up_after_its_patience() {
        let gate = gate();
        let section = gate.working(LONG);
        let other = std::thread::spawn(move || gate.configuring(SHORT).is_none());
        assert!(other.join().unwrap(), "the section never ended");
        // Nothing is left of the attempt: a configure goes through once
        // the section is over, and sections start.
        drop(section);
        assert!(gate.configuring(SHORT).is_some());
        assert!(
            std::thread::spawn(move || drop(gate.working(LONG)))
                .join()
                .is_ok()
        );
    }

    /// While a thread waits to configure no section starts; when it gives
    /// up, the sections that waited for it do.
    #[test]
    fn a_section_that_waited_for_a_configure_starts_when_it_gives_up() {
        let gate = gate();
        let section = gate.working(LONG);
        let patience = SHORT * 4;
        let configure = std::thread::spawn(move || gate.configuring(patience).is_none());
        // Let it start waiting, then ask for a section beside it. No times
        // are compared: on a busy computer a sleep can outlast the patience.
        while gate.lock().waiting == 0 && !configure.is_finished() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let (started, has_started) = mpsc::channel();
        let other = std::thread::spawn(move || {
            let _section = gate.working(Duration::ZERO);
            started.send(gate.lock().waiting).unwrap();
        });
        let configures = has_started
            .recv_timeout(LONG)
            .expect("the section never started");
        assert_eq!(configures, 0, "it started beside a waiting configure");
        assert!(configure.join().unwrap(), "the first section never ended");
        other.join().unwrap();
        drop(section);
    }

    #[test]
    fn a_section_waits_for_the_turn() {
        let gate = gate();
        let section = gate.working(LONG);
        assert_eq!(turn(), Some(true));
        let (asks, is_asking) = mpsc::channel();
        let other = std::thread::spawn(move || {
            let before = waited();
            asks.send(()).unwrap();
            let _section = gate.working(LONG);
            (turn(), waited() - before)
        });
        is_asking.recv().unwrap();
        std::thread::sleep(SHORT);
        assert!(!other.is_finished(), "the turn is taken");
        drop(section);
        let (turn, waited) = other.join().unwrap();
        assert_eq!(turn, Some(true));
        assert!(waited > Duration::ZERO, "the wait is counted");
    }

    /// After its patience a thread works beside the one that has the
    /// turn, and does not give that thread's turn away when it is done.
    #[test]
    fn a_section_goes_ahead_without_the_turn_after_its_patience() {
        let gate = gate();
        let section = gate.working(LONG);
        let beside = || {
            std::thread::spawn(move || {
                let asked = Instant::now();
                let _section = gate.working(SHORT);
                (turn(), asked.elapsed())
            })
            .join()
            .unwrap()
        };
        let (turn, took) = beside();
        assert_eq!(turn, Some(false));
        assert!(took >= SHORT, "it waited its patience first: {took:?}");
        assert_eq!(beside().0, Some(false), "the turn is still taken");
        drop(section);
        assert_eq!(beside().0, Some(true));
    }

    /// The show waits for its display in the middle of its frame.
    #[test]
    fn a_section_set_aside_gives_the_turn_and_takes_it_again() {
        let gate = gate();
        let elsewhere = move || {
            std::thread::spawn(move || {
                let _section = gate.working(Duration::ZERO);
                turn()
            })
            .join()
            .unwrap()
        };
        let alone_elsewhere =
            move || std::thread::spawn(move || gate.configuring(SHORT).is_some()).join();
        // Outside a section there is nothing to set aside.
        drop(gate.aside());
        assert_eq!(HELD.get(), Held::Nothing);
        let section = gate.working(LONG);
        assert_eq!(elsewhere(), Some(false));
        {
            let _aside = gate.aside();
            assert_eq!(HELD.get(), Held::Nothing);
            assert_eq!(elsewhere(), Some(true));
            assert!(alone_elsewhere().unwrap(), "a configure need not wait");
        }
        assert_eq!(turn(), Some(true));
        assert_eq!(elsewhere(), Some(false));
        drop(section);
        assert_eq!(HELD.get(), Held::Nothing);
    }

    /// The show configures its windows' surfaces in the middle of its
    /// frame, which is a section.
    #[test]
    fn a_thread_in_a_section_configures_and_is_in_its_section_again() {
        let gate = gate();
        let alone_elsewhere =
            move || std::thread::spawn(move || gate.configuring(SHORT).is_some()).join();
        let section = gate.working(LONG);
        {
            let _inner = gate.working(LONG);
        }
        assert_eq!(turn(), Some(true), "the inner one ended nothing");
        {
            let _alone = gate.configuring(SHORT).expect("no other thread holds it");
            assert_eq!(HELD.get(), Held::Alone);
            let _again = gate.configuring(SHORT).expect("it is this thread's");
            let _section = gate.working(LONG);
            let _aside = gate.aside();
            assert_eq!(HELD.get(), Held::Alone);
        }
        assert_eq!(turn(), Some(true));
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
            let _section = gate.working(LONG);
            entered.send(()).unwrap();
            released.recv().unwrap();
        });
        is_in.recv().unwrap();
        let section = gate.working(SHORT);
        assert_eq!(turn(), Some(false), "beside the other thread");
        assert!(gate.configuring(SHORT).is_none());
        assert_eq!(turn(), Some(false));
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
        let elsewhere = || {
            let asked = Instant::now();
            std::thread::spawn(move || {
                let _section = working(Duration::ZERO);
                (turn(), asked.elapsed())
            })
        };
        // A resize: alone while eframe configures.
        editor::configures(SHORT);
        assert_eq!(HELD.get(), Held::Alone);
        let waiter = elsewhere();
        std::thread::sleep(SHORT);
        assert!(!waiter.is_finished(), "the show waits for the configure");
        // The app's frame: free.
        let frame = editor::frame(LONG);
        assert_eq!(HELD.get(), Held::Nothing);
        assert!(waiter.join().unwrap().1 >= SHORT);
        assert!(alone_elsewhere().unwrap());
        // eframe uploads the frame: a section, with the turn.
        drop(frame);
        assert_eq!(turn(), Some(true));
        assert!(!alone_elsewhere().unwrap());
        assert_eq!(elsewhere().join().unwrap().0, Some(false));
        // It waits for the display: the show has its turn.
        editor::waits();
        assert_eq!(HELD.get(), Held::Nothing);
        assert_eq!(elsewhere().join().unwrap().0, Some(true));
        // It draws and presents: a section again.
        editor::draws(LONG);
        assert_eq!(turn(), Some(true));
        // The handler returned.
        editor::done();
        assert_eq!(HELD.get(), Held::Nothing);
        assert!(alone_elsewhere().unwrap());
        // A frame that is not painted, an event with a configure and no
        // frame, and a wait while the gate is held alone.
        drop(editor::frame(LONG));
        assert_eq!(turn(), Some(true));
        editor::done();
        editor::configures(SHORT);
        editor::waits();
        assert_eq!(HELD.get(), Held::Alone);
        editor::draws(LONG);
        assert_eq!(HELD.get(), Held::Alone);
        editor::done();
        assert_eq!(HELD.get(), Held::Nothing);
        editor::done();
    }
}
