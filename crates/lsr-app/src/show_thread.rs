//! The show on a thread of its own (PRD A78,
//! `docs/design/engine-thread.md`): it keeps its frames coming whatever
//! the editor's thread is doing (a menu held open, a file dialog, a long
//! redraw).
//!
//! The editor holds a [`Remote`]. Commands and events cross on channels;
//! the commands of one editor frame cross together, so the show never
//! runs a frame with half of them (a project's network without its
//! timeline, say).
//! The report crosses by swapping buffers: the show fills its own, swaps
//! it with the one in the middle after each frame, and the editor swaps
//! the middle one with the one it reads when it wants the news. Neither
//! side waits for the other for longer than a swap, and nothing is
//! allocated to pass a report: each of the three buffers is refilled in
//! place when its turn comes.
//!
//! The show's frames are paced by the first output window's display
//! (`present.rs`), or without one by a timer at the main display's rate
//! ([`Show::period`]), and then by the GPU when that is slower
//! ([`Show::behind`]). A show with nothing to do
//! ([`Show::animating`]) sleeps until it is woken: by a command, by an
//! editor frame (the pointer and keys it publishes are input), by a
//! control that arrives ([`Remote::waker`]), or after [`IDLE`] to look at
//! what nobody announces (a worker's result).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::show::{Command, Event, Show, ShowReport};

/// How long an idle show sleeps when nothing wakes it.
pub const IDLE: Duration = Duration::from_millis(250);

/// How long a show no window paces waits for a GPU that is behind
/// ([`Show::behind`]) before it makes its next frame all the same: its
/// signals and its clock must not stand still.
const BEHIND: Duration = Duration::from_secs(1);

/// The buffer in the middle.
#[derive(Default)]
struct Middle {
    report: ShowReport,
    /// The show put a report here that the editor has not taken.
    fresh: bool,
    /// The editor was woken for a report it has not taken yet: it need
    /// not be woken again.
    woken: bool,
}

/// A report is whole whenever the lock is free (it is only ever swapped
/// under it), so a holder that panicked left nothing half done.
fn lock(middle: &Mutex<Middle>) -> MutexGuard<'_, Middle> {
    middle
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The editor's end of a show that runs on its own thread.
pub struct Remote {
    /// `None` only while dropping.
    commands: Option<Sender<Vec<Command>>>,
    /// Commands not sent yet ([`Self::flush`]).
    outbox: Vec<Command>,
    /// How many frames the show has made: it moves while the show lives.
    beats: Arc<AtomicU64>,
    events: Receiver<Event>,
    middle: Arc<Mutex<Middle>>,
    /// The report the editor reads.
    front: ShowReport,
    thread: Option<JoinHandle<()>>,
}

impl Remote {
    /// Moves `show` to a thread of its own. Its frames are timed from
    /// `start`; `wake` is called (on that thread) when a report has
    /// something new for an editor that may be asleep. If the thread
    /// cannot be started the show comes back.
    pub fn start(
        show: Box<Show>,
        start: Instant,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, (Box<Show>, std::io::Error)> {
        let (commands, command_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let middle = Arc::new(Mutex::new(Middle::default()));
        let theirs = middle.clone();
        let beats = Arc::new(AtomicU64::new(0));
        let counter = beats.clone();
        // The show is handed over once the thread exists, so it is not
        // lost with a thread that never started.
        let (give, take) = mpsc::channel::<Box<Show>>();
        let spawned = std::thread::Builder::new()
            .name("show".into())
            .spawn(move || {
                if let Ok(show) = take.recv() {
                    // The show must not be late for its display, whatever
                    // else the computer runs.
                    lsr_interop::display::draws_for_a_display();
                    let link = Link {
                        commands: command_rx,
                        events: event_tx,
                        middle: theirs,
                        beats: counter,
                    };
                    run(*show, &link, start, &wake);
                }
            });
        match spawned {
            Ok(thread) => {
                let _ = give.send(show);
                Ok(Self {
                    commands: Some(commands),
                    outbox: Vec::new(),
                    beats,
                    events,
                    middle,
                    front: ShowReport::default(),
                    thread: Some(thread),
                })
            }
            Err(e) => Err((show, e)),
        }
    }

    /// Keeps `command` for the next [`Self::flush`].
    pub fn send(&mut self, command: Command) {
        self.outbox.push(command);
    }

    /// Sends the commands kept since the last call, together: the show
    /// carries all of them out at the start of one frame, which comes now
    /// if it was asleep. A show that stopped (see [`Self::stopped`])
    /// takes nothing.
    pub fn flush(&mut self) {
        if self.outbox.is_empty() {
            return;
        }
        if let Some(commands) = &self.commands {
            let _ = commands.send(std::mem::take(&mut self.outbox));
        }
        self.outbox.clear();
        self.wake();
    }

    /// How many frames the show has made.
    pub fn beats(&self) -> u64 {
        self.beats.load(Ordering::Relaxed)
    }

    /// Wakes a show that is asleep with nothing to do.
    pub fn wake(&self) {
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    /// The show's thread, for others to wake it with
    /// [`std::thread::Thread::unpark`] when input arrives.
    pub fn waker(&self) -> Option<std::thread::Thread> {
        self.thread.as_ref().map(|t| t.thread().clone())
    }

    /// Takes the show's newest report; whether it made one since the last
    /// call.
    pub fn refresh(&mut self) -> bool {
        let mut middle = lock(&self.middle);
        let fresh = middle.fresh;
        if fresh {
            std::mem::swap(&mut middle.report, &mut self.front);
            middle.fresh = false;
            middle.woken = false;
        }
        fresh
    }

    /// The report taken last.
    pub fn report(&self) -> &ShowReport {
        &self.front
    }

    /// What happened in the show since the last call, oldest first.
    pub fn take_events(&mut self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }

    /// The show's thread ended on its own (a panic in a cook): nothing
    /// runs any more, though the document can still be saved.
    pub fn stopped(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for Remote {
    /// Ends the show: its thread sees the channel close at its next frame
    /// and drops the engine there.
    fn drop(&mut self) {
        self.commands = None;
        // An idle show is asleep: woken, it sees the closed channel now.
        self.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The show thread's end.
struct Link {
    commands: Receiver<Vec<Command>>,
    events: Sender<Event>,
    middle: Arc<Mutex<Middle>>,
    beats: Arc<AtomicU64>,
}

/// The show's thread: frames at the show's pace while it has something to
/// do, until the editor is gone.
fn run(mut show: Show, link: &Link, start: Instant, wake: &dyn Fn()) {
    let (commands, events, middle) = (&link.commands, &link.events, &*link.middle);
    let mut next = Instant::now();
    // The counts of the last report (commands carried out, nodes cooked).
    let mut last = (0, 0);
    loop {
        loop {
            match commands.try_recv() {
                Ok(batch) => batch.into_iter().for_each(|c| show.send(c)),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let began = Instant::now();
        show.frame(start.elapsed().as_secs_f64());
        link.beats.fetch_add(1, Ordering::Relaxed);
        // News is what an editor that is asleep must wake for: it asked for
        // something and it is done, something cooked, or an event. While
        // the editor draws anyway it takes each report as it comes.
        let mut news = false;
        for event in show.take_events() {
            news = true;
            if events.send(event).is_err() {
                return;
            }
        }
        let report = show.report();
        let counts = (report.commands, report.cooked);
        news |= counts != last;
        last = counts;
        let wake_now = {
            let mut middle = lock(middle);
            show.swap_report(&mut middle.report);
            middle.fresh = true;
            let wake_now = news && !middle.woken;
            middle.woken |= news;
            wake_now
        };
        if wake_now {
            wake();
        }
        let period = show.period();
        if show.paced() {
            // The first output window's display timed this frame. Should
            // a display ever take pictures without making the show wait,
            // frames still do not come faster than four to a period.
            if let Some(wait) = (began + period / 4).checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            next = Instant::now();
        } else if news || show.animating() {
            next += period;
            let now = Instant::now();
            match next.checked_duration_since(now) {
                Some(wait) => std::thread::sleep(wait),
                // A frame took longer than its period: the next starts
                // now, and the lost time is not made up with a burst.
                None => next = now,
            }
            let waits = Instant::now();
            while show.behind() && waits.elapsed() < BEHIND {
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            // Nothing to do. A wake that came during the frame is not
            // lost: the park returns at once.
            std::thread::park_timeout(IDLE);
            // Woken again and again (an editor that draws), frames still
            // come no faster than the period.
            if let Some(wait) = (began + period).checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
            next = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::UdpSocket;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use lsr_format::timeline::TimelineDoc;
    use serde_json::json;

    use super::*;
    use crate::show::TransportCommand;
    use crate::stage::tests::{deck, node, press, wire};

    /// The reason for the thread (A78): the editor's thread does nothing
    /// for two seconds (a menu held open, a file dialog), and the show
    /// keeps its rate. Frames are counted, an OSC Out sends to this
    /// computer, a timeline plays and a Stage one-shot returns on time.
    #[test]
    fn the_show_keeps_its_rate_while_the_editor_is_blocked() {
        let Some(e) = crate::project::tests::engine() else {
            return;
        };
        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = wakes.clone();
        let mut e = e.on_thread(Instant::now(), move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        // An LFO into an OSC Out: a message for every frame it changes.
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        let lfo = node(&mut e, "sig.lfo", "lfo", &[]);
        let out = node(&mut e, "sig.osc_out", "out", &[("port", json!(port))]);
        wire(&mut e, lfo, out, "in");
        // A deck whose clip 1 is a one-shot of two beats (one second).
        let (_, layer) = deck(&mut e);
        e.set_timeline(TimelineDoc::default(), true);
        e.transport(TransportCommand::Toggle);
        press(&mut e, layer, 1);
        let asked = Instant::now();
        while e.waiting() {
            assert!(asked.elapsed() < Duration::from_secs(20), "never done");
            std::thread::sleep(Duration::from_millis(2));
            e.run_frame(None, &[], 0.0);
        }
        assert_eq!(e.live_values().get(layer, "target"), Some(&json!(1)));
        assert!(e.stage_report().busy, "the one-shot is out");
        let (frame, at) = (e.frame(), e.timeline_report().transport.time());
        let woken = wakes.load(Ordering::SeqCst);
        assert!(woken > 0, "the editor was told of the news");

        // Messages are timed by a listener of their own; this thread, the
        // editor's, sleeps.
        let listener = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            // What was sent before now does not count.
            socket.set_nonblocking(true).unwrap();
            while socket.recv(&mut buf).is_ok() {}
            socket.set_nonblocking(false).unwrap();
            let (start, mut last) = (Instant::now(), Instant::now());
            let (mut count, mut gap) = (0u32, Duration::ZERO);
            while start.elapsed() < Duration::from_millis(1500) {
                if socket.recv(&mut buf).is_ok() {
                    count += 1;
                    gap = gap.max(last.elapsed());
                    last = Instant::now();
                }
            }
            (count, gap.max(last.elapsed()))
        });
        std::thread::sleep(Duration::from_secs(2));
        let (messages, gap) = listener.join().unwrap();

        e.run_frame(None, &[], 0.0);
        let frames = e.frame() - frame;
        let played = e.timeline_report().transport.time() - at;
        // Two seconds at 60 Hz are 120 frames; the bounds leave room for a
        // busy test machine or a software GPU (CI's shared macOS runner made
        // 44 and 57), none for a show that waited for the editor (which
        // makes no frame at all). The gap below is the sharper check.
        assert!((30..=130).contains(&frames), "{frames} frames");
        assert!(
            (1.8..=2.2).contains(&played),
            "the timeline played {played} s"
        );
        // About one a frame: at the floor above, 22 in 1.5 s.
        assert!(messages >= 20, "{messages} messages in 1.5 s");
        assert!(gap < Duration::from_millis(500), "a gap of {gap:?}");
        assert_eq!(
            e.live_values().get(layer, "target"),
            Some(&json!(0)),
            "the one-shot returned"
        );
        assert!(!e.stage_report().busy);
        // One wake for all those reports: the editor had not taken the
        // first, so it was not told again.
        assert_eq!(wakes.load(Ordering::SeqCst), woken + 1);
        assert!(!e.show_stopped());
    }

    /// A show with nothing to do sleeps, and an editor frame that has
    /// something to tell it wakes it: it does not wait out its sleep
    /// first. (Commands go at the editor's frame, `Session::run_frame`.)
    #[test]
    fn an_idle_show_sleeps_until_it_is_told_something() {
        let Some(e) = crate::project::tests::engine() else {
            return;
        };
        let mut e = e.on_thread(Instant::now(), || {});
        let settle = |e: &mut crate::session::Session| {
            let asked = Instant::now();
            while e.waiting() {
                assert!(asked.elapsed() < Duration::from_secs(20), "never done");
                std::thread::sleep(Duration::from_millis(1));
                e.run_frame(None, &[], 0.0);
            }
            asked.elapsed()
        };
        e.set_resolution(32, 32);
        settle(&mut e);
        // Left alone for a second it makes a few frames, not sixty.
        let frame = e.frame();
        std::thread::sleep(Duration::from_secs(1));
        e.run_frame(None, &[], 0.0);
        let frames = e.frame() - frame;
        assert!((2..=12).contains(&frames), "{frames} frames while idle");
        assert!(e.show_alive(), "an idle show still beats");
        // Told something in the middle of a sleep, it does it at once. The
        // best of three: a busy test machine can be late for one, while a
        // show nobody wakes sleeps on for most of `IDLE` each time.
        let took = [48, 64, 80].map(|size| {
            std::thread::sleep(IDLE / 5);
            e.set_resolution(size, size);
            settle(&mut e)
        });
        assert!(
            took.iter().any(|t| *t < IDLE / 3),
            "done after {took:?}, three times"
        );
    }
}
