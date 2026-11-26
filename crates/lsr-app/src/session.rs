//! The open project as the editor holds it (PRD A78,
//! `docs/design/engine-thread.md`).
//!
//! A [`Session`] is two things. The **document** is the network and its
//! undo history: every panel reads and edits it, and it never waits for a
//! cook. The **engine** cooks a copy of that network, which follows the
//! document edit by edit ([`Engine::apply`]); it keeps no history of its
//! own here.
//!
//! What the engine cooked comes back as a [`Report`], refilled after each
//! cook: errors, status lines, timings, channels, tables and expression
//! values. Panels read that, never the engine, so what they show is as of
//! the last cook. A parameter "as the node reads it" is worked out here
//! from the document's network and the report's values.
//!
//! The methods carry the names the engine has, so a panel reads the same
//! whichever side answers: document methods first in this file, then what
//! the engine is told, then what is read back.

use std::path::{Path, PathBuf};

use lsr_core::cook::CookStat;
use lsr_core::expr::ExprValue;
use lsr_core::graph::{CommentId, Edit, Network, NodeId};
use lsr_core::history::History;
use lsr_core::registry::Registry;
use lsr_gpu::engine::{
    Channels, Dat, Engine, EngineConfig, EngineError, LiveValues, OpLibrary, Params,
};
use lsr_gpu::report::Report;
use serde_json::Value;

/// The network and its undo history: what a save writes.
#[derive(Debug, Default)]
struct Document {
    net: Network,
    history: History,
    /// Bumped by every change to the network ([`Session::revision`]).
    revision: u64,
    /// Bumped by every load ([`Session::generation`]).
    generation: u64,
}

/// The document and the engine that follows it (see the module docs).
pub struct Session {
    doc: Document,
    engine: Engine,
    /// What the engine cooked last.
    report: Report,
}

impl Session {
    /// A session whose document starts as `engine`'s network. The engine
    /// must not be edited behind the session's back after this.
    pub fn new(engine: Engine) -> Self {
        let mut report = Report::default();
        engine.report(&mut report);
        Self {
            doc: Document {
                net: engine.network().clone(),
                ..Document::default()
            },
            engine,
            report,
        }
    }

    // The document.

    pub fn network(&self) -> &Network {
        &self.doc.net
    }

    pub fn history(&self) -> &History {
        &self.doc.history
    }

    /// Reserves an ID for a node about to be added with [`Edit::AddNode`].
    pub fn alloc_id(&mut self) -> NodeId {
        self.doc.net.alloc_id()
    }

    /// Reserves an ID for a new comment box.
    pub fn alloc_comment_id(&mut self) -> CommentId {
        self.doc.net.alloc_comment_id()
    }

    /// Applies `edits` as one undo step.
    pub fn edit(
        &mut self,
        label: &str,
        edits: impl IntoIterator<Item = Edit>,
    ) -> Result<(), EngineError> {
        let edits: Vec<Edit> = edits.into_iter().collect();
        self.doc.history.commit(
            &mut self.doc.net,
            self.engine.registry(),
            label,
            edits.iter().cloned(),
        )?;
        self.changed(edits);
        Ok(())
    }

    /// Applies `edits`, merging with the previous step while `key` repeats
    /// and the history is not sealed (one undo step per gesture).
    pub fn edit_coalesced(
        &mut self,
        label: &str,
        key: &str,
        edits: impl IntoIterator<Item = Edit>,
    ) -> Result<(), EngineError> {
        let edits: Vec<Edit> = edits.into_iter().collect();
        self.doc.history.commit_coalesced(
            &mut self.doc.net,
            self.engine.registry(),
            label,
            key,
            edits.iter().cloned(),
        )?;
        self.changed(edits);
        Ok(())
    }

    /// Ends the current gesture (see [`Self::edit_coalesced`]).
    pub fn seal_history(&mut self) {
        self.doc.history.seal();
    }

    pub fn undo(&mut self) -> Result<bool, EngineError> {
        let Some(edits) = self.doc.history.undo_edits().map(<[Edit]>::to_vec) else {
            return Ok(false);
        };
        self.doc
            .history
            .undo(&mut self.doc.net, self.engine.registry())?;
        self.changed(edits);
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool, EngineError> {
        let Some(edits) = self.doc.history.redo_edits().map(<[Edit]>::to_vec) else {
            return Ok(false);
        };
        self.doc
            .history
            .redo(&mut self.doc.net, self.engine.registry())?;
        self.changed(edits);
        Ok(true)
    }

    /// Drops the redo steps: a new step in another history (the timeline
    /// and mappings) discards them.
    pub fn clear_redo(&mut self) {
        self.doc.history.clear_redo();
    }

    /// A counter bumped by every change to the network: each applied
    /// edit, undo, redo and load, and a reload of operator types. Views
    /// that derive a model from the network re-read it when this moves.
    pub fn revision(&self) -> u64 {
        self.doc.revision
    }

    /// A counter bumped by every load: node IDs, the undo history and the
    /// live values start again.
    pub fn generation(&self) -> u64 {
        self.doc.generation
    }

    /// Replaces the network (a loaded project) after validating it against
    /// the registry. The undo history starts afresh; on error the current
    /// network is kept.
    pub fn load(&mut self, net: Network) -> Result<(), EngineError> {
        self.engine.load(net)?;
        // The engine's copy is the validated one.
        self.doc.net = self.engine.network().clone();
        self.doc.history = History::default();
        self.doc.revision += 1;
        self.doc.generation += 1;
        // Node IDs start again: what the old network's nodes cooked must
        // not be read as the new ones'.
        self.engine.report(&mut self.report);
        Ok(())
    }

    /// The document changed by `edits`: the engine follows.
    fn changed(&mut self, edits: Vec<Edit>) {
        self.doc.revision += 1;
        if let Err(e) = self.engine.apply(edits) {
            // Both sides apply the same edits to the same network, so this
            // is a bug. The document is the truth: send all of it.
            log::error!("the engine lost step with the document ({e}); sending the whole network");
            if let Err(e) = self.engine.load(self.doc.net.clone()) {
                log::error!("the engine refused the document's network: {e}");
            }
        }
    }

    // What the engine is told.

    pub fn registry(&self) -> &Registry {
        self.engine.registry()
    }

    /// Adds operator types (a project's own shaders); see [`Engine::extend`].
    pub fn extend<R>(&mut self, f: impl FnOnce(&mut Registry, &mut OpLibrary) -> R) -> R {
        self.engine.extend(f)
    }

    /// Operator types changed after [`Self::extend`] (a hot reload).
    pub fn operators_changed(&mut self) {
        self.doc.revision += 1;
        self.engine.operators_changed();
    }

    pub fn set_live(&mut self, node: NodeId, param: &str, value: Option<&Value>) {
        self.engine.set_live(node, param, value);
    }

    pub fn clear_live_if(&mut self, node: NodeId, param: &str, value: &Value) -> bool {
        self.engine.clear_live_if(node, param, value)
    }

    pub fn clear_live(&mut self) {
        self.engine.clear_live();
    }

    pub fn set_project_dir(&mut self, dir: Option<PathBuf>) {
        self.engine.set_project_dir(dir);
    }

    pub fn project_dir(&self) -> Option<&Path> {
        self.engine.project_dir()
    }

    pub fn set_resolution(&mut self, width: u32, height: u32) {
        self.engine.set_resolution(width, height);
    }

    pub fn config(&self) -> EngineConfig {
        self.engine.config()
    }

    /// Cooks one frame; see [`Engine::cook_frame_with`].
    pub fn cook_frame_with(
        &mut self,
        viewed: Option<NodeId>,
        extra: &[NodeId],
        time: f64,
    ) -> Result<usize, EngineError> {
        let cooked = self.engine.cook_frame_with(viewed, extra, time);
        self.engine.report(&mut self.report);
        cooked
    }

    /// The live values as they are now. Still read from the engine: the
    /// Stage, the mappings and the timeline set one and read it back in
    /// the same frame, until their running halves move with the engine.
    pub fn live_values(&self) -> &LiveValues {
        self.engine.live_values()
    }

    // What is read back: results of the last cook, from the report.

    /// The frame cooked last.
    pub fn frame(&self) -> u64 {
        self.report.frame
    }

    pub fn expression_value(&self, node: NodeId, param: &str) -> Option<ExprValue> {
        self.report.expression_value(node, param)
    }

    /// Component `i` of a vector or colour parameter as `node` read it at
    /// the last cook; see [`Engine::param_component`].
    pub fn param_component(
        &self,
        node: NodeId,
        param: &str,
        i: usize,
        with_live: bool,
    ) -> Option<f64> {
        self.params(node, with_live).component(param, i)
    }

    /// A number, integer or toggle parameter as `node` read it at the last
    /// cook; see [`Engine::param_number`].
    pub fn param_number(&self, node: NodeId, param: &str, with_live: bool) -> Option<f64> {
        self.params(node, with_live).number(param)
    }

    /// Component `i` of a vector or colour parameter as its binding or
    /// expression drove it at the last cook, ignoring live values; `None`
    /// when neither drives it. See [`Engine::driven_component`].
    pub fn driven_component(&self, node: NodeId, param: &str, i: usize) -> Option<f64> {
        let p = self.doc.net.node(node)?.params.get(param)?;
        if p.bind.is_none() && p.expr.is_none() {
            return None;
        }
        self.param_component(node, param, i, false)
    }

    /// The document's parameters of `node` with what drove them at the
    /// last cook.
    fn params(&self, node: NodeId, with_live: bool) -> Params<'_> {
        self.report
            .params(&self.doc.net, self.engine.registry(), node, with_live)
    }

    /// The node's image. Still the engine's own texture: the viewer, the
    /// outputs and recording draw from it until they move with the engine.
    pub fn result(&self, node: NodeId) -> Option<&wgpu::Texture> {
        self.engine.result(node)
    }

    pub fn channels(&self, node: NodeId) -> Option<&Channels> {
        self.report.channels(node)
    }

    pub fn dat(&self, node: NodeId) -> Option<&Dat> {
        self.report.dat(node)
    }

    pub fn error(&self, node: NodeId) -> Option<&str> {
        self.report.error(node)
    }

    pub fn status(&self, node: NodeId) -> Option<&str> {
        self.report.status(node)
    }

    pub fn stat(&self, node: NodeId) -> Option<&CookStat> {
        self.report.stat(node)
    }

    /// The engine itself, for the parts that run the show and move with it
    /// to the show thread: the timeline player, outputs and recording.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// See [`Self::engine`]. Never edit, undo or load through this: the
    /// document would not know.
    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }
}

impl lsr_py::textport::Target for Session {
    fn frame(&self) -> u64 {
        Session::frame(self)
    }

    fn network(&self) -> &Network {
        Session::network(self)
    }

    fn registry(&self) -> &Registry {
        Session::registry(self)
    }

    fn param_component(&self, node: NodeId, param: &str, i: usize, with_live: bool) -> Option<f64> {
        Session::param_component(self, node, param, i, with_live)
    }

    fn expression_value(&self, node: NodeId, param: &str) -> Option<ExprValue> {
        Session::expression_value(self, node, param)
    }

    fn edit(&mut self, label: &str, edit: Edit) -> Result<(), String> {
        Session::edit(self, label, [edit]).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use lsr_core::graph::{Endpoint, Node, Param, Wire};

    use super::*;

    /// A network as text, without the ID counter: the document reserves
    /// IDs, the engine only meets the ones that were used.
    fn text(net: &Network) -> String {
        let mut v = serde_json::to_value(net).unwrap();
        v.as_object_mut().unwrap().remove("next_id");
        v.to_string()
    }

    /// A small deterministic generator (xorshift64).
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
    }

    fn some_node(s: &Session, rng: &mut Rng) -> Option<NodeId> {
        let ids: Vec<NodeId> = s.network().nodes().map(|n| n.id).collect();
        (!ids.is_empty()).then(|| ids[rng.below(ids.len())])
    }

    #[test]
    fn the_engine_follows_random_edits_undo_and_redo() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let (mut applied, mut refused, mut undone) = (0, 0, 0);
        for step in 0..600 {
            let outcome = match rng.below(10) {
                0 | 1 => {
                    let id = s.alloc_id();
                    let ty = ["img.noise", "img.level", "img.blur", "sig.lfo"][rng.below(4)];
                    let mut edits = vec![Edit::AddNode {
                        node: Node::new(id, ty, format!("n{step}")),
                    }];
                    // Sometimes a second edit that fails: the step is all or nothing.
                    if rng.below(5) == 0 {
                        edits.push(Edit::RemoveNode {
                            id: NodeId(u64::MAX),
                        });
                    }
                    s.edit("add", edits).map(|()| true)
                }
                2 => match some_node(&s, &mut rng) {
                    Some(id) => s.edit("remove", [Edit::RemoveNode { id }]).map(|()| true),
                    None => Ok(false),
                },
                3 | 4 => match (some_node(&s, &mut rng), some_node(&s, &mut rng)) {
                    (Some(a), Some(b)) => {
                        let wire = Wire::new(Endpoint::new(a, "out"), Endpoint::new(b, "in"));
                        s.edit("connect", [Edit::Connect { wire }]).map(|()| true)
                    }
                    _ => Ok(false),
                },
                5 => match some_node(&s, &mut rng) {
                    Some(node) => {
                        let ty = s.network().node(node).unwrap().type_id.clone();
                        let params = &s.registry().get(&ty).unwrap().params;
                        let param = params[rng.below(params.len())].name.clone();
                        let value = Some(Param::constant((rng.below(100) as f64 / 100.0).into()));
                        // A drag: steps with the same key merge.
                        s.edit_coalesced(
                            "set",
                            &param,
                            [Edit::SetParam {
                                node,
                                param: param.clone(),
                                value,
                            }],
                        )
                        .map(|()| true)
                    }
                    None => Ok(false),
                },
                6 => match some_node(&s, &mut rng) {
                    Some(node) => {
                        s.seal_history();
                        let pos = [rng.below(900) as f32, rng.below(600) as f32];
                        s.edit("move", [Edit::Move { node, pos }]).map(|()| true)
                    }
                    None => Ok(false),
                },
                7 | 8 => s.undo().inspect(|did| undone += usize::from(*did)),
                _ => s.redo(),
            };
            match outcome {
                Ok(true) => applied += 1,
                Ok(false) => {}
                Err(_) => refused += 1,
            }
            assert_eq!(
                text(s.network()),
                text(s.engine().network()),
                "after step {step}"
            );
            if step % 50 == 0 {
                // Cooking must not disturb the copy either.
                let _ = s.cook_frame_with(None, &[], step as f64 / 60.0);
            }
        }
        // The run exercised every path, not only refusals.
        assert!(applied > 200, "{applied} applied");
        assert!(refused > 20, "{refused} refused");
        assert!(undone > 40, "{undone} undone");
    }

    #[test]
    fn a_load_starts_both_sides_afresh() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let id = s.alloc_id();
        s.edit(
            "add",
            [Edit::AddNode {
                node: Node::new(id, "img.noise", "a"),
            }],
        )
        .unwrap();
        let (revision, generation) = (s.revision(), s.generation());
        let mut net = Network::default();
        let other = net.alloc_id();
        net.apply(
            s.registry(),
            Edit::AddNode {
                node: Node::new(other, "img.level", "b"),
            },
        )
        .unwrap();
        s.load(net).unwrap();
        assert_eq!(text(s.network()), text(s.engine().network()));
        assert!(s.network().node_by_name("b").is_some());
        assert!(!s.history().can_undo(), "the history starts afresh");
        assert!(s.revision() > revision && s.generation() > generation);
        assert!(!s.undo().unwrap());
    }
}
