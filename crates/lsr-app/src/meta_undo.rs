//! Undo for the project's timeline and mappings, which live outside the
//! engine (`ProjectState::meta`), in one order with the engine's node
//! edits.
//!
//! Each step holds what it reverts to (the mappings, the timeline or
//! both) and a stamp from `lsr_core::history::next_stamp`, the counter the
//! engine's steps take theirs from. Undo runs whichever history holds the
//! newest step; redo the one holding the oldest undone step. A new step in
//! either history discards the redo steps of both.
//!
//! The panels report their changes at explicit points (no per-frame
//! comparison of documents): the Timeline panel when it writes its
//! document to the project, the Mappings window and learn when they change
//! the mappings. One gesture (a drag, typing in one field) is one step:
//! changes with the same [`Gesture`] merge until the pointer is released
//! and no text field has focus.

use crate::session::Session;
use lsr_core::history::next_stamp;
use lsr_format::{Mappings, Project, TimelineDoc};

use crate::project::ProjectState;

/// A continuous gesture: what is being edited, and which item (an ID or
/// index). Changes with the same gesture merge into one step until sealed.
pub type Gesture = (&'static str, u64);

/// One undoable step: the parts it puts back.
#[derive(Debug, Clone, PartialEq)]
struct Step {
    label: &'static str,
    stamp: u64,
    mappings: Option<Mappings>,
    timeline: Option<Option<TimelineDoc>>,
    merge: Option<Gesture>,
}

/// The timeline and mappings history of the open project.
#[derive(Debug)]
pub struct MetaHistory {
    undo: Vec<Step>,
    redo: Vec<Step>,
    limit: usize,
    /// The mappings as of the last recorded change, undo or redo: what a
    /// new mappings step reverts to (the window edits them in place).
    mappings: Mappings,
    /// The project (`ProjectState::opened`) this history belongs to.
    opened: Option<u64>,
    /// Bumped whenever the timeline is replaced from here (undo, redo,
    /// merge): the Timeline panel then reloads its document.
    timeline_restored: u64,
    /// The newest stamp accounted for: an engine step newer than this is a
    /// new edit, which discards this history's redo steps.
    seen: u64,
    /// A step was added here: the engine's redo steps go.
    clear_engine_redo: bool,
}

impl Default for MetaHistory {
    fn default() -> Self {
        // As many steps as the engine keeps (`History::default`).
        Self::with_limit(1000)
    }
}

/// Which history the next undo or redo runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Engine,
    Meta,
}

/// Undo runs the newer of the two steps.
fn newer(engine: Option<u64>, meta: Option<u64>) -> Option<Which> {
    match (engine, meta) {
        (Some(e), Some(m)) => Some(if m > e { Which::Meta } else { Which::Engine }),
        (Some(_), None) => Some(Which::Engine),
        (None, Some(_)) => Some(Which::Meta),
        (None, None) => None,
    }
}

/// Redo runs the older of the two undone steps (the last one undone).
fn older(engine: Option<u64>, meta: Option<u64>) -> Option<Which> {
    match (engine, meta) {
        (Some(e), Some(m)) => Some(if m < e { Which::Meta } else { Which::Engine }),
        (e, m) => newer(e, m),
    }
}

impl MetaHistory {
    /// Keeps at most `limit` undo steps (oldest dropped first).
    pub fn with_limit(limit: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            limit: limit.max(1),
            mappings: Mappings::default(),
            opened: None,
            timeline_restored: 0,
            seen: 0,
            clear_engine_redo: false,
        }
    }

    /// Starts afresh when another project is opened or created. A few
    /// integer compares while the project stays the same.
    pub fn follow(&mut self, opened: u64, mappings: &Mappings) {
        if self.opened == Some(opened) {
            return;
        }
        self.opened = Some(opened);
        self.undo.clear();
        self.redo.clear();
        self.mappings.clone_from(mappings);
        self.clear_engine_redo = false;
    }

    /// Counts timeline replacements made here (see the field).
    pub fn timeline_restored(&self) -> u64 {
        self.timeline_restored
    }

    /// Whether a change with `gesture` merges into the newest step.
    fn merges(&self, gesture: Option<Gesture>) -> bool {
        gesture.is_some()
            && self.redo.is_empty()
            && self.undo.last().is_some_and(|s| s.merge == gesture)
    }

    fn push(
        &mut self,
        label: &'static str,
        merge: Option<Gesture>,
        mappings: Option<Mappings>,
        timeline: Option<Option<TimelineDoc>>,
    ) {
        let stamp = next_stamp();
        self.undo.push(Step {
            label,
            stamp,
            mappings,
            timeline,
            merge,
        });
        if self.undo.len() > self.limit {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.new_step(stamp);
    }

    /// A step was added or a gesture went on (`stamp` is now the newest).
    fn new_step(&mut self, stamp: u64) {
        self.seen = stamp;
        self.clear_engine_redo = true;
    }

    /// The mappings were changed (in place) to `now`. Called by the
    /// Mappings window and learn on the frame they change something.
    pub fn mappings_changed(
        &mut self,
        label: &'static str,
        gesture: Option<Gesture>,
        now: &Mappings,
    ) {
        if *now == self.mappings {
            return;
        }
        if self.merges(gesture) {
            self.mappings.clone_from(now);
            self.touch();
            return;
        }
        let before = std::mem::replace(&mut self.mappings, now.clone());
        self.push(label, gesture, Some(before), None);
    }

    /// The timeline changed from `before` to `now`. Called by the
    /// Timeline panel when it writes an edited document to the project.
    pub fn timeline_changed(
        &mut self,
        label: &'static str,
        gesture: Option<Gesture>,
        before: Option<TimelineDoc>,
        now: &Option<TimelineDoc>,
    ) {
        if before == *now {
            return;
        }
        if self.merges(gesture) {
            self.touch();
            return;
        }
        self.push(label, gesture, None, Some(before));
    }

    /// A merged change: the newest step again, with a fresh stamp.
    fn touch(&mut self) {
        let stamp = next_stamp();
        if let Some(s) = self.undo.last_mut() {
            s.stamp = stamp;
        }
        self.new_step(stamp);
    }

    /// Replaces the project's mappings and timeline as one step (Merge).
    /// Parts that do not change are not part of the step.
    pub fn replace(
        &mut self,
        label: &'static str,
        meta: &mut Project,
        mappings: Mappings,
        timeline: Option<TimelineDoc>,
    ) {
        let maps =
            (meta.mappings != mappings).then(|| std::mem::replace(&mut meta.mappings, mappings));
        let tl =
            (meta.timeline != timeline).then(|| std::mem::replace(&mut meta.timeline, timeline));
        if maps.is_none() && tl.is_none() {
            return;
        }
        if tl.is_some() {
            self.timeline_restored += 1;
        }
        self.mappings.clone_from(&meta.mappings);
        self.push(label, None, maps, tl);
    }

    /// Ends the current gesture: the next change is a new step.
    pub fn seal(&mut self) {
        if let Some(s) = self.undo.last_mut() {
            s.merge = None;
        }
    }

    /// Once per frame, after the panels: seals a gesture once the pointer
    /// is up and no text field has focus, and keeps the two histories'
    /// redo in step. A few compares while nothing is edited.
    pub fn end_frame(&mut self, ctx: &egui::Context, engine: &mut Session) {
        if self.undo.last().is_some_and(|s| s.merge.is_some())
            && !ctx.input(|i| i.pointer.any_down())
            && !ctx.text_edit_focused()
        {
            self.seal();
        }
        self.sync(engine);
    }

    /// A new engine step discards this history's redo; a new step here
    /// discards the engine's.
    fn sync(&mut self, engine: &mut Session) {
        if let Some(s) = engine.history().undo_stamp()
            && s > self.seen
        {
            self.seen = s;
            self.redo.clear();
        }
        if std::mem::take(&mut self.clear_engine_redo) {
            engine.clear_redo();
        }
    }

    /// Moves the newest step of `undo` (or `redo`) to the other stack,
    /// putting back what it holds and keeping what it replaces.
    fn swap(&mut self, undoing: bool, meta: &mut Project) -> bool {
        let from = if undoing {
            &mut self.undo
        } else {
            &mut self.redo
        };
        let Some(mut step) = from.pop() else {
            return false;
        };
        if let Some(m) = &mut step.mappings {
            std::mem::swap(m, &mut meta.mappings);
            self.mappings.clone_from(&meta.mappings);
        }
        if let Some(t) = &mut step.timeline {
            std::mem::swap(t, &mut meta.timeline);
            self.timeline_restored += 1;
        }
        step.merge = None;
        if undoing {
            self.redo.push(step);
        } else {
            self.undo.push(step);
        }
        true
    }

    /// Undoes the newest step of this history alone.
    fn undo_meta(&mut self, meta: &mut Project) -> bool {
        self.swap(true, meta)
    }

    /// Redoes the last step undone in this history alone.
    fn redo_meta(&mut self, meta: &mut Project) -> bool {
        self.swap(false, meta)
    }

    /// Undoes the newest step, the engine's or this history's.
    pub fn undo(&mut self, engine: &mut Session, project: &mut ProjectState) -> bool {
        self.follow(project.opened, &project.meta.mappings);
        self.sync(engine);
        match newer(
            engine.history().undo_stamp(),
            self.undo.last().map(|s| s.stamp),
        ) {
            Some(Which::Engine) => engine.undo().unwrap_or(false),
            Some(Which::Meta) => self.undo_meta(&mut project.meta),
            None => false,
        }
    }

    /// Redoes the last step undone, the engine's or this history's.
    pub fn redo(&mut self, engine: &mut Session, project: &mut ProjectState) -> bool {
        self.follow(project.opened, &project.meta.mappings);
        self.sync(engine);
        match older(
            engine.history().redo_stamp(),
            self.redo.last().map(|s| s.stamp),
        ) {
            Some(Which::Engine) => engine.redo().unwrap_or(false),
            Some(Which::Meta) => self.redo_meta(&mut project.meta),
            None => false,
        }
    }

    /// Labels of the steps [`Self::undo`] and [`Self::redo`] would run.
    pub fn labels<'a>(&'a self, engine: Option<&'a Session>) -> (Option<&'a str>, Option<&'a str>) {
        let h = engine.map(Session::history);
        let (mu, mr) = (self.undo.last(), self.redo.last());
        let undo = match newer(h.and_then(|h| h.undo_stamp()), mu.map(|s| s.stamp)) {
            Some(Which::Engine) => h.and_then(|h| h.undo_label()),
            Some(Which::Meta) => mu.map(|s| s.label),
            None => None,
        };
        let redo = match older(h.and_then(|h| h.redo_stamp()), mr.map(|s| s.stamp)) {
            Some(Which::Engine) => h.and_then(|h| h.redo_label()),
            Some(Which::Meta) => mr.map(|s| s.label),
            None => None,
        };
        (undo, redo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsr_core::graph::{Edit, NodeId};
    use lsr_format::mappings::{Source, Target};
    use lsr_format::timeline::{Cue, Marker};

    fn osc_map(maps: &mut Mappings, address: &str) -> u64 {
        maps.add(
            Source::Osc {
                address: address.into(),
                arg: 0,
            },
            Target {
                node: NodeId(0),
                param: "gain".into(),
                component: None,
            },
            [0.0, 1.0],
        )
    }

    type DocEdit = Box<dyn FnOnce(&mut TimelineDoc)>;

    /// A history following a fresh project.
    fn fresh(meta: &Project) -> MetaHistory {
        let mut h = MetaHistory::default();
        h.follow(1, &meta.mappings);
        h
    }

    /// What the Timeline panel does: edit its document, then write it to
    /// the project and report the change.
    fn timeline_edit(
        h: &mut MetaHistory,
        meta: &mut Project,
        label: &'static str,
        gesture: Option<Gesture>,
        f: impl FnOnce(&mut TimelineDoc),
    ) {
        let mut doc = meta.timeline.clone().unwrap_or_default();
        f(&mut doc);
        doc.canonicalize();
        let before = meta.timeline.replace(doc);
        h.timeline_changed(label, gesture, before, &meta.timeline);
    }

    /// Add, edit and delete of mappings, and of timeline tracks, keys,
    /// markers and cues, are one undo step each, redone by redo.
    #[test]
    fn each_edit_is_one_step() {
        let mut meta = Project::new("show");
        let mut h = fresh(&meta);
        let mut states = vec![meta.clone()];
        let mut labels = Vec::new();

        // Mappings: add, edit, delete.
        let id = osc_map(&mut meta.mappings, "/a");
        h.mappings_changed("Learn mapping", None, &meta.mappings);
        states.push(meta.clone());
        labels.push("Learn mapping");
        meta.mappings.mappings[0].pickup = !meta.mappings.mappings[0].pickup;
        h.mappings_changed("Edit mapping pick-up", None, &meta.mappings);
        states.push(meta.clone());
        labels.push("Edit mapping pick-up");
        meta.mappings.remove(id);
        h.mappings_changed("Delete mapping", None, &meta.mappings);
        states.push(meta.clone());
        labels.push("Delete mapping");

        // Timeline: add a key (and its track), move it, add a second,
        // change one, delete one, delete the track; markers and cues.
        let node = NodeId(3);
        let edits: Vec<(&'static str, DocEdit)> = vec![
            (
                "Add key",
                Box::new(move |d| {
                    d.track_mut(node, "gain", None).set_key(1.0, 0.5);
                }),
            ),
            ("Move key", Box::new(|d| d.tracks[0].keys[0].t = 2.0)),
            (
                "Add key",
                Box::new(move |d| {
                    d.track_mut(node, "gain", None).set_key(4.0, 1.0);
                }),
            ),
            ("Edit key", Box::new(|d| d.tracks[0].keys[1].v = 0.25)),
            (
                "Delete key",
                Box::new(|d| {
                    d.tracks[0].keys.remove(0);
                }),
            ),
            (
                "Delete track",
                Box::new(|d| {
                    d.tracks.remove(0);
                }),
            ),
            (
                "Add marker",
                Box::new(|d| {
                    let id = d.next_id();
                    d.markers.push(Marker {
                        id,
                        t: 1.0,
                        name: "m".into(),
                    });
                }),
            ),
            (
                "Add cue",
                Box::new(|d| {
                    let id = d.next_id();
                    d.cues.push(Cue {
                        id,
                        name: "c".into(),
                        t: Some(1.0),
                        when: None,
                        actions: Vec::new(),
                    });
                }),
            ),
            ("Move cue", Box::new(|d| d.cues[0].t = Some(3.0))),
            (
                "Delete cue",
                Box::new(|d| {
                    d.cues.remove(0);
                }),
            ),
        ];
        for (label, f) in edits {
            timeline_edit(&mut h, &mut meta, label, None, f);
            assert_ne!(Some(&meta), states.last(), "{label} changed something");
            states.push(meta.clone());
            labels.push(label);
        }

        // Back one step at a time to the start, and forward again.
        for i in (0..labels.len()).rev() {
            assert_eq!(h.labels(None).0, Some(labels[i]));
            assert!(h.undo_meta(&mut meta));
            assert_eq!(meta, states[i], "undo {}", labels[i]);
        }
        assert!(!h.undo_meta(&mut meta));
        for (i, label) in labels.iter().enumerate() {
            assert_eq!(h.labels(None).1, Some(*label));
            assert!(h.redo_meta(&mut meta));
            assert_eq!(meta, states[i + 1], "redo {label}");
        }
        assert!(!h.redo_meta(&mut meta));
        assert_eq!(
            h.timeline_restored(),
            2 * 10,
            "the panel reloads after each"
        );
    }

    /// A drag, or typing in one field, is one step: changes with the same
    /// gesture merge until sealed; another gesture, or the same one after
    /// the pointer was released, is a new step.
    #[test]
    fn one_gesture_is_one_step() {
        let mut meta = Project::new("show");
        let mut h = fresh(&meta);
        osc_map(&mut meta.mappings, "/a");
        h.mappings_changed("Learn mapping", None, &meta.mappings);
        let learned = meta.clone();
        let id = meta.mappings.mappings[0].id;
        for x in [0.1, 0.2, 0.3, 0.4] {
            meta.mappings.mappings[0].output[1] = x;
            h.mappings_changed(
                "Edit mapping range",
                Some(("map range", id)),
                &meta.mappings,
            );
        }
        h.seal();
        let dragged = meta.clone();
        meta.mappings.mappings[0].output[1] = 0.9;
        h.mappings_changed(
            "Edit mapping range",
            Some(("map range", id)),
            &meta.mappings,
        );

        // A key dragged across many frames.
        timeline_edit(&mut h, &mut meta, "Add key", None, |d| {
            d.track_mut(NodeId(1), "gain", None).set_key(1.0, 0.5);
        });
        let keyed = meta.clone();
        for t in [1.5, 2.0, 2.5, 3.0] {
            timeline_edit(&mut h, &mut meta, "Move key", Some(("move key", 0)), |d| {
                d.tracks[0].keys[0].t = t;
            });
        }
        // A frame of the drag that changes nothing makes no step.
        timeline_edit(&mut h, &mut meta, "Move key", Some(("move key", 0)), |_| {});
        assert_eq!(meta.timeline.as_ref().unwrap().tracks[0].keys[0].t, 3.0);

        assert_eq!(h.labels(None).0, Some("Move key"));
        h.undo_meta(&mut meta);
        assert_eq!(meta, keyed, "the whole drag in one step");
        h.undo_meta(&mut meta);
        h.undo_meta(&mut meta);
        assert_eq!(meta, dragged, "the second drag alone");
        h.undo_meta(&mut meta);
        assert_eq!(meta, learned, "the first drag in one step");
        h.undo_meta(&mut meta);
        assert!(meta.mappings.mappings.is_empty());
        assert!(!h.undo_meta(&mut meta));
    }

    /// Opening another project starts afresh; Merge is one step for both
    /// parts.
    #[test]
    fn opening_clears_and_merge_is_one_step() {
        let mut meta = Project::new("show");
        let mut h = fresh(&meta);
        osc_map(&mut meta.mappings, "/a");
        h.mappings_changed("Learn mapping", None, &meta.mappings);
        h.follow(1, &meta.mappings);
        assert_eq!(h.labels(None).0, Some("Learn mapping"), "same project");
        h.follow(2, &meta.mappings);
        assert_eq!(h.labels(None), (None, None), "another project");

        let before = meta.clone();
        let mut theirs = meta.mappings.clone();
        osc_map(&mut theirs, "/b");
        let tl = TimelineDoc {
            length: 30.0,
            ..Default::default()
        };
        let restored = h.timeline_restored();
        h.replace("Merge", &mut meta, theirs.clone(), Some(tl.clone()));
        assert_eq!(meta.mappings, theirs);
        assert_eq!(meta.timeline, Some(tl.clone()));
        assert_eq!(h.timeline_restored(), restored + 1, "the panel reloads");
        h.undo_meta(&mut meta);
        assert_eq!(meta, before, "one step reverts both");
        // Nothing different: no step.
        h.redo_meta(&mut meta);
        h.replace("Merge", &mut meta, theirs, Some(tl));
        h.undo_meta(&mut meta);
        assert_eq!(meta, before);
        assert!(!h.undo_meta(&mut meta));
    }

    fn add_node(e: &mut Session) -> NodeId {
        let id = e.alloc_id();
        e.edit(
            "Add node",
            [Edit::AddNode {
                node: lsr_core::graph::Node::new(id, "img.constant", "constant1"),
            }],
        )
        .unwrap();
        id
    }

    fn move_node(e: &mut Session, id: NodeId, x: f32) {
        e.edit(
            "Move",
            [Edit::Move {
                node: id,
                pos: [x, 0.0],
            }],
        )
        .unwrap();
    }

    /// Interleaved with node edits, undo goes back in the true reverse
    /// order and redo forward again; a new edit of either kind after an
    /// undo discards the redo steps of both.
    #[test]
    fn one_order_with_node_edits() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let mut p = ProjectState::untitled(e.network());
        let mut h = MetaHistory::default();
        h.follow(p.opened, &p.meta.mappings);
        let pos = |e: &Session, id| e.network().node(id).unwrap().pos[0];
        let maps = |p: &ProjectState| p.meta.mappings.mappings.len();

        let id = add_node(&mut e); // node 1
        osc_map(&mut p.meta.mappings, "/a"); // mapping 1
        h.mappings_changed("Learn mapping", None, &p.meta.mappings);
        move_node(&mut e, id, 5.0); // node 2
        osc_map(&mut p.meta.mappings, "/b"); // mapping 2
        h.mappings_changed("Learn mapping", None, &p.meta.mappings);
        assert_eq!(h.labels(Some(&e)).0, Some("Learn mapping"));

        assert!(h.undo(&mut e, &mut p));
        assert_eq!((maps(&p), pos(&e, id)), (1, 5.0));
        assert_eq!(h.labels(Some(&e)), (Some("Move"), Some("Learn mapping")));
        assert!(h.undo(&mut e, &mut p));
        assert_eq!((maps(&p), pos(&e, id)), (1, 0.0));
        assert!(h.undo(&mut e, &mut p));
        assert_eq!(maps(&p), 0);
        assert!(e.network().node(id).is_some());
        assert_eq!(
            h.labels(Some(&e)),
            (Some("Add node"), Some("Learn mapping"))
        );
        assert!(h.undo(&mut e, &mut p));
        assert!(e.network().node(id).is_none());
        assert!(!h.undo(&mut e, &mut p));

        assert!(h.redo(&mut e, &mut p));
        assert!(e.network().node(id).is_some());
        assert_eq!(maps(&p), 0);
        assert!(h.redo(&mut e, &mut p));
        assert_eq!((maps(&p), pos(&e, id)), (1, 0.0));
        assert!(h.redo(&mut e, &mut p));
        assert_eq!((maps(&p), pos(&e, id)), (1, 5.0));
        assert!(h.redo(&mut e, &mut p));
        assert_eq!(maps(&p), 2);
        assert!(!h.redo(&mut e, &mut p));

        // Undo a mapping and a move, then a new mapping: both redos go.
        h.undo(&mut e, &mut p);
        h.undo(&mut e, &mut p);
        osc_map(&mut p.meta.mappings, "/c");
        h.mappings_changed("Learn mapping", None, &p.meta.mappings);
        assert!(!h.redo(&mut e, &mut p), "no redo after a new mapping");
        assert!(!e.history().can_redo());
        assert_eq!((maps(&p), pos(&e, id)), (2, 0.0));

        // Undo the mapping and the move, then a node edit: both redos go.
        h.undo(&mut e, &mut p);
        assert_eq!(maps(&p), 1);
        move_node(&mut e, id, 9.0);
        assert!(!h.redo(&mut e, &mut p), "no redo after a node edit");
        assert_eq!((maps(&p), pos(&e, id)), (1, 9.0));
    }
}
