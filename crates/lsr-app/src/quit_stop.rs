//! Stopping billed cloud pods when the window is closed (audit F9).
//!
//! A Runpod pod this process brought up bills by the hour until it is
//! stopped. When the window is asked to close while such pods run, the
//! close is put off: each pod is stopped on its own worker thread (one
//! network request each, never on the UI thread) while a dialog lists them
//! with their state in words. When every pod is stopped the app quits. If a
//! stop fails, or [`DEADLINE`] passes first, the dialog says which pods may
//! still be running and billed, with **Retry** and **Quit anyway**. A stop
//! that answers late still counts: once all are stopped, the app quits.
//!
//! Kiosk and smoke runs show no dialog: they try within the deadline, log
//! what happened and quit.
//!
//! The deadline is 20 s: a stop is one short request (a second or two),
//! and 20 s also covers the egress agent's 20 s connect timeout, so an
//! unreachable API is reported at about the time a person would give up
//! waiting, rather than holding the window open for a minute.
//!
//! If the window goes away without a close request (the system ending the
//! app), `on_exit` calls [`QuitStop::last_attempt`]: the stops run on
//! workers and the exit waits for them at most [`EXIT_WAIT`].

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// How long the window stays open for the stops before it says which
/// pods may still be billed.
pub const DEADLINE: Duration = Duration::from_secs(20);
/// How long an exit without a close request waits for its last attempt.
pub const EXIT_WAIT: Duration = Duration::from_secs(3);

/// Stops cloud pods. The app's is [`Runpod`]; tests use a fake.
pub trait Stopper: Send + Sync + 'static {
    /// The pods still running, as (id, what to call it): a short lock, no
    /// network.
    fn running(&self) -> Vec<(String, String)>;
    /// Stops one pod: blocking, called on a worker thread.
    fn stop(&self, id: &str) -> Result<(), String>;
}

/// The pods brought up by `lsr_ai::cloud::runpod` in this process.
#[derive(Debug, Default)]
pub struct Runpod;

impl Stopper for Runpod {
    fn running(&self) -> Vec<(String, String)> {
        lsr_ai::cloud::runpod::running_pods()
            .into_iter()
            .map(|p| {
                let label = format!("Runpod pod {} ({})", p.pod_id, p.host);
                (p.pod_id, label)
            })
            .collect()
    }

    fn stop(&self, id: &str) -> Result<(), String> {
        lsr_ai::cloud::runpod::stop_pod(lsr_ai::supervisor::Supervisor::global(), id)
            .map_err(|e| e.to_string())
    }
}

/// One pod's state, as the dialog says it.
#[derive(Debug, Clone, PartialEq)]
pub enum PodState {
    Stopping,
    Stopped,
    /// Why it may still be running.
    Failed(String),
}

#[derive(Debug, Clone)]
struct Pod {
    id: String,
    label: String,
    state: PodState,
    /// A worker is stopping it now (its answer has not come back).
    in_flight: bool,
}

/// Where the flow is.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// No close was put off.
    Idle,
    /// Stops are running; the window closes when they are done.
    Stopping { until: Instant },
    /// A stop failed or the deadline passed: the user chooses.
    Failed,
    /// All stopped, or the user chose Quit anyway: let the window close.
    Done,
}

/// The flow, without threads: what to stop, what came back, when to give
/// up. [`QuitStop`] runs it with workers.
#[derive(Debug, Clone)]
pub struct Flow {
    phase: Phase,
    pods: Vec<Pod>,
}

impl Default for Flow {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            pods: Vec::new(),
        }
    }
}

impl Flow {
    #[cfg(test)]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The pods and their states, for the dialog and the log.
    pub fn pods(&self) -> impl Iterator<Item = (&str, &PodState)> {
        self.pods.iter().map(|p| (p.label.as_str(), &p.state))
    }

    /// A close was asked for with `running` pods. Returns the ids to stop
    /// now; the close must be put off while [`Self::holds_close`].
    pub fn close_requested(&mut self, running: Vec<(String, String)>, now: Instant) -> Vec<String> {
        if self.phase != Phase::Idle || running.is_empty() {
            return Vec::new();
        }
        self.pods = running
            .into_iter()
            .map(|(id, label)| Pod {
                id,
                label,
                state: PodState::Stopping,
                in_flight: true,
            })
            .collect();
        self.phase = Phase::Stopping {
            until: now + DEADLINE,
        };
        self.pods.iter().map(|p| p.id.clone()).collect()
    }

    /// Whether a close request must be cancelled now.
    pub fn holds_close(&self) -> bool {
        matches!(self.phase, Phase::Stopping { .. } | Phase::Failed)
    }

    /// A worker's answer for `id`.
    pub fn answered(&mut self, id: &str, result: Result<(), String>) {
        if let Some(p) = self.pods.iter_mut().find(|p| p.id == id) {
            p.in_flight = false;
            p.state = match result {
                Ok(()) => PodState::Stopped,
                Err(e) => PodState::Failed(e),
            };
        }
        self.settle(None);
    }

    /// The clock moved: past the deadline, pods still stopping are failed.
    pub fn tick(&mut self, now: Instant) {
        self.settle(Some(now));
    }

    fn settle(&mut self, now: Option<Instant>) {
        if matches!(self.phase, Phase::Idle | Phase::Done) {
            return;
        }
        if self.pods.iter().all(|p| p.state == PodState::Stopped) {
            self.phase = Phase::Done;
            return;
        }
        let late = matches!(
            (&self.phase, now),
            (Phase::Stopping { until }, Some(now)) if now >= *until
        );
        if late {
            let secs = DEADLINE.as_secs();
            for p in &mut self.pods {
                if p.state == PodState::Stopping {
                    p.state = PodState::Failed(format!("no answer within {secs} s"));
                }
            }
        }
        if self.pods.iter().all(|p| p.state != PodState::Stopping) {
            self.phase = Phase::Failed;
        }
    }

    /// Retry: the failed pods are tried again with a new deadline. Returns
    /// the ids to start workers for (a pod whose earlier stop has not
    /// answered is not asked twice).
    pub fn retry(&mut self, now: Instant) -> Vec<String> {
        if self.phase != Phase::Failed {
            return Vec::new();
        }
        let mut start = Vec::new();
        for p in &mut self.pods {
            if matches!(p.state, PodState::Failed(_)) {
                p.state = PodState::Stopping;
                if !p.in_flight {
                    p.in_flight = true;
                    start.push(p.id.clone());
                }
            }
        }
        self.phase = Phase::Stopping {
            until: now + DEADLINE,
        };
        start
    }

    /// Quit anyway: the window may close; the pods not stopped are logged.
    pub fn quit_anyway(&mut self) {
        self.phase = Phase::Done;
    }

    /// The pods that may still be running and billed.
    #[cfg(test)]
    pub fn not_stopped(&self) -> impl Iterator<Item = &str> {
        self.pods
            .iter()
            .filter(|p| p.state != PodState::Stopped)
            .map(|p| p.label.as_str())
    }
}

/// The flow with its workers, as the app uses it.
pub struct QuitStop {
    flow: Flow,
    stopper: Arc<dyn Stopper>,
    /// Workers' answers: (pod id, result).
    tx: Sender<(String, Result<(), String>)>,
    rx: Receiver<(String, Result<(), String>)>,
    /// No dialog (kiosk, smoke): log and quit.
    unattended: bool,
    /// The outcome was logged (once).
    logged: bool,
}

impl std::fmt::Debug for QuitStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuitStop")
            .field("flow", &self.flow)
            .finish_non_exhaustive()
    }
}

impl QuitStop {
    pub fn new(stopper: Arc<dyn Stopper>, unattended: bool) -> Self {
        let (tx, rx) = channel();
        Self {
            flow: Flow::default(),
            stopper,
            tx,
            rx,
            unattended,
            logged: false,
        }
    }

    #[cfg(test)]
    pub fn flow(&self) -> &Flow {
        &self.flow
    }

    fn spawn(&self, ids: Vec<String>) {
        for id in ids {
            let (stopper, tx) = (self.stopper.clone(), self.tx.clone());
            let spawned = std::thread::Builder::new()
                .name("lsr-pod-stop".into())
                .spawn({
                    let id = id.clone();
                    move || {
                        let r = stopper.stop(&id);
                        let _ = tx.send((id, r));
                    }
                });
            if let Err(e) = spawned {
                let _ = self
                    .tx
                    .send((id, Err(format!("could not start a worker: {e}"))));
            }
        }
    }

    /// Whether there are billed pods that a close would stop first.
    pub fn has_running(&self) -> bool {
        !self.stopper.running().is_empty()
    }

    /// A close was asked for. Returns whether to cancel it (pods are
    /// being stopped, or the user has not chosen yet).
    pub fn close_requested(&mut self, now: Instant) -> bool {
        if self.flow.phase == Phase::Idle {
            let running = self.stopper.running();
            let ids = self.flow.close_requested(running, now);
            self.spawn(ids);
        }
        self.flow.holds_close()
    }

    /// Takes the workers' answers and checks the deadline. Returns true
    /// once the window may close after a close it put off.
    pub fn poll(&mut self, now: Instant) -> bool {
        if self.flow.phase == Phase::Idle {
            return false;
        }
        while let Ok((id, r)) = self.rx.try_recv() {
            self.flow.answered(&id, r);
        }
        self.flow.tick(now);
        if self.unattended && self.flow.phase == Phase::Failed {
            self.flow.quit_anyway();
        }
        if self.flow.phase == Phase::Done {
            self.log();
            return true;
        }
        false
    }

    pub fn retry(&mut self, now: Instant) {
        let ids = self.flow.retry(now);
        self.spawn(ids);
    }

    pub fn quit_anyway(&mut self) {
        self.flow.quit_anyway();
    }

    fn log(&mut self) {
        if std::mem::replace(&mut self.logged, true) {
            return;
        }
        for (label, state) in self.flow.pods() {
            match state {
                PodState::Stopped => log::info!("stopped {label}"),
                PodState::Stopping => log::error!(
                    "{label} may still be running and billed (no answer yet); stop it in the Runpod console"
                ),
                PodState::Failed(why) => log::error!(
                    "{label} may still be running and billed ({why}); stop it in the Runpod console"
                ),
            }
        }
    }

    /// At exit (`on_exit`). After a close this flow handled, it only logs.
    /// If the window went away without a close request, pods still
    /// running get one last try on workers, waited for at most `wait`.
    pub fn last_attempt(&mut self, wait: Duration) {
        if self.flow.phase != Phase::Idle {
            self.log();
            return;
        }
        let started = Instant::now();
        let ids = self.flow.close_requested(self.stopper.running(), started);
        if ids.is_empty() {
            return;
        }
        self.spawn(ids);
        while self.flow.phase != Phase::Done && self.flow.phase != Phase::Failed {
            let left = wait.saturating_sub(started.elapsed());
            match self.rx.recv_timeout(left) {
                Ok((id, r)) => self.flow.answered(&id, r),
                Err(_) => break,
            }
        }
        self.log();
    }

    /// The dialog, while a close is put off (not in unattended runs).
    pub fn dialog(&mut self, ctx: &egui::Context, now: Instant) {
        if !self.flow.holds_close() {
            return;
        }
        // Keep polling the workers while the close is put off.
        ctx.request_repaint_after(Duration::from_millis(100));
        if self.unattended {
            return;
        }
        let failed = self.flow.phase == Phase::Failed;
        let left = match self.flow.phase {
            Phase::Stopping { until } => until.saturating_duration_since(now).as_secs(),
            _ => 0,
        };
        let mut retry = false;
        let mut quit = false;
        egui::Modal::new(egui::Id::unique("lsr_quit_stop_pods")).show(ctx, |ui| {
            ui.set_max_width(520.0);
            if failed {
                ui.heading("Cloud pods may still be running");
                ui.label(
                    "These pods could not be stopped. They may still be running and billing \
                     by the hour. Try again, or quit and stop them in the Runpod console.",
                );
            } else {
                ui.heading("Stopping cloud pods before quitting");
                ui.label(format!(
                    "Lasair quits when these are stopped (at most {left} s more)."
                ));
            }
            ui.add_space(6.0);
            for (label, state) in self.flow.pods() {
                ui.horizontal_wrapped(|ui| match state {
                    PodState::Stopping => {
                        ui.spinner();
                        ui.label(format!("{label}: stopping…"));
                    }
                    PodState::Stopped => {
                        ui.label(format!("{label}: stopped"));
                    }
                    PodState::Failed(why) => {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            format!("! {label}: may still be running and billed ({why})"),
                        );
                    }
                });
            }
            if failed {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    retry = ui.button("Retry").clicked();
                    quit = ui
                        .button("Quit anyway")
                        .on_hover_text("Quit now; the pods above may keep billing")
                        .clicked();
                });
            }
        });
        if retry {
            self.retry(now);
        }
        if quit {
            self.quit_anyway();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn pods(ids: &[&str]) -> Vec<(String, String)> {
        ids.iter()
            .map(|i| ((*i).to_owned(), format!("pod {i}")))
            .collect()
    }

    #[test]
    fn all_stopped_lets_the_window_close() {
        let t0 = Instant::now();
        let mut f = Flow::default();
        assert!(
            f.close_requested(Vec::new(), t0).is_empty(),
            "no pods: nothing held"
        );
        assert!(!f.holds_close());
        assert_eq!(f.close_requested(pods(&["a", "b"]), t0), ["a", "b"]);
        assert!(f.holds_close());
        assert!(
            f.close_requested(pods(&["a"]), t0).is_empty(),
            "started once"
        );
        f.answered("a", Ok(()));
        assert!(matches!(f.phase(), Phase::Stopping { .. }));
        f.answered("b", Ok(()));
        assert_eq!(f.phase(), &Phase::Done);
        assert!(!f.holds_close());
    }

    #[test]
    fn a_failure_or_the_deadline_asks_and_retry_tries_again() {
        let t0 = Instant::now();
        let mut f = Flow::default();
        f.close_requested(pods(&["a", "b", "c"]), t0);
        f.answered("a", Ok(()));
        f.answered("b", Err("HTTP 502".into()));
        f.tick(t0 + Duration::from_secs(5));
        assert!(
            matches!(f.phase(), Phase::Stopping { .. }),
            "c may still answer"
        );
        f.tick(t0 + DEADLINE);
        assert_eq!(f.phase(), &Phase::Failed);
        let states: Vec<_> = f.pods().map(|(_, s)| s.clone()).collect();
        assert_eq!(states[0], PodState::Stopped);
        assert_eq!(states[1], PodState::Failed("HTTP 502".into()));
        assert_eq!(states[2], PodState::Failed("no answer within 20 s".into()));
        assert_eq!(f.not_stopped().collect::<Vec<_>>(), ["pod b", "pod c"]);
        // Retry: b again; c's first stop has not answered, so not twice.
        let t1 = t0 + DEADLINE + Duration::from_secs(1);
        assert_eq!(f.retry(t1), ["b"]);
        assert!(matches!(f.phase(), Phase::Stopping { .. }));
        // The late answer still counts, and then all are stopped.
        f.answered("c", Ok(()));
        f.answered("b", Ok(()));
        assert_eq!(f.phase(), &Phase::Done);
    }

    #[test]
    fn quit_anyway_lets_the_window_close_with_pods_not_stopped() {
        let t0 = Instant::now();
        let mut f = Flow::default();
        f.close_requested(pods(&["a"]), t0);
        f.answered("a", Err("refused".into()));
        assert_eq!(f.phase(), &Phase::Failed, "all answered: no need to wait");
        assert!(f.holds_close());
        f.quit_anyway();
        assert!(!f.holds_close());
        assert_eq!(f.not_stopped().count(), 1);
    }

    /// A fake stopper: `fail` pods fail, the rest stop; every call is noted.
    struct Fake {
        running: Mutex<Vec<(String, String)>>,
        fail: Vec<String>,
        calls: Mutex<Vec<String>>,
    }

    impl Stopper for Fake {
        fn running(&self) -> Vec<(String, String)> {
            self.running.lock().unwrap().clone()
        }
        fn stop(&self, id: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push(id.to_owned());
            if self.fail.iter().any(|f| f == id) {
                return Err("HTTP 500".into());
            }
            self.running.lock().unwrap().retain(|(i, _)| i != id);
            Ok(())
        }
    }

    fn fake(running: &[&str], fail: &[&str]) -> Arc<Fake> {
        Arc::new(Fake {
            running: Mutex::new(pods(running)),
            fail: fail.iter().map(|s| (*s).to_owned()).collect(),
            calls: Mutex::default(),
        })
    }

    /// Polls until `done` or five seconds pass (the workers are threads).
    fn wait(q: &mut QuitStop, done: impl Fn(&QuitStop) -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if q.poll(Instant::now()) || done(q) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn workers_stop_the_pods_off_the_calling_thread() {
        let f = fake(&["p1", "p2"], &[]);
        let mut q = QuitStop::new(f.clone(), false);
        assert!(q.close_requested(Instant::now()), "the close is put off");
        assert!(wait(&mut q, |_| false), "the window may close");
        assert_eq!(q.flow().phase(), &Phase::Done);
        let mut calls = f.calls.lock().unwrap().clone();
        calls.sort();
        assert_eq!(calls, ["p1", "p2"]);
        assert!(
            !q.close_requested(Instant::now()),
            "the next close goes through"
        );
    }

    #[test]
    fn nothing_running_never_holds_the_close() {
        let mut q = QuitStop::new(fake(&[], &[]), false);
        assert!(!q.close_requested(Instant::now()));
        assert!(!q.poll(Instant::now()));
    }

    #[test]
    fn a_failed_stop_waits_for_the_user_unless_unattended() {
        let mut q = QuitStop::new(fake(&["ok", "bad"], &["bad"]), false);
        q.close_requested(Instant::now());
        assert!(wait(&mut q, |q| q.flow().phase() == &Phase::Failed));
        assert!(!q.poll(Instant::now()), "waits for Retry or Quit anyway");
        q.quit_anyway();
        assert!(q.poll(Instant::now()));
        // A kiosk or smoke run quits after logging.
        let mut q = QuitStop::new(fake(&["bad"], &["bad"]), true);
        q.close_requested(Instant::now());
        assert!(wait(&mut q, |_| false));
        assert_eq!(q.flow().not_stopped().count(), 1);
    }

    #[test]
    fn an_exit_without_a_close_request_tries_once_briefly() {
        let f = fake(&["p1"], &[]);
        let mut q = QuitStop::new(f.clone(), true);
        q.last_attempt(EXIT_WAIT);
        assert_eq!(f.calls.lock().unwrap().as_slice(), ["p1"]);
        assert!(f.running().is_empty());
        // After a handled close it does not try again.
        let f = fake(&["p1"], &["p1"]);
        let mut q = QuitStop::new(f.clone(), true);
        q.close_requested(Instant::now());
        assert!(wait(&mut q, |_| false));
        let before = f.calls.lock().unwrap().len();
        q.last_attempt(EXIT_WAIT);
        assert_eq!(f.calls.lock().unwrap().len(), before);
    }
}
