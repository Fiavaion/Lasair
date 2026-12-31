//! Operators made away from the cook (audit R7).
//!
//! An operator that works on the GPU (image, geometry, or one that reads
//! either into channels) compiles its shaders and pipelines when it is
//! made. That takes the driver a millisecond or a few on Metal and can
//! take a second with FXC on Windows, and made inside the cook it holds
//! the frame for as long: a node added to a running show, or a Stage clip
//! shown for the first time, stalls the picture.
//!
//! With [`crate::engine::Engine::set_background_builds`] on, the engine
//! asks for a node's operator here as soon as the node exists, and a few
//! worker threads shared by the process make it. A node that cooks before
//! its operator is there cooks again the next frame. Meanwhile:
//!
//! - an image effect on one picture (one image input) shows that picture;
//!   any other image node shows nothing and reads none of its inputs,
//!   because which of several inputs it would show (a Stage layer's clip,
//!   a mixer's layers, a window's mapping) only its operator knows;
//! - a geometry node keeps the result it had (none, the first time), and
//!   so does every geometry node fed by a node that waits: a simulation
//!   never starts from geometry that is not the real one;
//! - a node that reads images or geometry into channels keeps its
//!   channels.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use lsr_core::graph::NodeId;

use crate::engine::{CookCtx, GeoCtx, GeoOp, GpuOp, GpuToSigCtx, GpuToSigOp};

type Job = Box<dyn FnOnce() + Send>;

/// The queue of the worker threads, started at the first build; `None`
/// if not one thread could be started (operators are then made in the
/// cook, as without background builds).
fn workers() -> Option<&'static Sender<Job>> {
    static JOBS: OnceLock<Option<Sender<Job>>> = OnceLock::new();
    JOBS.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        // A project that opens asks for all its operators at once: a few
        // threads take them, and the cook keeps a core. At least two, so
        // one slow compile (seconds on a software GPU) does not hold up
        // every other operator on a machine with few cores.
        let count = std::thread::available_parallelism()
            .map_or(2, |n| n.get() / 2)
            .clamp(2, 4);
        let mut started = 0;
        for i in 0..count {
            let rx = Arc::clone(&rx);
            let spawned = std::thread::Builder::new()
                .name(format!("lsr-build-{i}"))
                .spawn(move || {
                    loop {
                        // The lock is held while waiting for a job, not
                        // while doing it.
                        let job = match rx.lock() {
                            Ok(rx) => rx.recv(),
                            Err(_) => return,
                        };
                        match job {
                            Ok(job) => job(),
                            Err(_) => return,
                        }
                    }
                });
            started += usize::from(spawned.is_ok());
        }
        (started > 0).then_some(tx)
    })
    .as_ref()
}

/// An operator that could not be made: its node reports why.
struct Failed(String);

impl GpuOp for Failed {
    fn cook(&mut self, _: &mut CookCtx<'_>) -> Result<(), String> {
        Err(self.0.clone())
    }
}

impl GeoOp for Failed {
    fn cook(&mut self, _: &mut GeoCtx<'_>) -> Result<(), String> {
        Err(self.0.clone())
    }
}

impl GpuToSigOp for Failed {
    fn cook(&mut self, _: &mut GpuToSigCtx<'_>) -> Result<(), String> {
        Err(self.0.clone())
    }
}

/// An operator of a kind the workers make: what stands for one that could
/// not be made.
pub(crate) trait Made: Send + 'static {
    fn failed(reason: String) -> Self;
}

impl Made for Box<dyn GpuOp> {
    fn failed(reason: String) -> Self {
        Box::new(Failed(reason))
    }
}

impl Made for Box<dyn GeoOp> {
    fn failed(reason: String) -> Self {
        Box::new(Failed(reason))
    }
}

impl Made for Box<dyn GpuToSigOp> {
    fn failed(reason: String) -> Self {
        Box::new(Failed(reason))
    }
}

struct Built<T> {
    node: NodeId,
    ticket: u64,
    op: T,
}

/// The operators of one kind one engine is waiting for.
pub(crate) struct Builds<T> {
    tx: Sender<Built<T>>,
    rx: Receiver<Built<T>>,
    /// The build each node waits for. A result with another ticket is of
    /// a node that has gone since (its ID may belong to a new node).
    waiting: HashMap<NodeId, u64>,
    tickets: u64,
}

impl<T> Default for Builds<T> {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            waiting: HashMap::new(),
            tickets: 0,
        }
    }
}

impl<T: Made> Builds<T> {
    /// Whether `node`'s operator is being made.
    pub fn has(&self, node: NodeId) -> bool {
        self.waiting.contains_key(&node)
    }

    /// Has `node`'s operator made by `make` on a worker, unless it is
    /// being made already. `false` if there is no worker: the caller
    /// makes it.
    pub fn request(&mut self, node: NodeId, make: impl FnOnce() -> T + Send + 'static) -> bool {
        if self.has(node) {
            return true;
        }
        let Some(jobs) = workers() else {
            return false;
        };
        self.tickets += 1;
        let ticket = self.tickets;
        let tx = self.tx.clone();
        let job: Job = Box::new(move || {
            // A panic inside the driver's compiler must not take the
            // reason with it: the node reports it.
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(make));
            let op = made.unwrap_or_else(|panic| {
                let msg = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown panic");
                T::failed(format!("making the operator panicked: {msg}"))
            });
            // The engine may be gone.
            let _ = tx.send(Built { node, ticket, op });
        });
        if jobs.send(job).is_err() {
            return false;
        }
        self.waiting.insert(node, ticket);
        true
    }

    /// How many operators are being made.
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    /// Forgets every build: the network was replaced. Operators still
    /// being made find the channel closed and are dropped where they are
    /// made, so none waits here holding its pipelines.
    pub fn clear(&mut self) {
        self.waiting.clear();
        (self.tx, self.rx) = channel();
    }

    /// The nodes whose operators are being made.
    pub fn waiting(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.waiting.keys().copied()
    }

    /// Forgets the builds of nodes that are gone.
    pub fn retain(&mut self, alive: impl Fn(NodeId) -> bool) {
        self.waiting.retain(|id, _| alive(*id));
    }

    /// Hands over the operators made since the last call, each to the
    /// node that still waits for it.
    pub fn take(&mut self, mut each: impl FnMut(NodeId, T)) {
        while let Ok(built) = self.rx.try_recv() {
            self.hand(built, &mut each);
        }
    }

    /// As [`Self::take`], waiting until `deadline` for those still being
    /// made. `false` if some were not made in time.
    pub fn wait(&mut self, deadline: std::time::Instant, mut each: impl FnMut(NodeId, T)) -> bool {
        while !self.waiting.is_empty() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(built) => self.hand(built, &mut each),
                Err(_) => return false,
            }
        }
        true
    }

    fn hand(&mut self, built: Built<T>, each: &mut impl FnMut(NodeId, T)) {
        if self.waiting.get(&built.node) == Some(&built.ticket) {
            self.waiting.remove(&built.node);
            each(built.node, built.op);
        }
    }
}
