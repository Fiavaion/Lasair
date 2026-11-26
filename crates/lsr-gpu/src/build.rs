//! IMG operators made away from the cook (audit R7).
//!
//! An IMG operator compiles its shader and pipeline when it is made. That
//! takes the driver a millisecond or a few on Metal and can take a second
//! with FXC on Windows, and made inside the cook it holds the frame for as
//! long: a node added to a running show, or a Stage clip shown for the
//! first time, stalls the picture.
//!
//! With [`crate::engine::Engine::set_background_builds`] on, the engine
//! asks for a node's operator here as soon as the node exists, and a few
//! worker threads shared by the process make it. A node that cooks before
//! its operator is there cooks again the next frame. Meanwhile an effect
//! on one picture (one image input) shows that picture; any other node
//! shows nothing and reads none of its inputs, because which of several
//! inputs it would show (a Stage layer's clip, a mixer's layers, a
//! window's mapping) only its operator knows.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use lsr_core::graph::NodeId;

use crate::engine::{CookCtx, GpuOp, OpFactory};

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
        // threads take them, and the cook keeps a core.
        let count = std::thread::available_parallelism()
            .map_or(2, |n| n.get() / 2)
            .clamp(1, 4);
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

struct Built {
    node: NodeId,
    ticket: u64,
    op: Box<dyn GpuOp>,
}

/// The operators one engine is waiting for.
pub(crate) struct Builds {
    tx: Sender<Built>,
    rx: Receiver<Built>,
    /// The build each node waits for. A result with another ticket is of
    /// a node that has gone since (its ID may belong to a new node).
    waiting: HashMap<NodeId, u64>,
    tickets: u64,
}

impl Default for Builds {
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

impl Builds {
    /// Has `node`'s operator made on a worker, unless it is being made
    /// already. `false` if there is no worker: the caller makes it.
    pub fn request(
        &mut self,
        node: NodeId,
        factory: &OpFactory,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> bool {
        if self.waiting.contains_key(&node) {
            return true;
        }
        let Some(jobs) = workers() else {
            return false;
        };
        self.tickets += 1;
        let ticket = self.tickets;
        let (factory, device, tx) = (Arc::clone(factory), device.clone(), self.tx.clone());
        let job: Job = Box::new(move || {
            // A panic inside the driver's compiler must not take the
            // reason with it: the node reports it.
            let made =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| factory(&device, format)));
            let op = made.unwrap_or_else(|panic| {
                let msg = panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("unknown panic");
                Box::new(Failed(format!("making the operator panicked: {msg}")))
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
    pub fn take(&mut self, mut each: impl FnMut(NodeId, Box<dyn GpuOp>)) {
        while let Ok(built) = self.rx.try_recv() {
            self.hand(built, &mut each);
        }
    }

    /// As [`Self::take`], waiting until `deadline` for those still being
    /// made. `false` if some were not made in time.
    pub fn wait(
        &mut self,
        deadline: std::time::Instant,
        mut each: impl FnMut(NodeId, Box<dyn GpuOp>),
    ) -> bool {
        while !self.waiting.is_empty() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(built) => self.hand(built, &mut each),
                Err(_) => return false,
            }
        }
        true
    }

    fn hand(&mut self, built: Built, each: &mut impl FnMut(NodeId, Box<dyn GpuOp>)) {
        if self.waiting.get(&built.node) == Some(&built.ticket) {
            self.waiting.remove(&built.node);
            each(built.node, built.op);
        }
    }
}
