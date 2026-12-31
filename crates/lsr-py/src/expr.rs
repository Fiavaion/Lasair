//! Python parameter expressions (FR-P2, PRD A22): the Python tier.
//!
//! [`PyExprHost`] runs expressions outside the native subset on its own
//! thread. The cook thread hands over the frame's jobs and picks up
//! finished results without ever waiting: both sides use `try_lock` on
//! buffers that are swapped or reused, so nothing allocates on the cook
//! thread once warm. A result is used on the next frame (one frame late).
//! An offline render (FR-H1) waits for each frame's results instead
//! (`submit_wait`), so they are always exactly one frame late.
//!
//! Expressions are project code: one is evaluated only while its exact
//! content (node, parameter, source) is on the allow-list
//! ([`crate::allow`], `docs/python-ops.md`). The engine offers no other job
//! ([`PythonHost::allows`]), and the worker checks each job again before it
//! evaluates it.
//!
//! Expressions see the same names as the native tier (`time`, `frame`,
//! `me`, `op('name').par.x`, `op('name')['channel']`, `op('name')[row,
//! col]`, the `math` module's functions, `clamp` and `lerp`), plus the rest
//! of Python. A DAT cell is a float when its text is a number and the text
//! otherwise; it is data, never run as code.
//!
//! **Deadline.** One evaluation may take [`EVAL_TIMEOUT`]. A supervisor
//! thread raises a `TimeoutError` inside one that runs longer
//! (`PyThreadState_SetAsyncExc`, from a short-lived thread so the
//! supervisor never waits for the GIL, as for Script DATs). If it is still
//! running [`GRACE`] later (a blocking call such as `time.sleep`), the
//! worker is abandoned for a new one, which evaluates the batch again. An
//! expression that timed out reports the timeout on its parameter (which
//! keeps its stored value) and is tried again only after a back-off that
//! doubles from [`RETRY_FIRST`] to [`RETRY_MAX`] (reset when it succeeds
//! or its text changes), so one stuck expression cannot starve the others,
//! and never while a worker abandoned in that same expression is still
//! stuck, so at most one thread is stranded per expression text. A C call
//! that holds the GIL cannot be stopped in-process (see
//! `docs/python-ops.md`); the cook thread never waits either way.

use std::os::raw::{c_long, c_ulong};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use lsr_core::expr::{ExprValue, PyJob, PythonHost};
use lsr_core::graph::NodeId;
use pyo3::prelude::*;
use pyo3::types::PyModule;

/// Evaluates one job: compiles once per source, builds the namespace.
const HELPER: &std::ffi::CStr = cr#"
import threading as _threading
from math import *

class _Timeout(TimeoutError):
    """Raised inside an expression that ran past its deadline."""

def _ident():
    return _threading.get_ident()

def clamp(x, low, high):
    return max(low, min(high, x))

def lerp(a, b, t):
    return a + (b - a) * t

class _Par:
    __slots__ = ("_values",)

    def __init__(self, values):
        self._values = values

    def __getattr__(self, name):
        try:
            v = self._values[name]
        except KeyError:
            raise AttributeError(f"no number parameter '{name}'") from None
        return v[0] if len(v) == 1 else tuple(v)


def _cell_index(at):
    if isinstance(at, float) and at.is_integer():
        at = int(at)
    if not isinstance(at, int) or at < 0:
        raise IndexError("a row or column must be a whole number, 0 or more, or a name")
    return at


class _Op:
    def __init__(self, name, params, channels, table):
        self.name = name
        self.par = _Par(params)
        self._channels = channels
        self._table = table

    def __getitem__(self, key):
        if isinstance(key, tuple):
            return self._cell(*key)
        try:
            return self._channels[key]
        except KeyError:
            raise KeyError(f"op('{self.name}') has no channel '{key}'") from None

    def _cell(self, row, col):
        # As the native tier: a name is the row whose first cell is it, or
        # the column whose header (first-row cell) is it.
        t = self._table
        if t is None:
            raise TypeError(f"op('{self.name}'): not a DAT, so it has no cells")
        if isinstance(row, str):
            r = next((i for i, cells in enumerate(t) if cells and cells[0] == row), None)
        else:
            r = _cell_index(row)
        if isinstance(col, str):
            c = next((j for j, v in enumerate(t[0]) if v == col), None) if t else None
        else:
            c = _cell_index(col)
        if r is None or c is None or r >= len(t) or c >= len(t[r]):
            raise IndexError(f"op('{self.name}')[{row!r}, {col!r}]: no such cell")
        text = t[r][c]
        try:
            return float(text)
        except ValueError:
            return text


class _Me:
    def __init__(self, name):
        self.name = name
        digits = name[len(name.rstrip("0123456789")):]
        self.digits = int(digits) if digits else None


_base = {k: v for k, v in globals().items() if not k.startswith("_") or k == "__builtins__"}
_codes = {}


def evaluate(source, time, frame, me, refs):
    code = _codes.get(source)
    if code is None:
        code = compile(source, "<expression>", "eval")
        _codes[source] = code
    nodes = {}
    for name, exists, params, channels, table in refs:
        if exists:
            nodes[name] = _Op(name, dict(params), dict(channels), table)

    def op(name):
        try:
            return nodes[name]
        except KeyError:
            raise ValueError(f"op('{name}'): no such node") from None

    ns = dict(_base)
    ns.update(time=time, frame=int(frame), me=_Me(me), op=op)
    result = eval(code, ns)
    if isinstance(result, (tuple, list)):
        return tuple(float(v) for v in result)
    return float(result)
"#;

#[derive(Default)]
struct Inbox {
    jobs: Vec<PyJob>,
    fresh: bool,
    /// Batches offered so far; the worker reports the one it finished.
    batch: u64,
}

#[derive(Default)]
struct Shared {
    inbox: Mutex<Inbox>,
    wake: Condvar,
    results: Mutex<Vec<(u64, Result<ExprValue, String>)>>,
    stop: AtomicBool,
    /// The live worker ended (it panicked): offline stops waiting.
    dead: AtomicBool,
    /// The last batch whose results are in `results` (offline waits on it).
    finished: Mutex<u64>,
    done: Condvar,
    running: Mutex<Running>,
}

/// The evaluation the worker is in, for the supervisor.
struct Current {
    /// Tells this evaluation from the next one.
    seq: u64,
    /// The batch it belongs to.
    batch: u64,
    started: Instant,
    interrupted: bool,
    node: NodeId,
    param: Arc<str>,
    source: Arc<str>,
}

struct Running {
    /// Generation of the live worker; an older one has been abandoned.
    generation: u64,
    /// The live worker's Python thread ID and its `_Timeout` class.
    ident: Option<c_long>,
    timeout_exc: Option<Py<PyAny>>,
    current: Option<Current>,
    next_seq: u64,
    /// How long one evaluation may take.
    timeout: Duration,
    /// The first back-off after a timeout ([`RETRY_FIRST`]).
    retry_first: Duration,
    /// Expressions that ran past the deadline, one per parameter.
    timed_out: Vec<TimedOut>,
    /// Generations of abandoned workers still inside Python.
    stranded: Vec<u64>,
}

/// An expression that ran past the deadline.
struct TimedOut {
    node: NodeId,
    param: Arc<str>,
    source: Arc<str>,
    /// The error its parameter shows until it runs again.
    why: String,
    /// When it may be tried again, and the back-off that set that.
    retry_at: Instant,
    backoff: Duration,
    /// The abandoned worker stuck in it: no retry while it is stranded.
    stuck: Option<u64>,
}

impl Default for Running {
    fn default() -> Self {
        Self {
            generation: 0,
            ident: None,
            timeout_exc: None,
            current: None,
            next_seq: 0,
            timeout: EVAL_TIMEOUT,
            retry_first: RETRY_FIRST,
            timed_out: Vec::new(),
            stranded: Vec::new(),
        }
    }
}

impl Running {
    /// The error to report instead of evaluating `job`: it timed out with
    /// this text and its back-off has not passed, or the worker abandoned
    /// in it is still stuck.
    fn gave_up(&self, job: &PyJob) -> Option<&str> {
        let t = self
            .timed_out
            .iter()
            .find(|t| t.node == job.node && *t.param == *job.param && *t.source == *job.source)?;
        let stranded = t.stuck.is_some_and(|g| self.stranded.contains(&g));
        (stranded || Instant::now() < t.retry_at).then_some(t.why.as_str())
    }

    /// Records a timeout; the back-off doubles each time the same text
    /// times out again.
    fn give_up(
        &mut self,
        node: NodeId,
        param: Arc<str>,
        source: Arc<str>,
        why: String,
        stuck: Option<u64>,
    ) {
        let backoff = self
            .timed_out
            .iter()
            .find(|t| t.node == node && t.param == param && t.source == source)
            .map_or(self.retry_first, |t| (t.backoff * 2).min(RETRY_MAX));
        // One entry per parameter: a new text replaces the old one.
        self.forget(node, &param);
        self.timed_out.push(TimedOut {
            node,
            param,
            source,
            why,
            retry_at: Instant::now() + backoff,
            backoff,
            stuck,
        });
    }

    /// The parameter's expression finished in time: its back-off resets.
    fn forget(&mut self, node: NodeId, param: &str) {
        if !self.timed_out.is_empty() {
            self.timed_out
                .retain(|t| !(t.node == node && *t.param == *param));
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long an offline render waits for one frame's Python expressions
/// before they become node errors (the render report listed an unbounded
/// wait as a hang risk).
pub const OFFLINE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one expression may run before it is stopped with a
/// `TimeoutError`.
pub const EVAL_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a stopped expression may keep running before the worker is
/// replaced.
pub const GRACE: Duration = Duration::from_secs(1);
/// The first wait before a timed-out expression is tried again; it doubles
/// with each further timeout, up to [`RETRY_MAX`].
pub const RETRY_FIRST: Duration = Duration::from_secs(5);
pub const RETRY_MAX: Duration = Duration::from_secs(60);
const SUPERVISE_EVERY: Duration = Duration::from_millis(10);

/// The Python worker for expressions.
pub struct PyExprHost {
    shared: Arc<Shared>,
    offline_timeout: Duration,
}

impl std::fmt::Debug for PyExprHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PyExprHost").finish_non_exhaustive()
    }
}

impl PyExprHost {
    /// Starts the worker and its supervisor (and the embedded interpreter,
    /// once per process).
    pub fn start() -> std::io::Result<Self> {
        crate::ensure_initialized();
        let shared = Arc::new(Shared::default());
        spawn_worker(&shared, 0)?;
        let supervisor = shared.clone();
        std::thread::Builder::new()
            .name("lsr-python-expr-supervisor".into())
            .spawn(move || supervise(&supervisor))?;
        Ok(Self {
            shared,
            offline_timeout: OFFLINE_TIMEOUT,
        })
    }

    /// Changes how long [`PythonHost::submit_wait`] waits (tests).
    pub fn set_offline_timeout(&mut self, timeout: Duration) {
        self.offline_timeout = timeout;
    }

    /// Changes how long one evaluation may run (default [`EVAL_TIMEOUT`]).
    pub fn set_eval_timeout(&mut self, timeout: Duration) {
        lock(&self.shared.running).timeout = timeout;
    }

    /// Changes the first back-off after a timeout (default [`RETRY_FIRST`]).
    pub fn set_retry_after(&mut self, first: Duration) {
        lock(&self.shared.running).retry_first = first;
    }
}

impl Drop for PyExprHost {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
        // The threads are not joined: an expression stuck in Python must not
        // stall whoever drops the host; the worker ends when its evaluation
        // returns, the supervisor on its next tick.
    }
}

impl PythonHost for PyExprHost {
    fn generation(&self) -> u64 {
        crate::allow::generation()
    }

    fn allows(&self, node: lsr_core::graph::NodeId, param: &str, source: &str) -> bool {
        crate::allow::allows_expr(node, param, source)
    }

    fn submit(&mut self, jobs: &[PyJob]) {
        // The worker holds the lock only to swap buffers; if it has it now,
        // this frame's jobs are skipped.
        let Ok(mut inbox) = self.shared.inbox.try_lock() else {
            return;
        };
        inbox.jobs.truncate(jobs.len());
        let common = inbox.jobs.len();
        for (dst, src) in inbox.jobs.iter_mut().zip(jobs) {
            dst.clone_from(src);
        }
        inbox.jobs.extend_from_slice(&jobs[common..]);
        inbox.fresh = true;
        inbox.batch += 1;
        drop(inbox);
        self.shared.wake.notify_one();
    }

    fn submit_wait(&mut self, jobs: &[PyJob]) {
        let batch = {
            let mut inbox = self.shared.inbox.lock().unwrap_or_else(|e| e.into_inner());
            inbox.jobs.clear();
            inbox.jobs.extend_from_slice(jobs);
            inbox.fresh = true;
            inbox.batch += 1;
            inbox.batch
        };
        self.shared.wake.notify_one();
        let deadline = Instant::now() + self.offline_timeout;
        let mut finished = self
            .shared
            .finished
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while *finished < batch && !self.shared.dead.load(Ordering::Acquire) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            finished = self
                .shared
                .done
                .wait_timeout(finished, left.min(Duration::from_millis(100)))
                .map_or_else(|e| e.into_inner().0, |(g, _)| g);
        }
        if *finished >= batch {
            return;
        }
        drop(finished);
        // Late: the frame's expressions fail on their nodes, so the render
        // stops with a message instead of hanging.
        let message = if !self.shared.dead.load(Ordering::Acquire) {
            format!(
                "TimeoutError: the Python expression worker did not finish within {} s",
                self.offline_timeout.as_secs_f64()
            )
        } else {
            "the Python expression worker stopped".to_owned()
        };
        let mut results = self
            .shared
            .results
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        results.retain(|(k, _)| !jobs.iter().any(|j| j.key == *k));
        results.extend(jobs.iter().map(|j| (j.key, Err(message.clone()))));
    }

    fn collect(&mut self, out: &mut Vec<(u64, Result<ExprValue, String>)>) {
        out.clear();
        if let Ok(mut results) = self.shared.results.try_lock() {
            std::mem::swap(out, &mut *results);
        }
    }
}

fn spawn_worker(shared: &Arc<Shared>, generation: u64) -> std::io::Result<()> {
    let worker = shared.clone();
    std::thread::Builder::new()
        .name(format!("lsr-python-expr-{generation}"))
        .spawn(move || run(&worker, generation))
        .map(drop)
}

/// Marks the host dead when the live worker panics, so an offline render
/// stops waiting for it.
struct Exit<'a>(&'a Shared, u64);

impl Drop for Exit<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() && lock(&self.0.running).generation == self.1 {
            self.0.dead.store(true, Ordering::Release);
            self.0.done.notify_all();
        }
    }
}

fn run(shared: &Shared, generation: u64) {
    let _exit = Exit(shared, generation);
    let mut jobs: Vec<PyJob> = Vec::new();
    let mut done: Vec<(u64, Result<ExprValue, String>)> = Vec::new();
    let helper: Option<Py<PyModule>> = Python::attach(|py| {
        PyModule::from_code(py, HELPER, c"lsr_expr.py", c"lsr_expr")
            .and_then(|m| {
                let ident: u64 = m.getattr("_ident")?.call0()?.extract()?;
                let exc = m.getattr("_Timeout")?.unbind();
                let mut r = lock(&shared.running);
                if r.generation == generation {
                    // Thread IDs are `unsigned long` in C; the FFI declares `long`.
                    r.ident = Some(ident as c_ulong as c_long);
                    r.timeout_exc = Some(exc);
                }
                Ok(m.unbind())
            })
            .map_err(|e| log::error!("Python expression helper: {e}"))
            .ok()
    });
    loop {
        let batch = {
            let mut inbox = lock(&shared.inbox);
            while !inbox.fresh && !shared.stop.load(Ordering::Relaxed) {
                inbox = shared.wake.wait(inbox).unwrap_or_else(|e| e.into_inner());
            }
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            // Copied, not taken: if this worker gets stuck, its replacement
            // evaluates the batch again.
            jobs.clone_from(&inbox.jobs);
            inbox.fresh = false;
            inbox.batch
        };
        let abandoned = Python::attach(|py| {
            for job in &jobs {
                // Checked again here: the list may have changed (another
                // project opened) since the job was offered.
                let result = if !crate::allow::allows_expr(job.node, &job.param, &job.source) {
                    Err(lsr_core::expr::PYTHON_NOT_ALLOWED.to_owned())
                } else if let Some(why) = lock(&shared.running).gave_up(job).map(str::to_owned) {
                    Err(why)
                } else {
                    match &helper {
                        Some(h) => match supervised(py, shared, generation, batch, job, h.bind(py))
                        {
                            Some(r) => r,
                            // Replaced while stuck: the new worker answers.
                            None => return true,
                        },
                        None => Err("the Python expression helper did not load".into()),
                    }
                };
                done.push((job.key, result));
            }
            false
        });
        if abandoned {
            return;
        }
        let mut results = lock(&shared.results);
        // Keep only the newest result per key if the engine has not
        // collected the previous batch.
        results.retain(|(k, _)| !done.iter().any(|(d, _)| d == k));
        results.append(&mut done);
        drop(results);
        *shared.finished.lock().unwrap_or_else(|e| e.into_inner()) = batch;
        shared.done.notify_all();
    }
}

/// Evaluates `job` as the supervised current evaluation. `None` if this
/// worker was abandoned meanwhile.
fn supervised(
    _gil: Python<'_>,
    shared: &Shared,
    generation: u64,
    batch: u64,
    job: &PyJob,
    helper: &Bound<'_, PyModule>,
) -> Option<Result<ExprValue, String>> {
    {
        let mut r = lock(&shared.running);
        if r.generation != generation {
            return None;
        }
        r.next_seq += 1;
        r.current = Some(Current {
            seq: r.next_seq,
            batch,
            started: Instant::now(),
            interrupted: false,
            node: job.node,
            param: job.param.clone(),
            source: job.source.clone(),
        });
    }
    let out = evaluate(helper, job);
    let mut r = lock(&shared.running);
    if r.generation != generation {
        // Abandoned while in Python, and now out: no longer stranded.
        r.stranded.retain(|g| *g != generation);
        return None;
    }
    if !r.current.take().is_some_and(|c| c.interrupted) {
        r.forget(job.node, &job.param);
        return Some(out);
    }
    if let Some(ident) = r.ident {
        // The interrupt may not have fired inside the evaluation (it ended
        // just in time): clear it so it does not hit the next one.
        // SAFETY: the GIL is held (`_gil`); a null exception clears the
        // thread's pending asynchronous exception.
        unsafe {
            pyo3::ffi::PyThreadState_SetAsyncExc(ident, std::ptr::null_mut());
        }
    }
    if out.is_ok() {
        r.forget(job.node, &job.param);
        return Some(out);
    }
    let why = timed_out(r.timeout, false);
    r.give_up(
        job.node,
        job.param.clone(),
        job.source.clone(),
        why.clone(),
        None,
    );
    Some(Err(why))
}

fn timed_out(timeout: Duration, replaced: bool) -> String {
    let how = if replaced {
        " and did not stop when interrupted (a blocking call?), so the expression worker was \
         replaced"
    } else {
        ""
    };
    format!(
        "TimeoutError: the expression did not return within {} s{how}; it is tried again after a \
         pause, or at once if its text changes",
        timeout.as_secs_f32()
    )
}

fn supervise(shared: &Arc<Shared>) {
    while !shared.stop.load(Ordering::Relaxed) {
        std::thread::sleep(SUPERVISE_EVERY);
        let mut r = lock(&shared.running);
        let timeout = r.timeout;
        let Some(c) = r.current.as_mut() else {
            continue;
        };
        let t = c.started.elapsed();
        if !c.interrupted && t > timeout {
            c.interrupted = true;
            let seq = c.seq;
            drop(r);
            interrupt(shared, seq);
        } else if c.interrupted && t > timeout + GRACE {
            // Abandon the worker: the stuck thread writes nothing when (if)
            // its call returns, and a new one evaluates the batch again.
            let Some(c) = r.current.take() else { continue };
            let stuck = r.generation;
            r.stranded.push(stuck);
            r.generation += 1;
            r.ident = None;
            r.timeout_exc = None;
            r.give_up(
                c.node,
                c.param,
                c.source,
                timed_out(timeout, true),
                Some(stuck),
            );
            let generation = r.generation;
            drop(r);
            log::error!(
                "a Python expression did not stop after its deadline; replacing the expression \
                 worker"
            );
            {
                let mut inbox = lock(&shared.inbox);
                if inbox.batch == c.batch {
                    inbox.fresh = true;
                }
            }
            if let Err(e) = spawn_worker(shared, generation) {
                log::error!("cannot start the Python expression worker: {e}");
                shared.dead.store(true, Ordering::Release);
                shared.done.notify_all();
            }
            shared.wake.notify_all();
        }
    }
}

/// Raises `_Timeout` in evaluation `seq` if it is still the current one. On
/// a thread of its own: getting the GIL takes as long as a C call holds it.
fn interrupt(shared: &Arc<Shared>, seq: u64) {
    let shared = shared.clone();
    let spawned = std::thread::Builder::new()
        .name("lsr-python-expr-interrupt".into())
        .spawn(move || {
            Python::attach(|py| {
                // The GIL first, then the lock: the worker takes the lock
                // only while it holds the GIL.
                let r = lock(&shared.running);
                if r.current.as_ref().is_none_or(|c| c.seq != seq) {
                    return;
                }
                let (Some(ident), Some(exc)) =
                    (r.ident, r.timeout_exc.as_ref().map(|e| e.clone_ref(py)))
                else {
                    return;
                };
                // SAFETY: the GIL is held; `exc` is a live exception class,
                // and the call takes its own reference.
                unsafe {
                    pyo3::ffi::PyThreadState_SetAsyncExc(ident, exc.as_ptr());
                }
            });
        });
    if let Err(e) = spawned {
        log::error!("cannot interrupt a Python expression: {e}");
    }
}

/// A referenced node as the helper takes it: (name, exists, parameters,
/// channels, DAT rows of cells).
type RefTuple<'a> = (
    &'a str,
    bool,
    Vec<(&'a str, Vec<f64>)>,
    Vec<(&'a str, f64)>,
    Option<Vec<Vec<&'a str>>>,
);

fn evaluate(helper: &Bound<'_, PyModule>, job: &PyJob) -> Result<ExprValue, String> {
    let refs: Vec<RefTuple<'_>> = job
        .refs
        .iter()
        .map(|r| {
            (
                &*r.name,
                r.exists,
                r.params.iter().map(|(n, v)| (&**n, v.clone())).collect(),
                r.channels.iter().map(|(n, v)| (&**n, *v)).collect(),
                r.dat.as_ref().map(|d| {
                    (0..d.rows())
                        .map(|i| (0..d.cols()).map(|j| d.cell(i, j).unwrap_or("")).collect())
                        .collect()
                }),
            )
        })
        .collect();
    let result = helper
        .getattr("evaluate")
        .and_then(|f| f.call1((&*job.source, job.time, job.frame, &*job.me, refs)))
        // e.g. "ZeroDivisionError: division by zero"
        .map_err(|e| e.to_string())?;
    // The helper gives a float, or a tuple of floats for a vector.
    if let Ok(v) = result.extract::<f64>() {
        return Ok(ExprValue::Number(v));
    }
    let values = result.extract::<Vec<f64>>().map_err(|e| e.to_string())?;
    ExprValue::tuple(&values).ok_or_else(|| {
        format!(
            "gives {} numbers; a vector or colour takes one to four",
            values.len()
        )
    })
}
