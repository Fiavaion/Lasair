//! What runs the show (PRD A78, `docs/design/engine-thread.md`).
//!
//! A [`Show`] owns the engine and, as they are moved here, the parts that
//! must keep their beat whatever the editor does. The editor tells it
//! things with [`Command`]s and reads back one [`ShowReport`] per frame;
//! it shares nothing else with it, so the show can run on its own thread.

use std::path::PathBuf;

use lsr_core::graph::{Edit, Network, NodeId};
use lsr_core::registry::Registry;
use lsr_gpu::engine::{Engine, EngineError, OpLibrary};
use lsr_gpu::report::Report;

/// What the editor tells the show. Commands take effect in the order sent.
pub enum Command {
    /// The document committed these edits: the engine's network follows.
    Apply(Vec<Edit>),
    /// The whole network: a loaded project, or the document again after
    /// the engine lost step with it.
    Load(Network),
    /// The operator types changed (a project opened, a hot reload): the
    /// registry as it is now and the implementations registered since.
    Operators(Box<(Registry, OpLibrary)>),
    ProjectDir(Option<PathBuf>),
    Resolution(u32, u32),
}

/// What the show did last frame, as the editor reads it.
#[derive(Debug, Default)]
pub struct ShowReport {
    /// What the engine cooked.
    pub cook: Report,
    /// The engine refused edits the document had committed: its network
    /// is no longer the document's, and the editor must send all of it.
    pub lost_step: bool,
}

/// See the module docs.
pub struct Show {
    engine: Engine,
    report: ShowReport,
}

impl Show {
    pub fn new(engine: Engine) -> Self {
        let mut report = ShowReport::default();
        engine.report(&mut report.cook);
        Self { engine, report }
    }

    /// Carries out one command.
    pub fn run(&mut self, command: Command) {
        match command {
            Command::Apply(edits) => {
                if let Err(e) = self.engine.apply(edits) {
                    // Both sides apply the same edits to the same network,
                    // so this is a bug. The document is the truth.
                    log::error!("the engine lost step with the document: {e}");
                    self.report.lost_step = true;
                }
            }
            Command::Load(net) => {
                match self.engine.load(net) {
                    Ok(()) => self.report.lost_step = false,
                    Err(e) => log::error!("the engine refused the document's network: {e}"),
                }
                // Node IDs start again: what the old network's nodes cooked
                // must not be read as the new ones'.
                self.engine.report(&mut self.report.cook);
            }
            Command::Operators(operators) => {
                let (registry, library) = *operators;
                self.engine.extend(|r, l| {
                    *r = registry;
                    l.absorb(library);
                });
                self.engine.operators_changed();
            }
            Command::ProjectDir(dir) => self.engine.set_project_dir(dir),
            Command::Resolution(width, height) => self.engine.set_resolution(width, height),
        }
    }

    /// Cooks one frame at `time` (see [`Engine::cook_frame_with`]) and
    /// fills the report.
    pub fn frame(
        &mut self,
        viewed: Option<NodeId>,
        extra: &[NodeId],
        time: f64,
    ) -> Result<usize, EngineError> {
        let cooked = self.engine.cook_frame_with(viewed, extra, time);
        self.engine.report(&mut self.report.cook);
        cooked
    }

    pub fn report(&self) -> &ShowReport {
        &self.report
    }

    /// The engine, for the parts not yet moved into the show.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// See [`Self::engine`].
    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }
}
