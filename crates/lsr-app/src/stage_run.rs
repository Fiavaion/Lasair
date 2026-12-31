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
use lsr_ops_ai::feed::ClipFeeds;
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
    /// AI clip feeds (FR-A5).
    feeds: ClipFeeds,
    /// The live `target` set on each layer launched on.
    launched: Vec<(NodeId, Value)>,
    /// What tells the clips' movies of their launch, on every deck (PRD
    /// A97).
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
        self.feeds = ClipFeeds::default();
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
                    .read(engine.network(), &stage, |m, t| told.push((m, t)));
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
        if let Some(deck) = model.1.deck() {
            self.launcher.frame(now(engine, deck, time), time);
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
        // and what was launched in this one, on every deck.
        self.told.clear();
        let told = &mut self.told;
        self.handover.frame(
            &model.1,
            time,
            |layer| {
                let status = engine.status(layer).and_then(LayerStatus::parse)?;
                Some((status, engine.stat(layer).map_or(0, |s| s.cooks)))
            },
            |m, t| told.push((m, t)),
        );
        tell(engine, &self.told);
        let beat = model.1.deck().map_or(time * 2.0, |d| now(engine, d, time));
        self.feeds.frame(engine, &model.1, beat);
        self.model = Some(model);
        self.deck
    }

    /// The nodes whose texts are wired into the Prompt Clips of a followed
    /// deck, which the frame cooks too: a clip's text is then there when
    /// the clip is launched.
    pub fn clip_texts(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.feeds.texts()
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

#[cfg(test)]
mod tests {
    use lsr_core::graph::{Edit, Param};

    use super::*;
    use crate::session::Session;
    use crate::stage::tests::{count, node, wire};

    /// Two decks, "one" (which the Stage shows) and "two", which has a
    /// group. The layers, "x" of deck one, "y" of deck two and "z" of the
    /// group, each with a constant and a movie of their own as clips 0 and
    /// 1; y and z with `params`.
    struct Decks {
        mixers: [NodeId; 2],
        layers: [NodeId; 3],
        movies: [NodeId; 3],
    }

    fn decks(e: &mut Session, params: &[(&str, Value)]) -> Decks {
        let clock = node(e, "sig.beat", "clock", &[]);
        let one = node(e, "img.mixer", "one", &[("stage", json!(true))]);
        let two = node(e, "img.mixer", "two", &[]);
        let group = node(e, "img.mixer", "group", &[]);
        wire(e, group, two, "layer1");
        let mut movies = Vec::new();
        let layers = [("x", one), ("y", two), ("z", group)].map(|(name, mixer)| {
            let layer = node(e, "img.layer", name, &[("target", json!(0))]);
            let still = node(e, "img.constant", &format!("still_{name}"), &[]);
            let movie = node(e, "img.movie_in", &format!("movie_{name}"), &[]);
            wire(e, clock, layer, "clock");
            wire(e, still, layer, "clip0");
            wire(e, movie, layer, "clip1");
            wire(e, layer, mixer, "layer0");
            movies.push(movie);
            layer
        });
        for layer in &layers[1..] {
            for (param, value) in params {
                set(e, *layer, param, value.clone());
            }
        }
        Decks {
            mixers: [one, two],
            layers,
            movies: movies.try_into().unwrap(),
        }
    }

    fn set(e: &mut Session, node: NodeId, param: &str, value: Value) {
        let edit = Edit::SetParam {
            node,
            param: param.into(),
            value: Some(Param::constant(value)),
        };
        e.edit("set", [edit]).unwrap();
    }

    fn at(frame: u32) -> f64 {
        f64::from(frame) / 60.0
    }

    fn launched(e: &Session, movie: NodeId) -> Option<Value> {
        e.engine().live_values().get(movie, LAUNCHED).cloned()
    }

    fn playing(e: &Session, layer: NodeId) -> Option<usize> {
        e.status(layer).and_then(LayerStatus::parse)?.playing
    }

    /// PRD A97: a clip launched at 1.3 s on a deck the Stage does not show,
    /// and one in a group under it, on layers with `params`. Checks in every
    /// frame what their movies are told: `queued` until the layer has
    /// switched, then `place` of the frame it switched in, which is given
    /// back.
    fn launch_on_another_deck(
        params: &[(&str, Value)],
        queued: f64,
        place: impl Fn(u32) -> f64,
    ) -> Option<u32> {
        let mut e = crate::project::tests::engine()?;
        let d = decks(&mut e, params);
        let two = Some(d.mixers[1]);
        for f in 0..78 {
            e.cook_frame_with(two, &[], at(f)).unwrap();
        }
        for i in [1, 2] {
            assert_eq!(launched(&e, d.movies[i]), None);
            let target = Some(&json!(1));
            e.engine_mut().set_live(d.layers[i], "target", target);
        }
        let mut switched = [None; 3];
        for f in 78..100 {
            e.cook_frame_with(two, &[], at(f)).unwrap();
            for i in [1, 2] {
                let told = launched(&e, d.movies[i]).and_then(|v| v.as_f64());
                let want = switched[i].map_or(queued, &place);
                assert_eq!(told, Some(want), "layer {i}, frame {f}");
                if switched[i].is_none() && playing(&e, d.layers[i]) == Some(1) {
                    switched[i] = Some(f);
                }
            }
        }
        assert_eq!(launched(&e, d.movies[0]), None, "the Stage's deck");
        assert_eq!(switched[1], switched[2]);
        Some(switched[1].expect("the clip was launched"))
    }

    #[test]
    fn a_launch_on_another_deck_is_told_to_its_movies() {
        if let Some(f) = launch_on_another_deck(&[], WAIT, at) {
            assert_eq!(f, 78, "at once");
        }
    }

    #[test]
    fn a_quantised_launch_on_another_deck_is_told_on_its_beat() {
        let params = [("quantise", json!("beat"))];
        if let Some(f) = launch_on_another_deck(&params, WAIT, at) {
            // At 120 BPM the beat after 1.3 s is at 1.5 s.
            assert!((89..=91).contains(&f), "in frame {f}");
        }
    }

    /// With Quantise too: the layer's place in time, here that of its
    /// first frame, is told at the press.
    #[test]
    fn a_legato_launch_on_another_deck_keeps_the_place_in_time() {
        let params = [("legato", json!(true)), ("quantise", json!("beat"))];
        launch_on_another_deck(&params, at(0), |_| at(0));
    }

    /// Which deck the Stage shows changes nothing for a movie that plays,
    /// on the deck it leaves or on the one it goes to.
    #[test]
    fn showing_another_deck_leaves_the_movies_alone() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let d = decks(&mut e, &[]);
        let run = |e: &mut Session, frames: std::ops::Range<u32>| {
            for f in frames {
                e.cook_frame_with(None, &d.mixers, at(f)).unwrap();
            }
        };
        run(&mut e, 0..10);
        for (i, f) in [(0, 10), (1, 20), (2, 30)] {
            let target = Some(&json!(1));
            e.engine_mut().set_live(d.layers[i], "target", target);
            run(&mut e, f..f + 10);
        }
        let told = |e: &Session| d.movies.map(|m| launched(e, m));
        let want = [10, 20, 30].map(|f| Some(json!(at(f))));
        assert_eq!(told(&e), want);
        for (shown, f) in [(1, 40), (0, 50)] {
            for (i, mixer) in d.mixers.into_iter().enumerate() {
                set(&mut e, mixer, "stage", json!(i == shown));
            }
            for f in f..f + 10 {
                run(&mut e, f..f + 1);
                assert_eq!(told(&e), want, "frame {f}");
            }
        }
    }

    /// Rule 2: with two decks and a group, a movie playing on each and one
    /// queued, a steady frame allocates nothing.
    #[test]
    fn steady_frames_of_several_decks_allocate_nothing() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let d = decks(&mut e, &[]);
        let mut run = StageRun::default();
        let mut frames = |e: &mut Session, frames: std::ops::Range<u32>| {
            for f in frames {
                assert_eq!(run.frame(e.engine_mut(), at(f)), Some(d.mixers[0]));
            }
        };
        for f in 0..10 {
            e.cook_frame_with(None, &d.mixers, at(f)).unwrap();
        }
        frames(&mut e, 10..20);
        for layer in d.layers {
            e.engine_mut().set_live(layer, "target", Some(&json!(1)));
        }
        frames(&mut e, 20..30);
        for movie in d.movies {
            assert_eq!(launched(&e, movie), Some(json!(WAIT)));
        }
        let n = count(|| frames(&mut e, 30..150));
        assert_eq!(n, 0, "allocations in 120 frames with clips queued");
        for f in 150..153 {
            e.cook_frame_with(None, &d.mixers, at(f)).unwrap();
        }
        frames(&mut e, 153..160);
        assert!(d.layers.iter().all(|l| playing(&e, *l) == Some(1)));
        let n = count(|| frames(&mut e, 160..280));
        assert_eq!(n, 0, "allocations in 120 frames with movies playing");
    }
}
