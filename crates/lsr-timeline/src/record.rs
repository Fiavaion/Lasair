//! Recording what plays into a timeline (FR-T, PRD A98). A [`Recorder`]
//! reads a list of parameters each frame while the playhead moves and
//! keeps their changes with the playhead's time; [`write`] puts the
//! finished [`Take`] into a timeline document as step keys.
//!
//! The app records the Stage with it: the parameter is each layer's
//! `target`, so a recorded launch plays back as what a launch is, a live
//! value (A80), and a scrub shows the clips that played at that time.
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

    /// The latest time recorded.
    pub fn end(&self) -> f64 {
        self.passes.iter().map(|p| p.to).fold(0.0, f64::max)
    }
}

/// Changes a take holds before its buffer grows: a set of an hour with a
/// launch every few seconds.
const RESERVE: usize = 1024;

/// See the module docs. One frame allocates nothing until a take holds
/// more than [`RESERVE`] changes.
#[derive(Debug, Default)]
pub struct Recorder {
    armed: bool,
    take: Take,
    /// The take's last pass is still running.
    open: bool,
    /// What each parameter was when last read in this pass.
    last: Vec<(NodeId, f64)>,
    /// Changes after a pass's start, in this take.
    changed: usize,
}

impl Recorder {
    /// Starts a take: it records from the next frame the playhead moves.
    pub fn arm(&mut self) {
        if self.armed {
            return;
        }
        *self = Self {
            armed: true,
            ..Self::default()
        };
        self.take.passes.reserve(16);
        self.take.changes.reserve(RESERVE);
        self.last.reserve(64);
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
    /// `read` gives each of `nodes`' parameter as it is now.
    pub fn frame(
        &mut self,
        motion: Motion,
        nodes: impl IntoIterator<Item = NodeId>,
        read: impl Fn(NodeId) -> Option<f64>,
    ) {
        if !self.armed {
            return;
        }
        // Whether this frame begins a pass, and where the playhead is.
        let (begins, to) = match motion {
            Motion::Still => return,
            Motion::Forward { from, to, .. } => {
                let begins = !self.open;
                if begins {
                    self.begin(from);
                }
                (begins, to)
            }
            Motion::Wrapped { end, start, to, .. } => {
                self.close(Some(end));
                self.begin(start);
                (true, to)
            }
            // The pass ends where the playhead was; the next one begins
            // when it moves on from where it is now.
            Motion::Jumped { .. } => {
                self.close(None);
                return;
            }
        };
        let Some(pass) = self.take.passes.last_mut() else {
            return;
        };
        // What a pass finds in its first frame is its state at the start.
        let at = if begins { pass.from } else { to };
        pass.to = to;
        for node in nodes {
            let Some(v) = read(node) else { continue };
            match self.last.iter_mut().find(|l| l.0 == node) {
                Some(l) if l.1 == v => continue,
                Some(l) => {
                    l.1 = v;
                    self.changed += 1;
                }
                // New to the pass (its start, or a node added since).
                None => self.last.push((node, v)),
            }
            self.take.changes.push(Change { t: at, node, v });
        }
        pass.end = self.take.changes.len();
    }

    fn begin(&mut self, from: f64) {
        let first = self.take.changes.len();
        self.take.passes.push(Pass {
            from,
            to: from,
            first,
            end: first,
        });
        self.last.clear();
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

/// Puts `take` into `doc` as step keys on each node's `param`, pass by
/// pass in the order recorded, so a later pass over the same stretch
/// replaces the earlier one. In a pass's stretch the track's old keys go
/// and the recorded values come, the first of them at the start of the
/// stretch; where the track has keys after the stretch, what played there
/// plays again from one frame after it. A value the track already has at
/// that time is not written again. The document grows to hold the take.
/// Returns how many keys were written.
pub fn write(take: &Take, param: &str, doc: &mut TimelineDoc) -> usize {
    let frame = 1.0 / doc.fps.max(1.0);
    let mut written = 0;
    let mut nodes: Vec<NodeId> = Vec::new();
    let mut keys: Vec<Key> = Vec::new();
    for pass in &take.passes {
        let changes = take.changes(pass);
        nodes.clear();
        for c in changes {
            if !nodes.contains(&c.node) {
                nodes.push(c.node);
            }
        }
        for &node in &nodes {
            let track = doc.track_mut(node, param, None);
            track.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
            // What the old keys played at the end of the stretch, when
            // there are keys after it to go on to.
            let later = track.keys.iter().find(|k| k.t > pass.to).map(|k| k.t);
            let resume = later.and_then(|_| curve::sample(&track.keys, pass.to));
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
            if let (Some(old), Some(later)) = (resume, later)
                && now != Some(old)
                && later > pass.to + frame
            {
                keys.push(Key::new(pass.to + frame, old).with_interp(Interp::Step));
            }
            written += keys.len();
            let at = track.keys.partition_point(|k| k.t < pass.from);
            track.keys.splice(at..at, keys.drain(..));
        }
    }
    doc.length = doc.length.max(take.end().ceil());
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

        // With nothing after the stretch, what was played last stays.
        let take = record(&[
            (forward(30.0, 30.0), 2.0, 0.0),
            (forward(30.0, 70.5), 5.0, 0.0),
        ]);
        write(&take, "target", &mut doc);
        assert_eq!(keys(&doc, A).last(), Some(&(70.5, 5.0)));
        assert_eq!(doc.length, 71.0, "the document grows to hold the take");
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
            (forward(4.25, 5.0), 2.0, 0.0),
            (forward(5.0, 5.5), 2.0, 0.0),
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
            // Paused: launched meanwhile, written when the playhead moves.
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
        assert_eq!(keys(&doc, A), [(0.0, 0.0), (1.5, 1.0), (21.0, 2.0)]);
        assert_eq!(keys(&doc, B), [(0.0, 0.0)]);
    }
}
