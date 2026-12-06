//! Keeping a device or network endpoint open (show reliability).
//!
//! Every live endpoint opens on its own thread. When opening fails, or the
//! device goes away later, that thread shows the reason in an
//! [`ErrorSlot`], waits ([`Backoff`]: 1 s rising to 5 s) and tries again,
//! until it works or its handle is dropped. The cook only reads the slot,
//! which never blocks on the device and does not allocate while there is
//! no error (CLAUDE.md rules 1 and 2).

use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Looks up `host` (a name or an address). A name blocks on the system
/// resolver, so only I/O threads call this.
pub fn resolve(host: &str, port: u16) -> io::Result<SocketAddr> {
    (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("cannot resolve {host}")))
}

/// Waits between attempts to open: doubling from `first` up to `max`.
#[derive(Debug, Clone)]
pub struct Backoff {
    first: Duration,
    max: Duration,
    next: Duration,
}

impl Default for Backoff {
    /// 1 s, 2 s, 4 s, then every 5 s.
    fn default() -> Self {
        Self::new(Duration::from_secs(1), Duration::from_secs(5))
    }
}

impl Backoff {
    pub fn new(first: Duration, max: Duration) -> Self {
        Self {
            first,
            max: max.max(first),
            next: first,
        }
    }

    /// The wait before the next attempt; the one after is twice as long.
    pub fn delay(&mut self) -> Duration {
        let d = self.next;
        self.next = (d * 2).min(self.max);
        d
    }

    /// Back to the first wait (after a successful open).
    pub fn reset(&mut self) {
        self.next = self.first;
    }
}

/// Why an endpoint is not working, shown as the node's error; cleared when
/// it works again.
#[derive(Debug)]
pub(crate) struct ErrorSlot {
    what: &'static str,
    error: Mutex<Option<String>>,
}

impl ErrorSlot {
    pub(crate) fn new(what: &'static str) -> Self {
        Self {
            what,
            error: Mutex::new(None),
        }
    }

    /// Sets the error, logging it when it changes (not on every retry).
    pub(crate) fn set(&self, e: impl Into<String>) {
        let e = e.into();
        if let Ok(mut slot) = self.error.lock() {
            if slot.as_deref() != Some(e.as_str()) {
                log::warn!("{}: {e}", self.what);
            }
            *slot = Some(e);
        }
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut slot) = self.error.lock()
            && slot.take().is_some()
        {
            log::info!("{}: working again", self.what);
        }
    }

    /// The current error. Allocates only when there is one.
    pub(crate) fn get(&self) -> Option<String> {
        self.error.lock().ok().and_then(|e| e.clone())
    }
}

/// Stop and fault flags for a device thread: the handle stops it, a stream
/// error callback reports a fault, and either wakes it at once.
#[derive(Debug, Default)]
pub(crate) struct Signal {
    state: Mutex<SignalState>,
    cv: Condvar,
}

#[derive(Debug, Default)]
struct SignalState {
    stop: bool,
    fault: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wake {
    Stop,
    Fault(String),
    Timeout,
}

impl Signal {
    pub(crate) fn stop(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.stop = true;
        }
        self.cv.notify_all();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.state.lock().map_or(true, |s| s.stop)
    }

    /// Reports that the open device failed (keeps the first report). The
    /// lock is only ever held for a moment, so a driver thread may call this.
    pub(crate) fn fault(&self, e: String) {
        if let Ok(mut s) = self.state.lock() {
            s.fault.get_or_insert(e);
        }
        self.cv.notify_all();
    }

    fn clear_fault(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.fault = None;
        }
    }

    /// Waits up to `timeout` for a stop or a fault.
    pub(crate) fn wait(&self, timeout: Duration) -> Wake {
        let Ok(s) = self.state.lock() else {
            return Wake::Stop;
        };
        let Ok((mut s, _)) = self
            .cv
            .wait_timeout_while(s, timeout, |s| !s.stop && s.fault.is_none())
        else {
            return Wake::Stop;
        };
        if s.stop {
            Wake::Stop
        } else if let Some(e) = s.fault.take() {
            Wake::Fault(e)
        } else {
            Wake::Timeout
        }
    }

    /// Sleeps for `d`, waking early only to stop. True when stopped.
    pub(crate) fn sleep(&self, d: Duration) -> bool {
        let Ok(s) = self.state.lock() else {
            return true;
        };
        self.cv
            .wait_timeout_while(s, d, |s| !s.stop)
            .map_or(true, |(s, _)| s.stop)
    }
}

/// A device thread's loop. Opens the device with `open`, retrying after
/// [`Backoff`] waits, with the reason in `error` meanwhile. Keeps it while
/// no fault is reported to `signal` and `check` (called every `poll`)
/// passes; then drops it, shows why, and opens it again. Returns when
/// `signal` is stopped.
pub(crate) fn keep_open<D>(
    signal: &Arc<Signal>,
    error: &ErrorSlot,
    mut backoff: Backoff,
    poll: Duration,
    mut open: impl FnMut(&Arc<Signal>) -> Result<D, String>,
    mut check: impl FnMut(&D) -> Result<(), String>,
) {
    loop {
        if signal.is_stopped() {
            return;
        }
        // Reports about a device already dropped are stale.
        signal.clear_fault();
        match open(signal) {
            Ok(device) => {
                backoff.reset();
                error.clear();
                let reason = loop {
                    match signal.wait(poll) {
                        Wake::Stop => return,
                        Wake::Fault(e) => break e,
                        Wake::Timeout => {
                            if let Err(e) = check(&device) {
                                break e;
                            }
                        }
                    }
                };
                drop(device);
                error.set(reason);
            }
            Err(e) => error.set(e),
        }
        if signal.sleep(backoff.delay()) {
            return;
        }
    }
}

/// Flags an outbox shares with its network thread.
#[derive(Debug, Default)]
pub(crate) struct Lifecycle {
    /// The handle was dropped.
    pub(crate) stop: bool,
    /// The thread is inside `attempt` (a name lookup cannot be interrupted).
    pub(crate) busy: bool,
}

/// For a network sender's thread: calls `attempt` (resolve and bind) until
/// it succeeds, waiting with `backoff` between failures, with the reason in
/// `error` meanwhile. Waits on the outbox's condition variable, so dropping
/// the handle ends a wait at once. `None` once stopped.
pub(crate) fn connect<T, C>(
    shared: &(Mutex<T>, Condvar),
    life: impl Fn(&mut T) -> &mut Lifecycle,
    error: &ErrorSlot,
    mut backoff: Backoff,
    mut attempt: impl FnMut() -> io::Result<C>,
) -> Option<C> {
    let (lock, cv) = shared;
    loop {
        {
            let mut g = lock.lock().ok()?;
            let l = life(&mut g);
            if l.stop {
                return None;
            }
            l.busy = true;
        }
        let result = attempt();
        let mut g = lock.lock().ok()?;
        let l = life(&mut g);
        l.busy = false;
        if l.stop {
            return None;
        }
        match result {
            Ok(c) => {
                error.clear();
                return Some(c);
            }
            Err(e) => error.set(e.to_string()),
        }
        let (mut g, _) = cv
            .wait_timeout_while(g, backoff.delay(), |t| !life(t).stop)
            .ok()?;
        if life(&mut g).stop {
            return None;
        }
    }
}

/// For a network sender's `Drop`: stops the thread and joins it, unless it
/// is inside a name lookup, which cannot be interrupted; then it is left to
/// finish on its own (it holds no socket and exits as soon as the lookup
/// returns), so dropping never waits on the network.
pub(crate) fn stop_worker<T>(
    shared: &(Mutex<T>, Condvar),
    life: impl Fn(&mut T) -> &mut Lifecycle,
    thread: Option<JoinHandle<()>>,
) {
    let (lock, cv) = shared;
    let busy = match lock.lock() {
        Ok(mut g) => {
            let l = life(&mut g);
            l.stop = true;
            l.busy
        }
        Err(_) => true,
    };
    cv.notify_all();
    if let Some(t) = thread
        && !busy
    {
        let _ = t.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread::ThreadId;
    use std::time::Instant;

    fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    #[test]
    fn backoff_doubles_to_its_cap_and_resets() {
        let mut b = Backoff::default();
        let secs: Vec<u64> = (0..5).map(|_| b.delay().as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 5, 5]);
        b.reset();
        assert_eq!(b.delay(), Duration::from_secs(1));
    }

    #[test]
    fn error_slot_sets_and_clears() {
        let e = ErrorSlot::new("test");
        assert_eq!(e.get(), None);
        e.set("gone");
        assert_eq!(e.get().as_deref(), Some("gone"));
        e.clear();
        assert_eq!(e.get(), None);
    }

    /// Opening fails twice, then works; a fault and then a failed check
    /// each drop the device and reopen it. The error shows meanwhile and
    /// clears, and only the device thread ever calls the opener.
    #[test]
    fn keep_open_retries_reopens_and_clears_the_error() {
        let signal = Arc::new(Signal::default());
        let error = Arc::new(ErrorSlot::new("test"));
        let opens = Arc::new(AtomicUsize::new(0));
        let healthy = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let callers: Arc<Mutex<Vec<ThreadId>>> = Arc::default();
        let thread = {
            let (signal, error, opens, healthy, callers) = (
                signal.clone(),
                error.clone(),
                opens.clone(),
                healthy.clone(),
                callers.clone(),
            );
            std::thread::spawn(move || {
                keep_open(
                    &signal,
                    &error,
                    Backoff::new(Duration::from_millis(20), Duration::from_millis(50)),
                    Duration::from_millis(10),
                    |_| {
                        callers.lock().unwrap().push(std::thread::current().id());
                        match opens.fetch_add(1, Ordering::SeqCst) {
                            0 | 1 => Err("device not connected".to_owned()),
                            _ => Ok(()),
                        }
                    },
                    |_| {
                        if healthy.load(Ordering::SeqCst) {
                            Ok(())
                        } else {
                            Err("port gone".to_owned())
                        }
                    },
                );
            })
        };
        assert!(wait_for(|| error.get().is_some()), "the failure shows");
        assert_eq!(error.get().as_deref(), Some("device not connected"));
        assert!(wait_for(
            || opens.load(Ordering::SeqCst) == 3 && error.get().is_none()
        ));

        // A stream error reported by the driver.
        signal.fault("stream died".into());
        assert!(wait_for(|| error.get().as_deref() == Some("stream died")));
        assert!(wait_for(
            || opens.load(Ordering::SeqCst) == 4 && error.get().is_none()
        ));

        // The periodic check finds the port gone.
        healthy.store(false, Ordering::SeqCst);
        assert!(wait_for(|| error.get().as_deref() == Some("port gone")));
        healthy.store(true, Ordering::SeqCst);
        assert!(wait_for(
            || opens.load(Ordering::SeqCst) >= 5 && error.get().is_none()
        ));

        let start = Instant::now();
        signal.stop();
        thread.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1), "stops promptly");
        let me = std::thread::current().id();
        assert!(callers.lock().unwrap().iter().all(|id| *id != me));
    }

    #[test]
    fn signal_wakes_for_stop_and_fault() {
        let s = Signal::default();
        assert_eq!(s.wait(Duration::from_millis(1)), Wake::Timeout);
        s.fault("a".into());
        s.fault("b".into());
        assert_eq!(s.wait(Duration::from_secs(5)), Wake::Fault("a".into()));
        s.stop();
        assert!(s.sleep(Duration::from_secs(5)));
        assert_eq!(s.wait(Duration::from_secs(5)), Wake::Stop);
    }
}
