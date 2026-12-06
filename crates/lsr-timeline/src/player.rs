//! A timeline playing on an [`Engine`]: each frame the transport moves,
//! cues fire, and tracks become live values (`Engine::set_live`, decision
//! A54) — above bindings, expressions and stored values, never saved.
//!
//! Live (the app): a cue's `set` and `launch` actions are edits (one undo
//! step per cue, saved); `live` actions hold live values until stop.
//! Offline ([`Player::offline`], `lasair render`): every action holds a
//! live value, so a frame depends on the cues before its time, not on what
//! was rendered before it.

use lsr_core::graph::{Edit, NodeId, Param, assign_value};
use lsr_format::timeline::TimelineDoc;
use lsr_gpu::engine::{Channels, Engine};
use serde_json::Value;

use crate::chase::Chase;
use crate::eval::{OpKind, Signals, Timeline};
use crate::transport::{ClockSource, Motion, PlayState, Transport};

/// The engine's signals: SIG channels from the last cook, parameter values
/// as their bindings and expressions drove them on the last cook, else
/// stored (a number, a vector's or colour's components: PRD A66; live
/// values left out: they are the timeline's own output).
#[derive(Debug, Clone, Copy)]
pub struct EngineSignals<'a>(pub &'a Engine);

impl Signals for EngineSignals<'_> {
    fn channel(&self, node: NodeId, channel: &str) -> Option<f64> {
        self.0.channels(node)?.value(channel).map(f64::from)
    }

    fn param(&self, node: NodeId, param: &str, index: Option<usize>) -> Option<f64> {
        match index {
            Some(i) => self.0.param_component(node, param, i, false),
            None => self.0.param_number(node, param, false),
        }
    }
}

/// What the Stage plays, for Follow-Stage: [`EngineSignals`] with live
/// values, as Stage launches are live values of the layers' `target`
/// (A80). While following, the timeline's own cues launch nothing.
#[derive(Debug, Clone, Copy)]
struct StageSignals<'a>(&'a Engine);

impl Signals for StageSignals<'_> {
    fn channel(&self, node: NodeId, channel: &str) -> Option<f64> {
        EngineSignals(self.0).channel(node, channel)
    }

    fn param(&self, node: NodeId, param: &str, index: Option<usize>) -> Option<f64> {
        match index {
            Some(i) => self.0.param_component(node, param, i, true),
            None => self.0.param_number(node, param, true),
        }
    }
}

/// Gives `chase` what a Timecode In node's channels said at its last
/// cook, which was at local time `cooked_at`. The player ticks before the
/// frame's cook, so the channels are a frame old: taken as true now, the
/// playhead ran a frame behind the code and a single slow frame cost the
/// lock (audit R11). The node's `fps` goes with the reading: it is what
/// the chase counts a frame by.
fn code_reading(chase: &mut Chase, ch: &Channels, cooked_at: Option<f64>) {
    let (Some(at), Some(time)) = (cooked_at, ch.value("time")) else {
        return;
    };
    if ch.value("locked").is_some_and(|l| l > 0.5) {
        let fps = ch.value("fps").map_or(0.0, f64::from);
        chase.reading(f64::from(time), at, fps);
    }
}

/// A timeline driving an engine (see the module docs).
#[derive(Debug)]
pub struct Player {
    pub transport: Transport,
    timeline: Timeline,
    /// Per slot: the live value last given to the engine.
    applied: Vec<Option<Value>>,
    /// Per slot: a hand has its parameter ([`Self::hold`]).
    held: Vec<bool>,
    /// Offline: the time of the last frame rendered.
    rendered: Option<f64>,
    offline: bool,
    /// The Timecode In node chased (the document's `clock`).
    timecode_node: Option<NodeId>,
    /// The local time of the tick before this one: the engine cooked
    /// then, so that is when the chased node's channels were true.
    cooked_at: Option<f64>,
    /// Nodes to cook every frame: condition references and the Timecode
    /// In node.
    watched: Vec<NodeId>,
    /// How the playhead moved at the last tick.
    motion: Motion,
    /// Problems from the last edit a cue made.
    pub last_error: Option<String>,
    /// When set, the edits of fired cues wait here for the owner to commit
    /// ([`Self::hand_over_cue_edits`]) instead of being applied to the engine.
    cue_edits: Option<Vec<(String, Vec<Edit>)>>,
}

impl Player {
    /// A stopped player for `doc` on `engine`'s network, on the clock and
    /// in the Stage mode the document asks for.
    pub fn new(doc: TimelineDoc, engine: &Engine) -> Self {
        let mut transport = Transport::new(doc.length);
        transport.loop_region = doc.loop_region;
        transport.looping = doc.loop_region.is_some();
        let timeline = Timeline::bind(doc, engine.network(), engine.registry());
        Self {
            transport,
            applied: vec![None; timeline.slots().len()],
            held: vec![false; timeline.slots().len()],
            timeline,
            rendered: None,
            offline: false,
            timecode_node: None,
            cooked_at: None,
            watched: Vec::new(),
            motion: Motion::Still,
            last_error: None,
            cue_edits: None,
        }
        .configured()
    }

    fn configured(mut self) -> Self {
        self.configure();
        self
    }

    /// Takes the clock (internal, or chasing a Timecode In node with an
    /// offset) and the Stage mode from the document.
    fn configure(&mut self) {
        let doc = self.timeline.doc();
        let (follow, clock) = (doc.follow_stage, doc.clock);
        self.timeline.set_follow_stage(follow);
        let node = clock.map(|c| c.node);
        if node != self.timecode_node {
            self.transport.chase.reset();
        }
        self.transport.clock = match clock {
            Some(c) => {
                self.transport.chase.config.offset = c.offset;
                ClockSource::Timecode
            }
            None => ClockSource::Internal,
        };
        self.set_timecode_node(node);
    }

    fn rewatch(&mut self) {
        self.watched.clear();
        self.watched.extend_from_slice(self.timeline.watched());
        self.watched.extend(self.timecode_node);
    }

    /// Chase a Timecode In node's `time` channel while its `locked` channel
    /// is on (the node reads MTC or LTC on its own thread); `None` stops.
    /// Set from the document's `clock` (see `configure`).
    fn set_timecode_node(&mut self, node: Option<NodeId>) {
        self.timecode_node = node;
        self.rewatch();
    }

    pub fn timecode_node(&self) -> Option<NodeId> {
        self.timecode_node
    }

    /// Nodes the timeline reads, to cook with the frame (conditions'
    /// references, the chased Timecode In node): nothing else may need
    /// them.
    pub fn watched(&self) -> &[NodeId] {
        &self.watched
    }

    /// A player for offline renders: drive it with [`Self::render_at`].
    /// Offline, cues drive the Stage whatever the document's Stage mode
    /// (there is no performer to follow).
    pub fn offline(doc: TimelineDoc, engine: &Engine) -> Self {
        let mut p = Self::new(doc, engine);
        p.offline = true;
        p.timeline.set_edits_as_live(true);
        p.timeline.set_follow_stage(false);
        p
    }

    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    /// How the playhead moved at the last [`Self::tick`] (a launch the
    /// timeline followed the Stage to counts as a jump).
    pub fn motion(&self) -> Motion {
        self.motion
    }

    /// Fires the next manual cue on the next tick.
    pub fn go(&mut self) {
        self.timeline.go();
    }

    /// Replaces the document (after an edit, or when the network changed):
    /// values of parameters no longer driven are cleared, and while playing,
    /// cues before the playhead hold their values again (no edits repeat).
    /// The clock and Stage mode follow the new document.
    pub fn rebind(&mut self, doc: TimelineDoc, engine: &mut Engine) {
        self.transport.length = doc.length;
        self.transport.loop_region = doc.loop_region;
        let mut next = Timeline::bind(doc, engine.network(), engine.registry());
        next.set_edits_as_live(self.offline);
        let mut applied = vec![None; next.slots().len()];
        for (old, value) in self.timeline.slots().iter().zip(&mut self.applied) {
            let Some(value) = value.take() else { continue };
            match next
                .slots()
                .iter()
                .position(|s| s.node == old.node && s.param == old.param)
            {
                Some(i) => applied[i] = Some(value),
                None => {
                    engine.clear_live_if(old.node, &old.param, &value);
                }
            }
        }
        if self.transport.state() != PlayState::Stopped {
            next.chase(self.transport.time());
        }
        self.timeline = next;
        self.held = vec![false; applied.len()];
        self.applied = applied;
        self.configure();
        if self.offline {
            self.timeline.set_follow_stage(false);
        }
        self.apply(engine);
    }

    /// One app frame at local time `now` (seconds): moves the transport,
    /// fires cues (edits as one undo step per cue) and sets live values.
    pub fn tick(&mut self, engine: &mut Engine, now: f64) {
        if self.transport.clock == ClockSource::Timecode
            && let Some(node) = self.timecode_node
            && let Some(ch) = engine.channels(node)
        {
            code_reading(&mut self.transport.chase, ch, self.cooked_at);
        }
        self.cooked_at = Some(now);
        let motion = self.transport.advance(now);
        self.motion = motion;
        if self.transport.state() == PlayState::Stopped {
            self.clear(engine);
            return;
        }
        self.timeline.begin();
        match motion {
            Motion::Still => {}
            Motion::Forward {
                from,
                to,
                include_from,
            } => self.timeline.cross(from, to, include_from),
            Motion::Wrapped {
                from,
                end,
                start,
                to,
            } => {
                self.timeline.cross(from, end, false);
                self.timeline.rearm(start, end, true);
                self.timeline.cross(start, to, true);
            }
            Motion::Jumped { to, chase: true } => {
                self.timeline.chase(to);
            }
            Motion::Jumped { to, chase: false } => {
                self.timeline.rearm(to, f64::INFINITY, true);
            }
        }
        if self.timeline.follow_stage()
            && let Some(at) = self.timeline.observe_stage(&StageSignals(engine))
        {
            // The Stage launched this cue: the playhead goes to it, and
            // cues after it can fire again.
            self.timeline.rearm(at, f64::INFINITY, false);
            self.transport.relocate(at);
            self.motion = Motion::Jumped {
                to: at,
                chase: false,
            };
        }
        let t = self.transport.time();
        self.timeline.finish(t, &EngineSignals(engine));
        self.edit_fired(engine);
        self.timeline.evaluate(t, &EngineSignals(engine));
        self.apply(engine);
    }

    /// Offline: the timeline at time `t` for the frame about to cook.
    /// Frames rendered in order fire cues as crossed (conditions read the
    /// previous frame's channels); any other frame first fires every timed
    /// cue before it.
    pub fn render_at(&mut self, engine: &mut Engine, t: f64) {
        self.timeline.begin();
        match self.rendered {
            Some(prev) if t >= prev => self.timeline.cross(prev, t, false),
            _ => {
                self.timeline.chase(t);
            }
        }
        self.rendered = Some(t);
        self.timeline.finish(t, &EngineSignals(engine));
        self.timeline.evaluate(t, &EngineSignals(engine));
        self.apply(engine);
    }

    /// Keeps the timeline off `param` of `node` until [`Self::release`]: a
    /// take records what a hand does with it (`moves`). What the timeline
    /// set on it is cleared, unless another writer has set it since, so
    /// the hand's value shows: the stored one, or a controller's. Call it
    /// before [`Self::tick`]; allocates nothing.
    pub fn hold(&mut self, engine: &mut Engine, node: NodeId, param: &str) {
        for (s, slot) in self.timeline.slots().iter().enumerate() {
            if slot.node != node || slot.param != param {
                continue;
            }
            self.held[s] = true;
            if let Some(v) = self.applied[s].take() {
                engine.clear_live_if(slot.node, &slot.param, &v);
            }
        }
    }

    /// What the timeline has set on `param` of `node` and not cleared
    /// since: a live value there that differs is another writer's.
    pub fn applied(&self, node: NodeId, param: &str) -> Option<&Value> {
        self.timeline
            .slots()
            .iter()
            .zip(&self.applied)
            .find(|(slot, _)| slot.node == node && slot.param == param)
            .and_then(|(_, value)| value.as_ref())
    }

    /// The parameters the timeline has a value on now, and the value: a
    /// track or a live cue action plays there. Allocates nothing.
    pub fn holds(&self) -> impl Iterator<Item = (NodeId, &str, &Value)> {
        self.timeline
            .slots()
            .iter()
            .zip(&self.applied)
            .filter_map(|(slot, value)| Some((slot.node, slot.param.as_str(), value.as_ref()?)))
    }

    /// Every parameter held is the timeline's again from the next tick.
    pub fn release(&mut self) {
        self.held.fill(false);
    }

    /// Stops: clears every live value the timeline set and forgets fired
    /// cues. A value another writer (a mapping) set since stays.
    pub fn stop(&mut self, engine: &mut Engine) {
        self.transport.stop();
        self.clear(engine);
    }

    fn clear(&mut self, engine: &mut Engine) {
        for (slot, value) in self.timeline.slots().iter().zip(&mut self.applied) {
            if let Some(v) = value.take() {
                engine.clear_live_if(slot.node, &slot.param, &v);
            }
        }
        self.timeline.reset();
    }

    /// From now on the edits of fired cues are kept for
    /// [`Self::take_cue_edits`] and not applied to the engine: the app
    /// commits them to its document, where the undo history is (PRD A78).
    pub fn hand_over_cue_edits(&mut self) {
        self.cue_edits.get_or_insert_default();
    }

    /// The label and edits of each cue fired since the last call, oldest
    /// first: one undo step each. Empty unless
    /// [`Self::hand_over_cue_edits`] was called.
    pub fn take_cue_edits(&mut self) -> impl Iterator<Item = (String, Vec<Edit>)> + '_ {
        self.cue_edits.iter_mut().flat_map(|v| v.drain(..))
    }

    /// Edits for the cues fired this frame (live mode): one undo step each.
    fn edit_fired(&mut self, engine: &mut Engine) {
        if self.offline {
            return;
        }
        for k in 0..self.timeline.fired_now().len() {
            let i = self.timeline.fired_now()[k];
            let follow = self.timeline.follow_stage();
            let edits: Vec<Edit> = self
                .timeline
                .ops(i)
                .iter()
                .filter(|op| match op.kind {
                    OpKind::Set => true,
                    OpKind::Launch => !follow,
                    OpKind::Live => false,
                })
                .map(|op| Edit::SetParam {
                    node: op.node,
                    param: op.param.clone(),
                    value: Some(Param::constant(op.value.clone())),
                })
                .collect();
            if edits.is_empty() {
                continue;
            }
            let name = &self.timeline.doc().cues[i].name;
            let label = if name.is_empty() {
                "Cue".to_owned()
            } else {
                format!("Cue {name}")
            };
            if let Some(kept) = &mut self.cue_edits {
                kept.push((label, edits));
            } else if let Err(e) = engine.edit(&label, edits) {
                self.last_error = Some(format!("{label}: {e}"));
            }
        }
    }

    /// Gives the engine every slot's value; only changes are sent. A
    /// number or colour changing every frame allocates nothing.
    fn apply(&mut self, engine: &mut Engine) {
        for (s, slot) in self.timeline.slots().iter().enumerate() {
            if self.held[s] {
                continue;
            }
            let want = self.timeline.value(s);
            if want == self.applied[s].as_ref() {
                continue;
            }
            match (want, &mut self.applied[s]) {
                (Some(w), Some(a)) => {
                    engine.set_live(slot.node, &slot.param, Some(w));
                    assign_value(a, w);
                }
                (Some(w), a) => {
                    engine.set_live(slot.node, &slot.param, Some(w));
                    *a = Some(w.clone());
                }
                (None, a) => {
                    if let Some(prev) = a.take() {
                        engine.clear_live_if(slot.node, &slot.param, &prev);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chase::ChaseConfig;

    /// Frames as the app makes them: the player ticks, then the engine
    /// cooks at the same local time and the Timecode In node says where
    /// the code is then. The playhead is where the code is, not a frame
    /// behind, and a slow frame does not cost the lock.
    #[test]
    fn the_chase_is_on_the_code_and_keeps_its_lock_through_a_slow_frame() {
        let mut chase = Chase::new(ChaseConfig::default());
        let mut ch = Channels::default();
        let mut cooked_at = None;
        let mut now = 0.0;
        for frame in 0..24 {
            now += if frame == 12 { 0.08 } else { 1.0 / 60.0 };
            code_reading(&mut chase, &ch, cooked_at);
            // Two readings lock it; the first frame has none to give.
            if frame >= 3 {
                let at = chase
                    .position(now)
                    .unwrap_or_else(|| panic!("frame {frame}: {:?}", chase.state()));
                assert!((at - (100.0 + now)).abs() < 1e-3, "frame {frame}: {at}");
            }
            // The code runs in step with the local clock, 100 s ahead.
            ch.set_single(
                &["time", "fps", "locked"],
                &[(100.0 + now) as f32, 30.0, 1.0],
            );
            cooked_at = Some(now);
        }
        assert_eq!(chase.fps(), 30.0, "the code's own frame rate");

        // An unlocked node gives no readings.
        let mut chase = Chase::new(ChaseConfig::default());
        ch.set_single(&["time", "fps", "locked"], &[100.0, 30.0, 0.0]);
        for frame in 0..4 {
            code_reading(&mut chase, &ch, Some(f64::from(frame) / 60.0));
        }
        assert_eq!(chase.position(4.0 / 60.0), None);
    }
}
