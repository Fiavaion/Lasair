//! Recording what plays into a timeline (FR-T, PRD A98). A [`Recorder`]
//! reads a list of parameters each frame while the playhead moves and
//! keeps their changes with the playhead's time; [`write`] puts the
//! finished [`Take`] into a timeline document as step keys.
//!
//! The app records the Stage with it: the parameter is each layer's
//! `target`, so a recorded launch plays back as what a launch is, a live
//! value (A80), and a scrub shows the clips that played at that time. A
//! layer whose `target` follows a channel is read as the slot it played
//! (A103).
//!
//! What is recorded is what the parameters were, whoever set them: keys
//! already on the timeline play while a take runs and are part of it.

use lsr_core::graph::NodeId;
use lsr_format::timeline::{Interp, Key, TimelineDoc};

use crate::curve;
use crate::transport::Motion;

/// A parameter's value from playhead time `t` on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change {
    pub t: f64,
    pub node: NodeId,
    pub v: f64,
}

/// One run of the playhead over `[from, to]` while recording. Its first
/// changes, at `from`, are every parameter's value there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pass {
    pub from: f64,
    pub to: f64,
    /// Its changes in [`Take::changes`]: `first..end`.
    first: usize,
    end: usize,
}

/// What a [`Recorder`] recorded: one pass, and another after each wrap of
/// a loop and each jump of the playhead.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Take {
    passes: Vec<Pass>,
    changes: Vec<Change>,
}

impl Take {
    pub fn is_empty(&self) -> bool {
        self.passes.is_empty()
    }

    pub fn passes(&self) -> &[Pass] {
        &self.passes
    }

    /// The changes of `pass`, oldest first.
    pub fn changes(&self, pass: &Pass) -> &[Change] {
        &self.changes[pass.first..pass.end]
    }

    /// Whether `node`'s parameter was one value all through the take:
    /// nothing changed it, in a pass or between two.
    pub fn steady(&self, node: NodeId) -> bool {
        let mut values = self.changes.iter().filter(|c| c.node == node);
        let Some(first) = values.next() else {
            return true;
        };
        values.all(|c| c.v == first.v)
    }

    /// The latest time recorded.
    pub fn end(&self) -> f64 {
        self.passes.iter().map(|p| p.to).fold(0.0, f64::max)
    }
}

/// What a take holds before its buffers grow: [`PASSES`] passes (a
/// two-second loop makes them in 68 minutes), for each of them what every
/// parameter was at its start, and [`CHANGES`] changes beside.
const CHANGES: usize = 16384;
const PASSES: usize = 2048;
/// Parameters the buffers are sized for at most; a take over more of them
/// grows its buffers sooner.
const PARAMS: usize = 256;

/// See the module docs. A frame allocates nothing until a take holds more
/// than [`PASSES`] passes or, beside their starts, [`CHANGES`] changes;
/// from there its buffers double.
#[derive(Debug, Default)]
pub struct Recorder {
    armed: bool,
    take: Take,
    /// The take's last pass is still running.
    open: bool,
    /// What each parameter was at the frame before, whether or not the
    /// playhead moved: a pass begins with it, and with these parameters.
    last: Vec<(NodeId, f64)>,
    /// This frame's readings.
    now: Vec<(NodeId, f64)>,
    /// Changes after a pass's start, in this take.
    changed: usize,
}

impl Recorder {
    /// Starts a take: it records from the next frame the playhead moves.
    pub fn arm(&mut self) {
        self.arm_for(8);
    }

    /// [`Self::arm`] for a take that reads `params` parameters a frame:
    /// every pass begins with a change for each of them, and the buffers
    /// are sized for that.
    pub fn arm_for(&mut self, params: usize) {
        if self.armed {
            return;
        }
        *self = Self {
            armed: true,
            ..Self::default()
        };
        self.take.passes.reserve(PASSES);
        self.take
            .changes
            .reserve(CHANGES + PASSES * params.min(PARAMS));
        self.last.reserve(PARAMS);
        self.now.reserve(PARAMS);
    }

    pub fn armed(&self) -> bool {
        self.armed
    }

    /// The stretch of the pass being recorded.
    pub fn span(&self) -> Option<(f64, f64)> {
        let pass = self.take.passes.last().filter(|_| self.open)?;
        Some((pass.from, pass.to))
    }

    /// How many changes the take holds, not counting what the parameters
    /// were when a pass began.
    pub fn changed(&self) -> usize {
        self.changed
    }

    /// One frame: `motion` is how the playhead moved to where it is, and
    /// `read` gives each of `nodes`' parameter as it is now (a node named
    /// more than once is read once). Call it every
    /// frame while armed, also while the playhead stands still: what the
    /// parameters were at the frame before is where a pass begins, so a
    /// change made in a pass's first frame is at that frame's time.
    pub fn frame(
        &mut self,
        motion: Motion,
        nodes: impl IntoIterator<Item = NodeId>,
        read: impl Fn(NodeId) -> Option<f64>,
    ) {
        if !self.armed {
            return;
        }
        self.now.clear();
        for node in nodes {
            if self.now.iter().any(|n| n.0 == node) {
                continue;
            }
            if let Some(v) = read(node) {
                self.now.push((node, v));
            }
        }
        // A pass is over one set of parameters: with another set (a layer
        // came or went) it ends where it was, and the next begins there,
        // so that keys of a parameter no longer read stay.
        let same = self.now.len() == self.last.len()
            && self
                .now
                .iter()
                .all(|n| self.last.iter().any(|l| l.0 == n.0));
        let ended = self.take.passes.last().filter(|_| self.open).map(|p| p.to);
        if !same {
            self.close(None);
        }
        let to = match motion {
            // Paused in a pass: a change is at the time the playhead
            // stands at.
            Motion::Still => self.span().map(|(_, to)| to),
            // The pass ends where the playhead was; the next one begins
            // when it moves on from where it is now.
            Motion::Jumped { .. } => {
                self.close(None);
                None
            }
            Motion::Forward { from, to, .. } => {
                if !self.open {
                    // After another set of parameters, where that pass
                    // ended; with no reading from before, at this frame.
                    let from = match ended {
                        Some(ended) => ended,
                        None if self.last.is_empty() => to,
                        None => from,
                    };
                    self.begin(from);
                }
                Some(to)
            }
            Motion::Wrapped { end, start, to, .. } => {
                self.close(Some(end));
                self.begin(start);
                Some(to)
            }
        };
        if let (Some(to), Some(pass)) = (to, self.take.passes.last_mut()) {
            pass.to = to;
            for &(node, v) in &self.now {
                let before = self.last.iter().find(|l| l.0 == node).map(|l| l.1);
                if before.is_some_and(|b| b != v) {
                    self.changed += 1;
                    self.take.changes.push(Change { t: to, node, v });
                }
            }
            pass.end = self.take.changes.len();
        }
        std::mem::swap(&mut self.last, &mut self.now);
    }

    /// Begins a pass at `from` over this frame's parameters, each with
    /// the value it had at the frame before (its own, when it is new).
    fn begin(&mut self, from: f64) {
        let first = self.take.changes.len();
        for &(node, v) in &self.now {
            let v = self.last.iter().find(|l| l.0 == node).map_or(v, |l| l.1);
            self.take.changes.push(Change { t: from, node, v });
        }
        self.take.passes.push(Pass {
            from,
            to: from,
            first,
            end: self.take.changes.len(),
        });
        self.open = true;
    }

    /// Ends the running pass, at `to` when given. A pass over no time is
    /// dropped (a scrub while recording makes one per frame).
    fn close(&mut self, to: Option<f64>) {
        if !std::mem::take(&mut self.open) {
            return;
        }
        let Some(pass) = self.take.passes.last_mut() else {
            return;
        };
        if let Some(to) = to {
            pass.to = to;
        }
        if pass.to <= pass.from {
            self.take.changes.truncate(pass.first);
            self.take.passes.pop();
        }
    }

    /// Ends the take and hands it over.
    pub fn finish(&mut self) -> Take {
        self.close(None);
        std::mem::take(self).take
    }
}

/// [`write_except`] with no node left out.
pub fn write(take: &Take, param: &str, doc: &mut TimelineDoc) -> usize {
    write_except(take, param, doc, |_| false)
}

/// Puts `take` into `doc` as step keys on each node's `param`, pass by
/// pass in the order recorded, so a later pass over the same stretch
/// replaces the earlier one. A node `leave` names is left out: its track,
/// if it has one, stays as it is.
///
/// In a pass's stretch the track's old keys go and the recorded values
/// come, the first of them at the start of the stretch (a value the track
/// already has there is not written again). One frame after the stretch
/// the track plays again what it played there before: before the take,
/// or, where an earlier pass of the take ran over that time, in that pass.
/// A track that had no keys before the take keeps the take's last value.
/// The document grows to hold the take. Returns how many keys were
/// written.
pub fn write_except(
    take: &Take,
    param: &str,
    doc: &mut TimelineDoc,
    leave: impl Fn(NodeId) -> bool,
) -> usize {
    let frame = 1.0 / doc.fps.max(1.0);
    let length = doc.length.max(take.end().ceil());
    let before = doc.clone();
    let mut written = 0;
    let mut nodes: Vec<NodeId> = Vec::new();
    let mut keys: Vec<Key> = Vec::new();
    for (i, pass) in take.passes.iter().enumerate() {
        let changes = take.changes(pass);
        // An earlier pass ran over the end of this one (a loop).
        let inside = take.passes[..i]
            .iter()
            .any(|p| p.from <= pass.to && pass.to <= p.to);
        nodes.clear();
        for c in changes {
            if !nodes.contains(&c.node) && !leave(c.node) {
                nodes.push(c.node);
            }
        }
        for &node in &nodes {
            let track = doc.track_mut(node, param, None);
            track.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
            // What played at the end of the stretch.
            let resume = if inside {
                curve::sample(&track.keys, pass.to)
            } else {
                before
                    .track(node, param, None)
                    .and_then(|t| curve::sample(&t.keys, pass.to))
            };
            let later = track.keys.iter().find(|k| k.t > pass.to).map(|k| k.t);
            let mut now = track.keys.iter().rfind(|k| k.t < pass.from).map(|k| k.v);
            track.keys.retain(|k| k.t < pass.from || k.t > pass.to);
            keys.clear();
            for c in changes.iter().filter(|c| c.node == node) {
                if now == Some(c.v) {
                    continue;
                }
                now = Some(c.v);
                match keys.last_mut() {
                    Some(k) if k.t == c.t => k.v = c.v,
                    _ => keys.push(Key::new(c.t, c.v).with_interp(Interp::Step)),
                }
            }
            // Not where a key of the track's own takes over within the
            // frame, and not past the end of the timeline.
            let back = pass.to + frame;
            if let Some(old) = resume
                && now != Some(old)
                && later.is_none_or(|l| l > back)
                && back < length
            {
                keys.push(Key::new(back, old).with_interp(Interp::Step));
            }
            written += keys.len();
            let at = track.keys.partition_point(|k| k.t < pass.from);
            track.keys.splice(at..at, keys.drain(..));
        }
    }
    doc.length = length;
    doc.canonicalize();
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: NodeId = NodeId(1);
    const B: NodeId = NodeId(2);

    fn forward(from: f64, to: f64) -> Motion {
        Motion::Forward {
            from,
            to,
            include_from: false,
        }
    }

    /// Plays `frames` (motion, A's value, B's value) into a recorder.
    fn record(frames: &[(Motion, f64, f64)]) -> Take {
        let mut r = Recorder::default();
        r.arm();
        for (motion, a, b) in frames {
            r.frame(*motion, [A, B], |n| Some(if n == A { *a } else { *b }));
        }
        r.finish()
    }

    /// The keys of `node`'s `target` track as (time, value).
    fn keys(doc: &TimelineDoc, node: NodeId) -> Vec<(f64, f64)> {
        doc.track(node, "target", None)
            .map_or_else(Vec::new, |t| t.keys.iter().map(|k| (k.t, k.v)).collect())
    }

    #[test]
    fn a_take_is_the_state_at_its_start_and_every_change_after() {
        let take = record(&[
            (forward(2.0, 2.0), 0.0, -1.0),
            (forward(2.0, 2.5), 0.0, -1.0),
            (forward(2.5, 3.0), 1.0, -1.0),
            (forward(3.0, 3.5), 1.0, 2.0),
            (forward(3.5, 4.0), -1.0, 2.0),
        ]);
        assert_eq!(take.passes().len(), 1);
        assert_eq!((take.passes()[0].from, take.passes()[0].to), (2.0, 4.0));
        let mut doc = TimelineDoc::default();
        assert_eq!(write(&take, "target", &mut doc), 5);
        assert_eq!(keys(&doc, A), [(2.0, 0.0), (3.0, 1.0), (4.0, -1.0)]);
        assert_eq!(keys(&doc, B), [(2.0, -1.0), (3.5, 2.0)]);
        let track = doc.track(A, "target", None).unwrap();
        assert!(track.keys.iter().all(|k| k.interp == Interp::Step));
        // It plays back as recorded: each value from its frame on.
        for (t, a) in [(2.0, 0.0), (2.9, 0.0), (3.0, 1.0), (3.9, 1.0), (4.0, -1.0)] {
            assert_eq!(curve::sample(&track.keys, t), Some(a), "at {t}");
        }
    }

    #[test]
    fn the_recorder_counts_changes_and_shows_its_stretch() {
        let mut r = Recorder::default();
        r.frame(forward(0.0, 1.0), [A], |_| Some(0.0));
        assert_eq!(r.span(), None, "not armed: nothing is recorded");
        r.arm();
        assert!(r.armed());
        r.frame(Motion::Still, [A], |_| Some(0.0));
        assert_eq!(r.span(), None, "it waits for the playhead");
        r.frame(forward(1.0, 1.5), [A], |_| Some(0.0));
        r.frame(forward(1.5, 2.0), [A], |_| Some(3.0));
        assert_eq!(r.span(), Some((1.0, 2.0)));
        assert_eq!(r.changed(), 1, "the start is not a change");
        let take = r.finish();
        assert!(!r.armed());
        assert_eq!(take.end(), 2.0);
        assert!(r.finish().is_empty(), "the take was handed over");
    }

    #[test]
    fn a_take_between_old_keys_leaves_what_comes_after() {
        let mut doc = TimelineDoc::default();
        let track = doc.track_mut(A, "target", None);
        for (t, v) in [(0.0, 1.0), (6.0, 4.0), (20.0, 2.0)] {
            track.keys.push(Key::new(t, v).with_interp(Interp::Step));
        }
        // From 5 to 10 over the old keys: 1 at the start (as the track
        // plays), then 3; the old key at 6 is not part of what played.
        let take = record(&[
            (forward(5.0, 5.0), 1.0, 0.0),
            (forward(5.0, 7.0), 3.0, 0.0),
            (forward(7.0, 10.0), 3.0, 0.0),
        ]);
        write(&take, "target", &mut doc);
        let frame = 1.0 / doc.fps;
        assert_eq!(
            keys(&doc, A),
            [(0.0, 1.0), (7.0, 3.0), (10.0 + frame, 4.0), (20.0, 2.0)],
            "no key for the value it had; after the stretch the old value comes back"
        );
        assert_eq!(doc.length, 60.0, "long enough already");

        // Past the last key the track's last value held, and it holds
        // again after the stretch; the document grows to hold the take.
        let take = record(&[
            (forward(30.0, 30.0), 2.0, 0.0),
            (forward(30.0, 40.0), 5.0, 0.0),
            (forward(40.0, 70.5), 5.0, 0.0),
        ]);
        write(&take, "target", &mut doc);
        assert_eq!(
            keys(&doc, A)[3..],
            [(20.0, 2.0), (40.0, 5.0), (70.5 + frame, 2.0)]
        );
        assert_eq!(keys(&doc, B), [(5.0, 0.0)], "never changed: one key");
        assert_eq!(doc.length, 71.0);

        // A take that runs to the end of the timeline has nothing after it.
        let take = record(&[
            (forward(70.0, 70.0), 2.0, 0.0),
            (forward(70.0, 71.0), 6.0, 0.0),
        ]);
        write(&take, "target", &mut doc);
        assert_eq!(keys(&doc, A).last(), Some(&(71.0, 6.0)));
    }

    #[test]
    fn after_a_stretch_the_track_plays_what_it_played_before() {
        // One key long before: clip 1 from the start on.
        let mut doc = TimelineDoc::default();
        doc.track_mut(A, "target", None)
            .keys
            .push(Key::new(0.0, 1.0).with_interp(Interp::Step));
        let take = record(&[
            (forward(10.0, 10.0), 1.0, 0.0),
            (forward(10.0, 12.0), 3.0, 0.0),
            (forward(12.0, 20.0), 3.0, 0.0),
        ]);
        write(&take, "target", &mut doc);
        let frame = 1.0 / doc.fps;
        assert_eq!(
            keys(&doc, A),
            [(0.0, 1.0), (12.0, 3.0), (20.0 + frame, 1.0)]
        );
        // B had no track: it keeps what the take left it on.
        assert_eq!(keys(&doc, B), [(10.0, 0.0)]);
    }

    #[test]
    fn a_change_in_a_pass_s_first_frame_is_at_that_frame() {
        // Armed while playing: nothing was read before, so the pass
        // begins with this frame.
        let take = record(&[(forward(3.0, 3.5), 0.0, 0.0), (forward(3.5, 4.0), 1.0, 0.0)]);
        assert_eq!(take.passes()[0].from, 3.5);
        // After a jump: what was read at the jump is the state at the
        // start, and a launch in the first frame is one frame on.
        let jumped = Motion::Jumped {
            to: 10.0,
            chase: false,
        };
        let take = record(&[
            (forward(0.0, 0.0), 0.0, 0.0),
            (forward(0.0, 1.0), 0.0, 0.0),
            (jumped, 0.0, 0.0),
            (forward(10.0, 10.5), 5.0, 0.0),
            (forward(10.5, 11.0), 5.0, 0.0),
        ]);
        let mut doc = TimelineDoc::default();
        write(&take, "target", &mut doc);
        assert_eq!(keys(&doc, A), [(0.0, 0.0), (10.5, 5.0)]);
        assert_eq!(take.changes(&take.passes()[1])[0].t, 10.0);
    }

    /// A layer of a deck the Stage does not show that played one clip all
    /// through the take gets no track and keeps the one it has (A103).
    #[test]
    fn a_parameter_left_out_keeps_its_track() {
        let mut doc = TimelineDoc::default();
        let track = doc.track_mut(B, "target", None);
        for (t, v) in [(0.0, 5.0), (3.0, 9.0)] {
            track.keys.push(Key::new(t, v).with_interp(Interp::Step));
        }
        let before = doc.clone();
        let take = record(&[
            (forward(2.0, 2.0), 0.0, 6.0),
            (forward(2.0, 3.0), 1.0, 6.0),
            (forward(3.0, 4.0), 2.0, 6.0),
        ]);
        assert!(!take.steady(A) && take.steady(B));
        assert!(take.steady(NodeId(9)), "not in the take");
        let written = write_except(&take, "target", &mut doc, |n| take.steady(n));
        assert_eq!(keys(&doc, B), keys(&before, B), "also inside the stretch");
        assert_eq!(keys(&doc, A), [(2.0, 0.0), (3.0, 1.0), (4.0, 2.0)]);
        assert_eq!(written, 3);
        // A change between two passes is a change.
        let jumped = Motion::Jumped {
            to: 8.0,
            chase: false,
        };
        let take = record(&[
            (forward(0.0, 0.0), 0.0, 6.0),
            (forward(0.0, 1.0), 0.0, 6.0),
            (jumped, 0.0, 7.0),
            (forward(8.0, 9.0), 0.0, 7.0),
        ]);
        assert!(take.steady(A) && !take.steady(B));
    }

    /// A group's layer is in two decks' lists: it is one parameter.
    #[test]
    fn a_parameter_named_twice_is_read_once() {
        let mut r = Recorder::default();
        r.arm();
        r.frame(forward(0.0, 0.0), [A, B, A], |_| Some(0.0));
        r.frame(forward(0.0, 1.0), [A, B, A], |n| {
            Some(if n == A { 2.0 } else { 0.0 })
        });
        assert_eq!(r.changed(), 1);
        let take = r.finish();
        assert_eq!(take.passes().len(), 1);
        let changes: Vec<_> = take
            .changes(&take.passes()[0])
            .iter()
            .map(|c| (c.t, c.node, c.v))
            .collect();
        assert_eq!(changes, [(0.0, A, 0.0), (0.0, B, 0.0), (1.0, A, 2.0)]);
    }

    #[test]
    fn a_parameter_no_longer_read_keeps_its_later_keys() {
        let mut doc = TimelineDoc::default();
        let track = doc.track_mut(B, "target", None);
        for (t, v) in [(0.0, 0.0), (8.0, 4.0)] {
            track.keys.push(Key::new(t, v).with_interp(Interp::Step));
        }
        // B is read up to 5 s (then, say, it is unwired from its deck).
        let mut r = Recorder::default();
        r.arm();
        let zero = |_| Some(0.0);
        r.frame(forward(0.0, 0.0), [A, B], zero);
        r.frame(forward(0.0, 5.0), [A, B], zero);
        r.frame(forward(5.0, 6.0), [A], zero);
        r.frame(forward(6.0, 10.0), [A], |_| Some(1.0));
        let take = r.finish();
        let passes = take.passes();
        assert_eq!(passes.len(), 2, "another pass for another set");
        assert_eq!((passes[0].from, passes[0].to), (0.0, 5.0));
        assert_eq!((passes[1].from, passes[1].to), (5.0, 10.0));
        write(&take, "target", &mut doc);
        assert_eq!(keys(&doc, B), [(0.0, 0.0), (8.0, 4.0)]);
        assert_eq!(keys(&doc, A), [(0.0, 0.0), (10.0, 1.0)]);
    }

    #[test]
    fn the_last_pass_of_a_loop_is_what_stays() {
        let wrapped = Motion::Wrapped {
            from: 7.5,
            end: 8.0,
            start: 4.0,
            to: 4.25,
        };
        let take = record(&[
            (forward(4.0, 4.0), 0.0, 0.0),
            (forward(4.0, 6.0), 1.0, 0.0),
            (forward(6.0, 7.5), 1.0, 0.0),
            // Over the loop's end: clip 1 plays on into the second pass.
            (wrapped, 1.0, 0.0),
            (forward(4.25, 5.0), 2.0, 7.0),
            (forward(5.0, 5.5), 2.0, 7.0),
        ]);
        let passes = take.passes();
        assert_eq!(passes.len(), 2);
        assert_eq!((passes[0].from, passes[0].to), (4.0, 8.0));
        assert_eq!((passes[1].from, passes[1].to), (4.0, 5.5));
        let mut doc = TimelineDoc::default();
        write(&take, "target", &mut doc);
        // The second pass replaced the first up to where it got to; the
        // first pass's 1 from 6 on is still there, one frame after it.
        let frame = 1.0 / doc.fps;
        assert_eq!(
            keys(&doc, A),
            [(4.0, 1.0), (5.0, 2.0), (5.5 + frame, 0.0), (6.0, 1.0)]
        );
        // So is a first pass that had no key after it: B was 0 all loop.
        assert_eq!(keys(&doc, B), [(4.0, 0.0), (5.0, 7.0), (5.5 + frame, 0.0)]);
    }

    #[test]
    fn a_jump_ends_a_pass_and_a_pause_does_not() {
        let jumped = Motion::Jumped {
            to: 20.0,
            chase: false,
        };
        let take = record(&[
            (forward(0.0, 0.0), 0.0, 0.0),
            (forward(0.0, 1.0), 0.0, 0.0),
            // Paused: launched meanwhile, at the time the playhead stands at.
            (Motion::Still, 1.0, 0.0),
            (Motion::Still, 1.0, 0.0),
            (forward(1.0, 1.5), 1.0, 0.0),
            (jumped, 1.0, 0.0),
            (forward(20.0, 20.5), 1.0, 0.0),
            (forward(20.5, 21.0), 2.0, 0.0),
            // A scrub: passes over no time leave nothing.
            (jumped, 2.0, 0.0),
            (forward(20.0, 20.0), 2.0, 0.0),
            (jumped, 2.0, 0.0),
        ]);
        let passes = take.passes();
        assert_eq!(passes.len(), 2, "{passes:?}");
        assert_eq!((passes[0].from, passes[0].to), (0.0, 1.5));
        assert_eq!((passes[1].from, passes[1].to), (20.0, 21.0));
        let mut doc = TimelineDoc::default();
        write(&take, "target", &mut doc);
        assert_eq!(keys(&doc, A), [(0.0, 0.0), (1.0, 1.0), (21.0, 2.0)]);
        assert_eq!(keys(&doc, B), [(0.0, 0.0)]);
    }
}
