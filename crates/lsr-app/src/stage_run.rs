//! The Stage's running half (PRD A78, A80): what keeps its beat whatever
//! the editor does. The launcher (held flashes, one-shot returns, the
//! autopilot) and the AI clip feeds run here, in the show, on the engine's
//! own network. The Stage tab sends [`StageCommand`]s and reads back a
//! [`StageReport`]; it keeps what belongs to the document (which undo step
//! a launch came after, see `stage.rs`).
//!
//! A launch is the live value of a layer's `target` (A80), never an edit.
//!
//! With Packs the engine's network is the expanded one. The deck and its
//! layers are found there as the tab finds them in the network as written
//! (`lsr_stage::Stage::read` looks through a Pack between a layer and its
//! mixer either way), and are nodes of the project's own network, so both
//! sides name them alike. A deck inside a Pack is not the Stage's
//! (`Stage::deck`).

use lsr_core::graph::NodeId;
use lsr_gpu::engine::Engine;
use lsr_stage::ai::{Feeds, LiveValue};
use lsr_stage::handover::{Handover, LAUNCHED, Tell, WAIT};
use lsr_stage::{Deck, Launch, Launcher, LayerStatus, Stage};
use serde_json::{Value, json};

/// What the Stage tab asks for. Layers are those of the deck the Stage
/// shows; a command for a layer that is not there does nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageCommand {
    /// A clip pressed: what its launch mode does.
    Press {
        layer: NodeId,
        slot: usize,
    },
    /// A held flash let go.
    Release {
        layer: NodeId,
        slot: usize,
    },
    Stop {
        layer: NodeId,
    },
    StopAll,
    /// Launches a column on every layer.
    Column(usize),
    /// The document's `target` of this layer was really edited: the launch
    /// on it ends (if it is still what plays) and its return is forgotten,
    /// so the edit plays.
    LetGo {
        layer: NodeId,
    },
}

/// A layer the Stage launched on.
#[derive(Debug)]
pub struct LaunchedLayer {
    pub layer: NodeId,
    /// The live `target` the Stage set last.
    pub value: Value,
    /// What the layer returns to while a held flash or a one-shot plays on
    /// it ([`Launcher::resting`]).
    pub resting: Option<Option<usize>>,
}

/// The running Stage as of the last frame.
#[derive(Debug, Default)]
pub struct StageReport {
    /// A one-shot or flash is waiting to return, or the autopilot is on.
    pub busy: bool,
    pub launched: Vec<LaunchedLayer>,
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct StageRun {
    /// Commands not yet carried out: they wait for the frame, which knows
    /// the beat.
    pending: Vec<StageCommand>,
    launcher: Launcher,
    /// The deck the launcher's state belongs to.
    deck: Option<NodeId>,
    /// The Stage model and the engine revision it was read at: read again
    /// only when the network changes, so a frame allocates nothing.
    model: Option<(u64, Stage)>,
    /// AI clip feeds (FR-A5) for the model's revision.
    feeds: Option<(u64, Feeds)>,
    /// Crossfaders this frame, by mixer (keeps its capacity).
    crossfaders: Vec<(NodeId, f64)>,
    /// The live `target` set on each layer launched on.
    launched: Vec<(NodeId, Value)>,
    /// What tells the clips' movies of their launch (PRD A97).
    handover: Handover,
    /// What it told this frame (keeps its capacity).
    told: Vec<(NodeId, Tell)>,
}

/// The deck's beat position: its clock's `beat` + `beat_phase`, or seconds
/// at 120 BPM without one.
fn now(engine: &Engine, deck: &Deck, time: f64) -> f64 {
    let ch = deck.clock().and_then(|c| engine.channels(c));
    lsr_stage::beat_position(
        ch.and_then(|c| c.value("beat")),
        ch.and_then(|c| c.value("beat_phase")),
        time,
    )
}

/// Puts the layers' live targets on `stage` (allocates nothing).
fn follow_live(engine: &Engine, stage: &mut Stage) {
    let live = engine.live_values();
    stage.follow_live(|n| live.get(n, "target").and_then(lsr_stage::target_of));
}

/// Puts what the hand-over told on the movies, as live values of their
/// `launched` (allocates nothing).
fn tell(engine: &mut Engine, told: &[(NodeId, Tell)]) {
    for (movie, tell) in told {
        match tell {
            Tell::At(time) => engine.set_live(*movie, LAUNCHED, Some(&json!(time))),
            Tell::Wait => engine.set_live(*movie, LAUNCHED, Some(&json!(WAIT))),
            Tell::Forget => engine.set_live(*movie, LAUNCHED, None),
        }
    }
}

impl StageRun {
    /// Queues `command` for the next frame.
    pub fn send(&mut self, command: StageCommand) {
        self.pending.push(command);
    }

    /// Another network was loaded: node IDs start again there, so nothing
    /// remembered about launches, pending returns or the deck applies, and
    /// commands still waiting were meant for the old one.
    pub fn forget_network(&mut self) {
        self.pending.clear();
        self.launcher = Launcher::default();
        self.deck = None;
        self.model = None;
        self.feeds = None;
        self.launched.clear();
        self.handover = Handover::default();
        self.told.clear();
    }

    /// The one place a [`Launch`] reaches the engine: as the live value of
    /// the layer's `target` (A80), not an edit.
    fn launch(&mut self, engine: &mut Engine, launches: Vec<Launch>) {
        for l in launches {
            let value = l.value();
            engine.set_live(l.layer, "target", Some(&value));
            match self.launched.iter_mut().find(|x| x.0 == l.layer) {
                Some(x) => x.1 = value,
                None => self.launched.push((l.layer, value)),
            }
        }
    }

    /// What `command` launches on `deck` at beat position `beat`.
    fn carry_out(
        &mut self,
        engine: &mut Engine,
        deck: &Deck,
        command: StageCommand,
        beat: f64,
    ) -> Vec<Launch> {
        match command {
            StageCommand::Press { layer, slot } => deck
                .layer(layer)
                .map_or_else(Vec::new, |l| self.launcher.press(l, slot, beat)),
            StageCommand::Release { layer, slot } => deck
                .layer(layer)
                .map_or_else(Vec::new, |l| self.launcher.release(l, slot)),
            StageCommand::Stop { layer } => deck
                .layer(layer)
                .map_or_else(Vec::new, |l| self.launcher.stop(l)),
            StageCommand::StopAll => self.launcher.stop_all(deck),
            StageCommand::Column(column) => self.launcher.column(deck, column, beat),
            StageCommand::LetGo { layer } => {
                if let Some(i) = self.launched.iter().position(|l| l.0 == layer) {
                    let (_, value) = self.launched.swap_remove(i);
                    engine.clear_live_if(layer, "target", &value);
                }
                self.launcher.forget(layer);
                Vec::new()
            }
        }
    }

    /// Advances the Stage one frame: the commands sent since the last one,
    /// one-shot returns, the autopilot and the AI clip feeds. Returns the
    /// deck's mixer, which the frame cooks whatever node is viewed.
    /// Allocates nothing while the network does not change and nothing is
    /// launched.
    pub fn frame(&mut self, engine: &mut Engine, time: f64) -> Option<NodeId> {
        let rev = engine.revision();
        let mut model = match self.model.take() {
            Some(m) if m.0 == rev => m,
            _ => {
                // Layers that are gone are forgotten.
                let launcher = &mut self.launcher;
                self.launched.retain(|l| {
                    let there = engine.network().node(l.0).is_some();
                    if !there {
                        launcher.forget(l.0);
                    }
                    there
                });
                let stage = Stage::read(engine.network(), engine.registry());
                self.told.clear();
                let told = &mut self.told;
                self.handover
                    .read(engine.network(), stage.deck(), |m, t| told.push((m, t)));
                tell(engine, &self.told);
                (rev, stage)
            }
        };
        follow_live(engine, &mut model.1);
        let mixer = model.1.deck().map(|d| d.mixer);
        if self.deck != mixer {
            // Another deck is shown: a flash or one-shot still out on the
            // old one returns now, as nothing will time it any more.
            let launcher = &self.launcher;
            let returns: Vec<Launch> = self
                .launched
                .iter()
                .filter_map(|l| {
                    let target = launcher.resting(l.0)?;
                    Some(Launch { layer: l.0, target })
                })
                .collect();
            self.launcher = Launcher::default();
            self.deck = mixer;
            if !returns.is_empty() {
                self.launch(engine, returns);
                follow_live(engine, &mut model.1);
            }
        }
        // In the order sent; each sees what the one before launched.
        for i in 0..self.pending.len() {
            let Some(deck) = model.1.deck() else { continue };
            let beat = now(engine, deck, time);
            let launches = self.carry_out(engine, deck, self.pending[i], beat);
            self.launch(engine, launches);
            follow_live(engine, &mut model.1);
        }
        self.pending.clear();
        if let Some(deck) = model.1.deck() {
            let launches = self.launcher.tick(deck, now(engine, deck, time));
            if !launches.is_empty() {
                self.launch(engine, launches);
                follow_live(engine, &mut model.1);
            }
        }
        // The clips' movies learn what the layers did in the frame before
        // and what was launched in this one.
        if let Some(deck) = model.1.deck() {
            self.told.clear();
            let told = &mut self.told;
            self.handover.frame(
                deck,
                time,
                |layer| engine.status(layer).and_then(LayerStatus::parse),
                |m, t| told.push((m, t)),
            );
            tell(engine, &self.told);
        }
        self.feed_ai(engine, &model, time);
        self.model = Some(model);
        self.deck
    }

    /// Feeds the Prompt Clips playing on each deck to the AI nodes that
    /// follow it, as live values (AI clips, FR-A5).
    fn feed_ai(&mut self, engine: &mut Engine, model: &(u64, Stage), time: f64) {
        let mut feeds = match self.feeds.take() {
            Some(f) if f.0 == model.0 => f,
            _ => (
                model.0,
                Feeds::read(engine.network(), engine.registry(), &model.1),
            ),
        };
        if !feeds.1.feeds.is_empty() {
            self.crossfaders.clear();
            for f in &feeds.1.feeds {
                if let Some(x) = engine
                    .live_values()
                    .get(f.mixer, "crossfader")
                    .and_then(|v| v.as_f64())
                {
                    self.crossfaders.push((f.mixer, x));
                }
            }
            let beat = model.1.deck().map_or(time * 2.0, |d| now(engine, d, time));
            let stage = &model.1;
            let crossfaders = &self.crossfaders;
            feeds.1.frame(
                beat,
                |m| crossfaders.iter().find(|c| c.0 == m).map(|c| c.1),
                |layer| {
                    stage
                        .decks
                        .iter()
                        .find_map(|d| d.layer(layer))
                        .and_then(|l| l.target)
                },
                |node, param, v| match v {
                    LiveValue::Value(v) => engine.set_live(node, param, Some(v)),
                    LiveValue::Float(f) => engine.set_live(node, param, Some(&json!(f))),
                    LiveValue::Int(i) => engine.set_live(node, param, Some(&json!(i))),
                },
            );
        }
        self.feeds = Some(feeds);
    }

    /// Every deck, as read at the last frame.
    pub fn model(&self) -> Option<&Stage> {
        self.model.as_ref().map(|m| &m.1)
    }

    /// The deck the Stage shows, as read at the last frame.
    pub fn deck(&self) -> Option<&Deck> {
        self.model.as_ref().and_then(|m| m.1.deck())
    }

    /// Refills `out` in place: a launch's value is a number, so nothing is
    /// allocated once the list has its capacity.
    pub fn report(&self, out: &mut StageReport) {
        out.busy = self.launcher.busy();
        out.launched.clear();
        out.launched
            .extend(self.launched.iter().map(|(layer, value)| LaunchedLayer {
                layer: *layer,
                value: value.clone(),
                resting: self.launcher.resting(*layer),
            }));
    }
}
