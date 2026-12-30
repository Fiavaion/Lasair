//! The open project as the editor holds it (PRD A78,
//! `docs/design/engine-thread.md`).
//!
//! A [`Session`] is two things. The **document** is the network, its undo
//! history and the operator registry: every panel reads and edits it, and
//! it never waits for a cook. The **show** ([`Show`]) owns the engine,
//! which cooks a copy of that network; the copy follows the document edit
//! by edit ([`Command::Apply`]) and keeps no history of its own.
//!
//! What the engine cooked comes back in the show's report, refilled after
//! each cook: errors, status lines, timings, channels, tables and
//! expression values. Panels read that, never the engine, so what they
//! show is as of the last cook. A parameter "as the node reads it" is
//! worked out here from the document's network and the report's values.
//!
//! A project with Packs (PRD A40) is cooked flattened: the document keeps
//! the network as written, with a Pack instance as one node, and the show
//! is sent that network with every instance expanded. After each change
//! the document is flattened again and the show gets the edits between the
//! two flat networks; inner IDs do not move, so operators keep their
//! state. What is read back for an instance is read from the nodes inside
//! it. A project without Packs is sent as it is, edit for edit.
//!
//! A change to the Packs themselves (one added from the Palette, Make
//! Pack, an update) replaces the network and the Packs together
//! ([`Session::change_project`]). Such a step keeps what it replaced and
//! sits in one undo order with the edit steps ([`Steps`]).
//!
//! The canvas can be inside a Pack ([`Session::enter`]): it then shows and
//! edits the Pack's own network ([`Session::canvas`]), and an edit there
//! is such a whole-document step. Everything else keeps reading the
//! project's network ([`Session::network`]). What is read back is asked
//! for by a node's ID in the cooked network ([`Session::cooked_id`]).
//!
//! The methods carry the names the engine has, so a panel reads the same
//! whichever side answers: document methods first in this file, then what
//! the engine is told, then what is read back.

use std::path::{Path, PathBuf};

use lsr_core::cook::CookStat;
use lsr_core::expr::ExprValue;
use lsr_core::graph::{CommentId, Edit, Network, NodeId};
use lsr_core::history::{History, next_stamp};
use lsr_core::pack::{Flat, PackDef, PackError, PackSet};
use lsr_core::registry::Registry;
use lsr_gpu::engine::{Channels, Dat, Engine, EngineConfig, EngineError, LiveValues, OpLibrary};
use lsr_gpu::report::Report;

use crate::control_run::{ControlCommand, ControlReport};
use crate::panel_run::{PanelCommand, PanelReport};
use crate::record::{RecordCommand, RecordReport};
use crate::show::{Command, Event, Show, ShowReport, TimelineReport, TransportCommand};
use crate::show_thread::Remote;
use crate::stage_run::{StageCommand, StageReport};
use crate::viewer::{Mode, Picture};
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
    /// The project's Packs: the instances in `net` are of these.
    packs: PackSet,
    /// `net` with every instance expanded, as the show has it. `None`
    /// without Packs: the show then has `net` itself.
    flat: Option<Flat>,
    /// The steps that replaced the network and the Packs together, and
    /// those undone: each holds what it puts back.
    whole_undo: Vec<Whole>,
    whole_redo: Vec<Whole>,
}

/// A step that replaced the network and the Packs: what undoing it (or,
/// once undone, redoing it) puts back.
#[derive(Debug)]
struct Whole {
    label: String,
    /// From the counter the edit steps take theirs from.
    stamp: u64,
    net: Network,
    packs: PackSet,
    /// A later step with the same key merges into this one while it is the
    /// newest and unsealed (a drag inside a Pack).
    merge: Option<String>,
    /// An unlock: instances went to copies of their Packs with the same
    /// nodes, so a canvas inside one stays there when this is undone or
    /// redone.
    unlock: bool,
}

/// A parameter inside a Pack that a translated document names, and the
/// promoted parameter of the document it stands for.
type Back = ((NodeId, String), (NodeId, String));

/// What the documents translated for the show named inside Packs
/// (`lsr_format::cooked`), by the command that carried each: a result the
/// show reports is in the terms of the document it had then, which a later
/// change to a Pack may have made different from today's.
#[derive(Debug, Default)]
struct Translated {
    /// Oldest first: the command's number ([`Session::send`]) and the
    /// parameters its document named inside Packs.
    sent: Vec<(u64, Vec<Back>)>,
}

impl Translated {
    /// A document went with command `at`; the show has carried out `done`
    /// commands, and what it had before the last document it has is no
    /// longer needed.
    fn record(&mut self, at: u64, back: Vec<Back>, done: u64) {
        let keep = self.sent.iter().rposition(|(n, _)| *n <= done);
        self.sent.drain(..keep.unwrap_or(0));
        self.sent.push((at, back));
    }

    /// What the document named that the show had when it had carried out
    /// `commands` commands.
    fn at(&self, commands: u64) -> &[Back] {
        self.sent
            .iter()
            .rev()
            .find(|(n, _)| *n <= commands)
            .map_or(&[], |(_, back)| back)
    }
}

/// The parameter of the document that `param` of `node` stands for.
fn written_as<'a>(back: &'a [Back], node: NodeId, param: &str) -> Option<(NodeId, &'a str)> {
    back.iter()
        .find(|((n, p), _)| *n == node && p == param)
        .map(|(_, (instance, promoted))| (*instance, promoted.as_str()))
}

/// The entry for `param` of `node`, if a promoted parameter drives it.
fn back_of(flat: &Flat, node: NodeId, param: &str) -> Option<Back> {
    let (instance, promoted) = flat.origin(node, param)?;
    Some(((node, param.to_owned()), (instance, promoted.to_owned())))
}

/// One step of the canvas into a Pack.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Level {
    /// The instance entered, by its ID in the network around it.
    instance: NodeId,
    /// The Pack it is an instance of.
    pack: String,
}

/// As many of these steps are kept: each holds a copy of the network.
const WHOLE_LIMIT: usize = 100;

/// The document's undo steps in one order: the network's edit steps and
/// the steps that replaced the network and the Packs together. Undo runs
/// the newest, redo the last one undone.
#[derive(Clone, Copy)]
pub struct Steps<'a> {
    edits: &'a History,
    undo: Option<&'a Whole>,
    redo: Option<&'a Whole>,
}

impl<'a> Steps<'a> {
    /// The whole-document step an undo would run, if that is the newest.
    fn whole_undo(self) -> Option<&'a Whole> {
        self.undo
            .filter(|w| self.edits.undo_stamp().is_none_or(|s| w.stamp > s))
    }

    /// The whole-document step a redo would run.
    fn whole_redo(self) -> Option<&'a Whole> {
        self.redo
            .filter(|w| self.edits.redo_stamp().is_none_or(|s| w.stamp < s))
    }

    #[cfg(test)]
    pub fn can_undo(self) -> bool {
        self.undo.is_some() || self.edits.can_undo()
    }

    pub fn can_redo(self) -> bool {
        self.redo.is_some() || self.edits.can_redo()
    }

    pub fn undo_label(self) -> Option<&'a str> {
        match self.whole_undo() {
            Some(w) => Some(&w.label),
            None => self.edits.undo_label(),
        }
    }

    pub fn redo_label(self) -> Option<&'a str> {
        match self.whole_redo() {
            Some(w) => Some(&w.label),
            None => self.edits.redo_label(),
        }
    }

    pub fn undo_stamp(self) -> Option<u64> {
        self.whole_undo()
            .map(|w| w.stamp)
            .or(self.edits.undo_stamp())
    }

    pub fn redo_stamp(self) -> Option<u64> {
        self.whole_redo()
            .map(|w| w.stamp)
            .or(self.edits.redo_stamp())
    }

    /// Whether the step an undo would run set `param` of `node`.
    pub fn undo_step_sets(self, node: NodeId, param: &str) -> bool {
        self.whole_undo().is_none() && self.edits.undo_step_sets(node, param)
    }
}

/// The Pack types and the expanded network of a document, `None` without
/// Packs; or why it cannot be cooked.
fn expand(
    base: &Registry,
    net: &Network,
    packs: &PackSet,
) -> Result<Option<(Registry, Flat)>, PackError> {
    if packs.is_empty() {
        return Ok(None);
    }
    let full = packs.register(base)?;
    let flat = packs.flatten(net, &full)?;
    Ok(Some((full, flat)))
}

/// Where the show runs.
enum Link {
    /// Here, one frame for each [`Session::run_frame`]: tests, and a
    /// session whose show has no thread (yet).
    Inline(Box<Show>),
    /// On its own thread ([`Session::on_thread`]).
    Thread(Box<Remote>),
}

/// The document and the show that follows it (see the module docs).
pub struct Session {
    doc: Document,
    /// The operator types the engine has a copy of, sent again whenever
    /// this one changes: everything but the project's Packs.
    registry: Registry,
    /// `registry` and one type for each of the project's Packs: what the
    /// document is checked against. `None` without Packs (then `registry`
    /// is), with [`Registry::version`] of the `registry` it was made from.
    full: Option<(Registry, u64)>,
    /// [`Registry::version`] of the copy the engine has.
    sent_registry: u64,
    /// Implementations registered since the engine was last sent any.
    staged: OpLibrary,
    /// What the engine was told last.
    project_dir: Option<PathBuf>,
    config: EngineConfig,
    /// How many commands were sent to the show ([`Self::done`]).
    sent: u64,
    /// The last [`Command::Load`] sent, by that count: reports made before
    /// the show carried it out are about another network.
    load_sent: u64,
    /// The show's events not yet asked for ([`Self::take_cue_edits`],
    /// [`Self::take_stage_takes`]).
    events: Vec<Event>,
    /// The last Record Stage command sent ([`Self::taking`]).
    take_sent: u64,
    /// The last Stage command sent ([`Self::stage_settled`]).
    stage_sent: u64,
    /// The last Panel command sent ([`Self::panel_settled`]).
    panel_sent: u64,
    /// What each widget was last set to and by which command
    /// ([`Self::panel_pending`]).
    panel_set: Vec<(NodeId, Value, u64)>,
    /// The last Record command sent ([`Self::record_settled`]).
    record_sent: u64,
    /// The viewer settings the show has.
    viewer: Option<(Mode, f32)>,
    /// Whether the show was told to make clip pictures.
    clip_pictures: bool,
    /// What the show was last told to cook every frame ([`Command::View`]).
    view: (Option<NodeId>, Vec<NodeId>),
    /// [`ShowReport::cooked`] when [`Self::run_frame`] last looked.
    cooked_seen: u64,
    /// What is read while the show's report is about another network.
    blank: ShowReport,
    /// The show's frame count when [`Self::show_alive`] last saw it move,
    /// and when that was.
    beat: (u64, std::time::Instant),
    /// The document revision at which the whole document was last resent
    /// ([`Self::resync`]).
    resent: Option<u64>,
    /// The Packs the canvas is inside, outermost first ([`Self::enter`]).
    scope: Vec<Level>,
    /// The instances of `scope`: the path [`Self::cooked_id`] names by.
    scope_path: Vec<NodeId>,
    /// IDs given out by [`Self::alloc_here`] inside a Pack stay below this.
    scope_next: u64,
    /// See [`Self::scope_serial`].
    scope_serial: u64,
    /// See [`Self::expansion`].
    expansion: u64,
    /// What the timeline last given to the show names that a Pack does
    /// not promote ([`Self::timeline_problems`]).
    unplayed: Vec<String>,
    /// What the mappings and the timelines given to the show named inside
    /// Packs.
    mapped: Translated,
    played: Translated,
    link: Link,
}

impl Session {
    /// A session whose document starts as `engine`'s network. The engine
    /// must not be edited behind the session's back after this.
    pub fn new(engine: Engine) -> Self {
        let registry = engine.registry().clone();
        Self {
            doc: Document {
                net: engine.network().clone(),
                ..Document::default()
            },
            sent_registry: registry.version(),
            registry,
            full: None,
            staged: OpLibrary::default(),
            project_dir: engine.project_dir().map(Path::to_owned),
            config: engine.config(),
            sent: 0,
            load_sent: 0,
            events: Vec::new(),
            take_sent: 0,
            stage_sent: 0,
            panel_sent: 0,
            panel_set: Vec::new(),
            record_sent: 0,
            viewer: None,
            clip_pictures: false,
            view: (None, Vec::new()),
            cooked_seen: 0,
            blank: ShowReport::default(),
            beat: (0, std::time::Instant::now()),
            resent: None,
            scope: Vec::new(),
            scope_path: Vec::new(),
            scope_next: 0,
            scope_serial: 0,
            expansion: 0,
            unplayed: Vec::new(),
            mapped: Translated::default(),
            played: Translated::default(),
            link: Link::Inline(Box::new(Show::new(engine))),
        }
    }

    /// Moves the show to a thread of its own, where it runs a frame every
    /// display refresh (or as its first output window's display takes
    /// them), timed from `start`, whatever this thread does. `wake` is called there when a report has something
    /// new. If the thread cannot be started the show stays here and runs a
    /// frame for each [`Self::run_frame`], as before.
    pub fn on_thread(self, start: std::time::Instant, wake: impl Fn() + Send + 'static) -> Self {
        let link = match self.link {
            Link::Inline(show) => match Remote::start(show, start, wake) {
                Ok(remote) => Link::Thread(Box::new(remote)),
                Err((show, e)) => {
                    log::error!("the show has no thread of its own: {e}");
                    Link::Inline(show)
                }
            },
            thread @ Link::Thread(_) => thread,
        };
        Self { link, ..self }
    }

    /// The show's last report as it is, whatever network it is about.
    fn raw_report(&self) -> &ShowReport {
        match &self.link {
            Link::Inline(show) => show.report(),
            Link::Thread(remote) => remote.report(),
        }
    }

    /// The show's thread ended on its own (it panicked): nothing runs any
    /// more. The document is whole and can be saved.
    pub fn show_stopped(&self) -> bool {
        match &self.link {
            Link::Inline(_) => false,
            Link::Thread(remote) => remote.stopped(),
        }
    }

    /// Whether the show still makes frames: its thread runs and its frame
    /// count moved since this was last asked, or stood still for less
    /// than two seconds (an idle show makes a frame every
    /// [`crate::show_thread::IDLE`]). A show stuck in a cook is not alive,
    /// and the heartbeat stops for it as for a frozen editor (FR-H2). The
    /// count is the show's own, so an editor that was itself held up for
    /// seconds still finds a healthy show alive.
    pub fn show_alive(&mut self) -> bool {
        const STILL: std::time::Duration = std::time::Duration::from_secs(2);
        match &self.link {
            Link::Inline(_) => true,
            Link::Thread(remote) => {
                let beats = remote.beats();
                if beats != self.beat.0 {
                    self.beat = (beats, std::time::Instant::now());
                }
                !remote.stopped() && self.beat.1.elapsed() < STILL
            }
        }
    }

    /// The show's thread, if it has one, for a source of input to wake it
    /// with [`std::thread::Thread::unpark`] when something arrives.
    pub fn show_waker(&self) -> Option<std::thread::Thread> {
        match &self.link {
            Link::Inline(_) => None,
            Link::Thread(remote) => remote.waker(),
        }
    }

    // The document.

    pub fn network(&self) -> &Network {
        &self.doc.net
    }

    pub fn history(&self) -> Steps<'_> {
        Steps {
            edits: &self.doc.history,
            undo: self.doc.whole_undo.last(),
            redo: self.doc.whole_redo.last(),
        }
    }

    /// Reserves an ID for a node about to be added with [`Edit::AddNode`].
    pub fn alloc_id(&mut self) -> NodeId {
        self.doc.net.alloc_id()
    }

    /// Reserves an ID for a new comment box.
    #[cfg(test)]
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
            self.full.as_ref().map_or(&self.registry, |f| &f.0),
            label,
            edits.iter().cloned(),
        )?;
        self.committed(edits)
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
            self.full.as_ref().map_or(&self.registry, |f| &f.0),
            label,
            key,
            edits.iter().cloned(),
        )?;
        self.committed(edits)
    }

    /// After a step was committed: the show follows. A network that can no
    /// longer be expanded (Packs nested too deep, or too many nodes
    /// inside them) is refused: the step is taken back, all of it if it
    /// had merged with the one before.
    fn committed(&mut self, edits: Vec<Edit>) -> Result<(), EngineError> {
        if let Err(e) = self.changed(edits) {
            let registry = self.full.as_ref().map_or(&self.registry, |f| &f.0);
            let _ = self.doc.history.undo(&mut self.doc.net, registry);
            self.doc.history.clear_redo();
            // The step may have merged with earlier ones of its gesture,
            // which the show had followed: it follows the document back.
            self.restored(Vec::new());
            return Err(e.into());
        }
        // A new step: nothing undone can be redone, and a whole-document
        // step older than an edit step that was dropped goes with it.
        self.doc.whole_redo.clear();
        let forgotten = self.doc.history.forgotten();
        if self
            .doc
            .whole_undo
            .first()
            .is_some_and(|w| w.stamp < forgotten)
        {
            self.doc.whole_undo.retain(|w| w.stamp > forgotten);
        }
        Ok(())
    }

    /// Changes the network and the project's Packs together, as one undo
    /// step: `change` is given copies of both and the operator types
    /// without the Packs'. Nothing changes if it fails, or if what it made
    /// is not a valid network of those Packs that can be expanded.
    pub fn change_project<T>(
        &mut self,
        label: &str,
        change: impl FnOnce(&mut Network, &mut PackSet, &Registry) -> Result<T, String>,
    ) -> Result<T, String> {
        self.replace(label, None, change)
    }

    /// What [`Self::change_project`] would return, with nothing changed:
    /// `change` runs on copies, and what it makes is checked the same way.
    pub fn preview_project<T>(
        &self,
        change: impl FnOnce(&mut Network, &mut PackSet, &Registry) -> Result<T, String>,
    ) -> Result<T, String> {
        let (mut net, mut packs) = (self.doc.net.clone(), self.doc.packs.clone());
        let out = change(&mut net, &mut packs, &self.registry)?;
        let expanded = expand(&self.registry, &net, &packs).map_err(|e| e.to_string())?;
        let checked = expanded.as_ref().map_or(&self.registry, |e| &e.0);
        net.validated(checked).map_err(|e| e.to_string())?;
        Ok(out)
    }

    /// [`Self::change_project`]; with `merge`, the step joins the one
    /// before while that has the same key, is the newest step and has not
    /// been sealed.
    fn replace<T>(
        &mut self,
        label: &str,
        merge: Option<&str>,
        change: impl FnOnce(&mut Network, &mut PackSet, &Registry) -> Result<T, String>,
    ) -> Result<T, String> {
        let (mut net, mut packs) = (self.doc.net.clone(), self.doc.packs.clone());
        let out = change(&mut net, &mut packs, &self.registry)?;
        let expanded = expand(&self.registry, &net, &packs).map_err(|e| e.to_string())?;
        let checked = expanded.as_ref().map_or(&self.registry, |e| &e.0);
        let net = net.validated(checked).map_err(|e| e.to_string())?;
        let before = self.cooked();
        let merging = merge.is_some()
            && !self.history().can_redo()
            && self
                .history()
                .whole_undo()
                .is_some_and(|w| w.merge.as_deref() == merge);
        if merging {
            // The gesture goes on: its step keeps what it had replaced.
            self.doc.net = net;
            self.doc.packs = packs;
            if let Some(step) = self.doc.whole_undo.last_mut() {
                step.stamp = next_stamp();
            }
        } else {
            self.doc.whole_undo.push(Whole {
                label: label.to_owned(),
                stamp: next_stamp(),
                net: std::mem::replace(&mut self.doc.net, net),
                packs: std::mem::replace(&mut self.doc.packs, packs),
                merge: merge.map(str::to_owned),
                unlock: false,
            });
            if self.doc.whole_undo.len() > WHOLE_LIMIT {
                let dropped = self.doc.whole_undo.remove(0);
                self.doc.history.forget_before(dropped.stamp);
            }
            self.doc.whole_redo.clear();
            self.doc.history.clear_redo();
            self.doc.history.seal();
        }
        self.expanded(expanded, &before);
        Ok(out)
    }

    /// The document was replaced: its Pack types and expanded network are
    /// these, and the show follows from the network it had, `before`.
    fn expanded(&mut self, expanded: Option<(Registry, Flat)>, before: &Network) {
        let (full, flat) = expanded.unzip();
        self.full = full.map(|f| (f, self.registry.version()));
        let alike = match (&self.doc.flat, &flat) {
            (None, None) => true,
            (Some(old), Some(new)) => new.drives_alike(old),
            _ => false,
        };
        if !alike {
            self.expansion += 1;
        }
        self.doc.flat = flat;
        self.doc.revision += 1;
        let after = self.doc.flat.as_ref().map_or(&self.doc.net, |f| &f.network);
        let edits = lsr_format::diff::edits_between(before, after);
        if !edits.is_empty() {
            self.send(Command::Apply(edits));
        }
        self.fix_scope();
    }

    /// Undoes (or redoes) the newest whole-document step: what it holds
    /// and the document change places.
    fn swap_whole(&mut self, undoing: bool) -> Result<bool, EngineError> {
        let from = if undoing {
            &mut self.doc.whole_undo
        } else {
            &mut self.doc.whole_redo
        };
        let Some(mut step) = from.pop() else {
            return Ok(false);
        };
        // It was expanded before; if it cannot be now (an operator type a
        // Pack is made of went away), the step stays where it was.
        let expanded = match expand(&self.registry, &step.net, &step.packs) {
            Ok(expanded) => expanded,
            Err(e) => {
                from.push(step);
                return Err(e.into());
            }
        };
        let before = self.cooked();
        std::mem::swap(&mut step.net, &mut self.doc.net);
        std::mem::swap(&mut step.packs, &mut self.doc.packs);
        step.merge = None;
        let path = step.unlock.then(|| self.scope_path.clone());
        if undoing {
            self.doc.whole_redo.push(step);
        } else {
            self.doc.whole_undo.push(step);
        }
        self.doc.history.seal();
        self.expanded(expanded, &before);
        self.enter_again(path.as_deref().unwrap_or_default());
        Ok(true)
    }

    /// Ends the current gesture (see [`Self::edit_coalesced`]).
    pub fn seal_history(&mut self) {
        self.doc.history.seal();
        if let Some(step) = self.doc.whole_undo.last_mut() {
            step.merge = None;
        }
    }

    // The canvas: the project's network, or the inside of a Pack.

    /// The network the canvas shows and edits: the project's, or the
    /// inside of the Pack entered ([`Self::enter`]). Node IDs of a Pack's
    /// network mean something only there.
    pub fn canvas(&self) -> &Network {
        self.inside().map_or(&self.doc.net, |def| &def.network)
    }

    /// The Pack the canvas is inside, if any.
    pub fn inside(&self) -> Option<&PackDef> {
        self.scope
            .last()
            .and_then(|level| self.doc.packs.get(&level.pack))
    }

    /// How many Packs deep the canvas is: 0 in the project's network.
    pub fn depth(&self) -> usize {
        self.scope.len()
    }

    /// The Packs entered, outermost first: the name of each instance and
    /// its Pack.
    pub fn entered(&self) -> Vec<(&str, &PackDef)> {
        let mut net = &self.doc.net;
        let mut out = Vec::with_capacity(self.scope.len());
        for level in &self.scope {
            let (Some(node), Some(def)) =
                (net.node(level.instance), self.doc.packs.get(&level.pack))
            else {
                break;
            };
            out.push((node.name.as_str(), def));
            net = &def.network;
        }
        out
    }

    /// Makes the canvas the inside of Pack instance `instance` of the
    /// network it shows now. False if that node is not one.
    pub fn enter(&mut self, instance: NodeId) -> bool {
        let Some(def) = self
            .canvas()
            .node(instance)
            .and_then(|n| self.doc.packs.for_type(&n.type_id))
        else {
            return false;
        };
        let pack = def.name.clone();
        self.scope.push(Level { instance, pack });
        self.scope_moved();
        true
    }

    /// Goes back inside the instances of `path` that a change of their
    /// Packs made the canvas leave ([`Self::fix_scope`]).
    fn enter_again(&mut self, path: &[NodeId]) {
        for instance in path.iter().skip(self.depth()) {
            if !self.enter(*instance) {
                break;
            }
        }
    }

    /// Leaves Packs until the canvas is `depth` deep (0: the project's
    /// network).
    pub fn leave_to(&mut self, depth: usize) {
        if depth < self.scope.len() {
            self.scope.truncate(depth);
            self.scope_moved();
        }
    }

    fn scope_moved(&mut self) {
        self.scope_path.clear();
        self.scope_path
            .extend(self.scope.iter().map(|l| l.instance));
        self.scope_next = 0;
        self.scope_serial += 1;
        self.seal_history();
        self.doc.revision += 1;
    }

    /// Counts the times the canvas went to another network (a Pack was
    /// entered or left, by the user, an undo or a load): node IDs kept
    /// from before mean other nodes.
    pub fn scope_serial(&self) -> u64 {
        self.scope_serial
    }

    /// Leaves the Packs that are no longer there after a change: the
    /// instance was removed, or it is of another Pack now.
    fn fix_scope(&mut self) {
        let mut net = &self.doc.net;
        let mut keep = 0;
        for level in &self.scope {
            let def = net
                .node(level.instance)
                .and_then(|n| self.doc.packs.for_type(&n.type_id))
                .filter(|def| def.name == level.pack);
            let Some(def) = def else {
                break;
            };
            net = &def.network;
            keep += 1;
        }
        self.leave_to(keep);
    }

    /// The ID node `node` of the canvas has in the cooked network: what
    /// the methods that read results back take (errors, timings, channels,
    /// values, the viewed node). In the project's network it is the node's
    /// own ID.
    pub fn cooked_id(&self, node: NodeId) -> NodeId {
        lsr_core::pack::cooked_id(&self.scope_path, node)
    }

    /// What the node with this cooked ID is called: `flash1/clock` inside
    /// a Pack. `None` if nothing cooks under it.
    pub fn display(&self, id: NodeId) -> Option<String> {
        if let Some(node) = self.doc.net.node(id) {
            return Some(node.name.clone());
        }
        let flat = self.doc.flat.as_ref()?;
        flat.view(id).map(|_| flat.display(id))
    }

    /// [`Self::alloc_id`] for the canvas.
    pub fn alloc_here(&mut self) -> NodeId {
        let Some(def) = self.inside() else {
            return self.alloc_id();
        };
        // An edit that uses the ID moves the Pack's own counter; until
        // then this one keeps the IDs given out apart.
        let id = def.network.peek_id().0.max(self.scope_next);
        self.scope_next = id + 1;
        NodeId(id)
    }

    /// [`Self::alloc_comment_id`] for the canvas.
    pub fn alloc_comment_here(&mut self) -> CommentId {
        CommentId(self.alloc_here().0)
    }

    /// [`Self::edit`] for the canvas. Inside a Pack the edits change the
    /// Pack, and so every instance of it; a locked Pack refuses them.
    pub fn edit_here(
        &mut self,
        label: &str,
        edits: impl IntoIterator<Item = Edit>,
    ) -> Result<(), EngineError> {
        match self.scope.last() {
            None => self.edit(label, edits),
            Some(level) => {
                let pack = level.pack.clone();
                self.edit_pack(&pack, label, None, edits.into_iter().collect())
            }
        }
    }

    /// [`Self::edit_coalesced`] for the canvas.
    pub fn edit_here_coalesced(
        &mut self,
        label: &str,
        key: &str,
        edits: impl IntoIterator<Item = Edit>,
    ) -> Result<(), EngineError> {
        match self.scope.last() {
            None => self.edit_coalesced(label, key, edits),
            Some(level) => {
                let pack = level.pack.clone();
                self.edit_pack(&pack, label, Some(key), edits.into_iter().collect())
            }
        }
    }

    fn edit_pack(
        &mut self,
        pack: &str,
        label: &str,
        merge: Option<&str>,
        edits: Vec<Edit>,
    ) -> Result<(), EngineError> {
        let mut refused = None;
        let done = self.replace(label, merge, |_, packs, base| {
            packs.edit(pack, base, edits).map(drop).map_err(|e| {
                let text = e.to_string();
                refused = Some(e);
                text
            })
        });
        match (done, refused) {
            (Ok(()), _) => Ok(()),
            (Err(_), Some(e)) => Err(e.into()),
            (Err(text), None) => Err(PackError::Network(text).into()),
        }
    }

    /// The Packs [`Self::unlock_entered`] would copy, outermost first and
    /// the one the canvas is inside last. Empty unless that one is locked.
    pub fn unlocks(&self) -> Vec<&PackDef> {
        if !self.inside().is_some_and(|def| def.locked) {
            return Vec::new();
        }
        self.doc
            .packs
            .unlocks(&self.doc.net, &self.scope_path)
            .unwrap_or_default()
    }

    /// Gives the instance the canvas is inside its own unlocked copy of a
    /// locked Pack, and stays inside it. A locked Pack around it is copied
    /// too, in the same step ([`PackSet::unlock`]).
    pub fn unlock_entered(&mut self) -> Result<(), String> {
        let Some(level) = self.scope.last() else {
            return Err("Go inside a Pack to unlock it.".into());
        };
        let label = format!("unlock {}", level.pack);
        let path = self.scope_path.clone();
        self.change_project(&label, |net, packs, base| {
            packs.unlock(net, &path, base).map_err(|e| e.to_string())
        })?;
        if let Some(step) = self.doc.whole_undo.last_mut() {
            step.unlock = true;
        }
        self.enter_again(&path);
        Ok(())
    }

    pub fn undo(&mut self) -> Result<bool, EngineError> {
        if self.history().whole_undo().is_some() {
            return self.swap_whole(true);
        }
        let Some(edits) = self.doc.history.undo_edits().map(<[Edit]>::to_vec) else {
            return Ok(false);
        };
        let registry = self.full.as_ref().map_or(&self.registry, |f| &f.0);
        self.doc.history.undo(&mut self.doc.net, registry)?;
        self.restored(edits);
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool, EngineError> {
        if self.history().whole_redo().is_some() {
            return self.swap_whole(false);
        }
        let Some(edits) = self.doc.history.redo_edits().map(<[Edit]>::to_vec) else {
            return Ok(false);
        };
        let registry = self.full.as_ref().map_or(&self.registry, |f| &f.0);
        self.doc.history.redo(&mut self.doc.net, registry)?;
        self.restored(edits);
        Ok(true)
    }

    /// Drops the redo steps: a new step in another history (the timeline
    /// and mappings) discards them.
    pub fn clear_redo(&mut self) {
        self.doc.history.clear_redo();
        self.doc.whole_redo.clear();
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
        let net = net.validated(&self.registry)?;
        self.install(net, PackSet::default(), None);
        Ok(())
    }

    /// [`Self::load`] for a project with `packs`: the network may hold
    /// instances of them. Checks the Packs, the network against them, and
    /// that it can be expanded; on error the current project is kept.
    pub fn load_project(&mut self, net: Network, packs: PackSet) -> Result<(), String> {
        if packs.is_empty() {
            return self.load(net).map_err(|e| e.to_string());
        }
        let full = packs.register(&self.registry).map_err(|e| e.to_string())?;
        let net = net.validated(&full).map_err(|e| e.to_string())?;
        let flat = packs.flatten(&net, &full).map_err(|e| e.to_string())?;
        self.install(net, packs, Some((full, flat)));
        Ok(())
    }

    fn install(&mut self, net: Network, packs: PackSet, expanded: Option<(Registry, Flat)>) {
        let (full, flat) = expanded.unzip();
        self.doc.net = net;
        self.doc.packs = packs;
        self.doc.flat = flat;
        self.doc.history = History::default();
        self.doc.whole_undo.clear();
        self.doc.whole_redo.clear();
        if !self.scope.is_empty() {
            self.scope_serial += 1;
        }
        self.scope.clear();
        self.scope_path.clear();
        self.doc.revision += 1;
        self.doc.generation += 1;
        self.expansion += 1;
        self.full = full.map(|f| (f, self.registry.version()));
        self.load_sent = self.send(Command::Load(self.cooked()));
        // Node IDs start again: nothing set on the old widgets is shown.
        self.panel_set.clear();
    }

    /// The project's Packs.
    pub fn packs(&self) -> &PackSet {
        &self.doc.packs
    }

    /// The network the show cooks: the document's, with every Pack
    /// instance expanded.
    fn cooked(&self) -> Network {
        self.cooked_network().clone()
    }

    /// The network the show cooks, to read: its nodes are the ones the
    /// engine names (inside a Pack, by [`Self::cooked_id`]).
    pub fn cooked_network(&self) -> &Network {
        self.doc.flat.as_ref().map_or(&self.doc.net, |f| &f.network)
    }

    /// Moves when what a mapping or the timeline was translated to for
    /// the show may no longer be right: another project, or a change to
    /// what a promoted parameter of a Pack instance drives. Whoever gave
    /// the show such a document ([`Self::control`], [`Self::set_timeline`])
    /// gives it again.
    pub fn expansion(&self) -> u64 {
        self.expansion
    }

    /// The document changed by `edits`: the engine follows. With Packs it
    /// follows the flattened network, by the edits that turn the one it
    /// has into the new one.
    fn changed(&mut self, edits: Vec<Edit>) -> Result<(), PackError> {
        self.doc.revision += 1;
        let Some(old) = &self.doc.flat else {
            self.send(Command::Apply(edits));
            return Ok(());
        };
        let registry = self.full.as_ref().map_or(&self.registry, |f| &f.0);
        let new = self.doc.packs.flatten(&self.doc.net, registry)?;
        let edits = lsr_format::diff::edits_between(&old.network, &new.network);
        if !new.drives_alike(old) {
            self.expansion += 1;
        }
        self.doc.flat = Some(new);
        if !edits.is_empty() {
            self.send(Command::Apply(edits));
        }
        self.fix_scope();
        Ok(())
    }

    /// [`Self::changed`] for an undo or a redo, which bring back a network
    /// that was expanded before.
    fn restored(&mut self, edits: Vec<Edit>) {
        if let Err(e) = self.changed(edits) {
            log::error!("the network could not be expanded again after an undo or redo: {e}");
        }
    }

    /// Sends `command` to the show, after the operator types if they
    /// changed: what follows may use them. Returns its number, for
    /// [`Self::done`].
    fn send(&mut self, command: Command) -> u64 {
        self.send_operators();
        self.post(command)
    }

    fn post(&mut self, command: Command) -> u64 {
        self.sent += 1;
        match &mut self.link {
            Link::Inline(show) => show.send(command),
            Link::Thread(remote) => remote.send(command),
        }
        self.sent
    }

    /// Whether the show's report was made after it carried out the
    /// command with this number: until then the report is older than what
    /// the editor asked for.
    fn done(&self, command: u64) -> bool {
        self.raw_report().commands >= command
    }

    /// The show's report, or a blank one while it is still about the
    /// network loaded before: its nodes' results must not be read as the
    /// results of nodes that share an ID.
    fn show_report(&self) -> &ShowReport {
        if self.done(self.load_sent) {
            self.raw_report()
        } else {
            &self.blank
        }
    }

    /// The engine refused edits the document had committed (a bug: both
    /// sides apply the same edits to the same network). The document is
    /// the truth: send all of it, once.
    fn resync(&mut self) {
        // Once for each state of the document: if the engine refuses the
        // whole network too, sending it again changes nothing.
        if self.raw_report().lost_step
            && self.done(self.load_sent)
            && self.resent != Some(self.doc.revision)
        {
            self.resent = Some(self.doc.revision);
            self.load_sent = self.send(Command::Load(self.cooked()));
            // Node IDs start again: nothing set on the old widgets is shown.
            self.panel_set.clear();
        }
    }

    /// Gives the show the operator types if they changed since it last
    /// had them.
    fn send_operators(&mut self) {
        if self.sent_registry != self.registry.version() || !self.staged.is_empty() {
            self.sent_registry = self.registry.version();
            let library = std::mem::take(&mut self.staged);
            let operators = Box::new((self.registry.clone(), library));
            self.post(Command::Operators(operators));
        }
    }

    /// The operator types, the project's Packs among them.
    pub fn registry(&self) -> &Registry {
        self.full.as_ref().map_or(&self.registry, |f| &f.0)
    }

    /// The operator types without the project's Packs: what another
    /// project's Packs are checked against before it is opened.
    pub fn base_registry(&self) -> &Registry {
        &self.registry
    }

    /// Adds or removes operator types (a project's own shaders, kernels
    /// and Python operators): `f` changes the registry and registers the
    /// implementations, which then go to the engine. Operators in use
    /// must not be removed; load the network after extending.
    pub fn extend<R>(&mut self, f: impl FnOnce(&mut Registry, &mut OpLibrary) -> R) -> R {
        let mut library = OpLibrary::default();
        let result = f(&mut self.registry, &mut library);
        self.staged.absorb(library);
        // The Packs' types are made from the others: make them again.
        if self
            .full
            .as_ref()
            .is_some_and(|f| f.1 != self.registry.version())
        {
            let version = self.registry.version();
            match self.doc.packs.register(&self.registry) {
                Ok(full) => self.full = Some((full, version)),
                // A type a Pack is made of went away (a kernel file was
                // deleted): the Packs stay as they were until the types
                // change again. Tried once for each change, not each frame.
                Err(e) => {
                    log::warn!("Packs kept as they were: {e}");
                    if let Some(full) = &mut self.full {
                        full.1 = version;
                    }
                }
            }
        }
        // Called every frame to poll for reloads: nothing is sent unless
        // something changed.
        self.send_operators();
        result
    }

    /// Operator types changed after [`Self::extend`] (a hot reload): views
    /// that cache something derived from the operator list read it again.
    pub fn operators_changed(&mut self) {
        self.doc.revision += 1;
    }

    // What the show is told.

    /// Sets a live value on the engine directly, as a writer inside the
    /// show does (tests only: the editor sets none itself).
    #[cfg(test)]
    pub fn set_live(&mut self, node: NodeId, param: &str, value: Option<&Value>) {
        self.engine_mut().set_live(node, param, value);
    }

    /// See [`Self::set_live`].
    #[cfg(test)]
    pub fn clear_live(&mut self) {
        self.engine_mut().clear_live();
    }

    /// A cue set the stored value of `param` of `node`: the show takes
    /// the parameter from what holds a live value on it
    /// ([`Command::Take`]). Send it after the edit, so the stored value is
    /// the cue's when the live one goes. For a promoted parameter of a
    /// Pack instance, every parameter inside that takes its value.
    pub fn take(&mut self, node: NodeId, param: &str) {
        let inner = self.doc.flat.as_ref().map(|f| f.targets(node, param));
        let at: Vec<(NodeId, String)> = match inner {
            Some(inner) if !inner.is_empty() => inner.to_vec(),
            _ => vec![(node, param.to_owned())],
        };
        for (node, param) in at {
            self.send(Command::Take { node, param });
        }
    }

    /// [`Self::take`] for an edit made on the canvas (a hand in the
    /// Parameters panel, PRD A109): at the project's own level only.
    /// Inside a Pack an edit changes the Pack's definition, which every
    /// instance plays, so no one parameter of the show is taken.
    pub fn take_here(&mut self, node: NodeId, param: &str) {
        if self.scope.is_empty() {
            self.take(node, param);
        }
    }

    /// The value the timeline had on `param` of `node` at the last frame,
    /// if it had one: a cue does not take the parameter from it.
    pub fn track(&self, node: NodeId, param: &str) -> Option<&serde_json::Value> {
        let (_, node, param) = self.read_at(node, param);
        let holds = &self.show_report().timeline.holds;
        holds
            .iter()
            .find(|(n, p, _)| *n == node && p == param)
            .map(|(_, _, v)| v)
    }

    pub fn set_project_dir(&mut self, dir: Option<PathBuf>) {
        self.project_dir.clone_from(&dir);
        self.send(Command::ProjectDir(dir));
    }

    pub fn project_dir(&self) -> Option<&Path> {
        self.project_dir.as_deref()
    }

    pub fn set_resolution(&mut self, width: u32, height: u32) {
        self.config.width = width;
        self.config.height = height;
        self.send(Command::Resolution(width, height));
    }

    /// Sets the format of the engine's images from a project's depth
    /// (PRD A112): the show makes its IMG operators again.
    pub fn set_depth(&mut self, depth: lsr_format::Depth) {
        let format = lsr_gpu::engine::format_of_depth(depth.bits());
        if format != self.config.format {
            self.config.format = format;
            self.send(Command::Format(format));
        }
    }

    /// The depth of the engine's images as it was last told.
    pub fn image_depth(&self) -> lsr_format::Depth {
        if self.config.format == wgpu::TextureFormat::Rgba16Float {
            lsr_format::Depth::Sixteen
        } else {
            lsr_format::Depth::Eight
        }
    }

    /// The engine's settings as it was last told.
    pub fn config(&self) -> EngineConfig {
        self.config
    }

    /// Gives the show the timeline document to play; `fresh` when it
    /// belongs to another project ([`Command::Timeline`]).
    ///
    /// The document names the project's network: a track or a cue action
    /// on a promoted parameter of a Pack instance plays on the parameters
    /// inside that take its value (`lsr_format::cooked`). Give it again
    /// when [`Self::expansion`] moves.
    pub fn set_timeline(&mut self, doc: lsr_format::timeline::TimelineDoc, fresh: bool) {
        use lsr_format::timeline::CueAction;
        self.unplayed.clear();
        let mut back = Vec::new();
        let doc = match &self.doc.flat {
            Some(flat) => {
                let doc =
                    lsr_format::cooked::timeline(&doc, &self.doc.net, flat, &mut self.unplayed);
                let tracks = doc.tracks.iter().map(|t| (t.node, t.param.as_str()));
                let actions = doc.cues.iter().flat_map(|c| &c.actions);
                let mut named: Vec<(NodeId, &str)> = tracks.collect();
                for action in actions {
                    match action {
                        CueAction::Set { node, param, .. }
                        | CueAction::Live { node, param, .. } => {
                            named.push((*node, param));
                        }
                        CueAction::Launch { layers, .. } => {
                            named.extend(layers.iter().map(|l| (*l, "target")));
                        }
                    }
                }
                back.extend(named.into_iter().filter_map(|(n, p)| back_of(flat, n, p)));
                doc
            }
            None => doc,
        };
        let doc = Box::new(doc);
        let at = self.send(Command::Timeline { doc, fresh });
        let done = self.raw_report().commands;
        self.played.record(at, back, done);
    }

    /// Tracks and cue actions left out, and why: those on a parameter a
    /// Pack instance does not promote, and those the show could not bind.
    /// The show names the parameters inside a Pack: they are given here as
    /// the promoted parameter of the instance, once.
    pub fn timeline_problems(&self) -> Vec<std::borrow::Cow<'_, str>> {
        use std::borrow::Cow;
        let mut out: Vec<Cow<'_, str>> = self.unplayed.iter().map(|p| p.as_str().into()).collect();
        let back = self.played.at(self.show_report().commands);
        for problem in &self.timeline_report().problems {
            let mut text = Cow::Borrowed(problem.as_str());
            for ((node, param), (instance, promoted)) in back {
                let track = format!("track node {} `{param}`", node.0);
                let action = format!(": node {}: ", node.0);
                if let Some(rest) = problem.strip_prefix(&track) {
                    text = format!("track node {} `{promoted}`{rest}", instance.0).into();
                } else if problem.contains(&action) {
                    text = problem
                        .replace(&action, &format!(": node {}: ", instance.0))
                        .into();
                } else {
                    continue;
                }
                break;
            }
            if !out.contains(&text) {
                out.push(text);
            }
        }
        out
    }

    pub fn transport(&mut self, command: TransportCommand) {
        let at = self.send(Command::Transport(command));
        if matches!(command, TransportCommand::RecordStage(_)) {
            self.take_sent = at;
        }
    }

    /// A take of the Stage runs, or was asked for or ended a moment ago
    /// and the show has not said so yet. Once this is false, a take that
    /// ended is on its way to [`Self::take_stage_takes`] (the show sends
    /// the take before its report). A show that stopped takes nothing.
    pub fn taking(&self) -> bool {
        !self.show_stopped()
            && (!self.done(self.take_sent) || self.timeline_report().recording.is_some())
    }

    /// The timeline player as of the last frame.
    pub fn timeline_report(&self) -> &TimelineReport {
        &self.show_report().timeline
    }

    /// The label and edits of each cue that fired and sets parameters,
    /// oldest first, for the caller to commit: one undo step each.
    pub fn take_cue_edits(&mut self) -> Vec<(String, Vec<Edit>)> {
        self.pull_events();
        // A cue that fired before the show loaded the network the document
        // has now belongs to the project before: its edits name that
        // project's nodes.
        let loaded = self.load_sent;
        let played = &self.played;
        // The show's cue set the parameters inside a Pack that a promoted
        // one drives: the document sets the promoted one, once. By the
        // timeline the show had when the cue fired.
        let edits = |e| match e {
            Event::CueEdit {
                commands,
                label,
                edits,
            } => (commands >= loaded).then(|| {
                let back = played.at(commands);
                let mut written: Vec<Edit> = Vec::with_capacity(edits.len());
                for mut edit in edits {
                    if let Edit::SetParam { node, param, .. } = &mut edit
                        && let Some((instance, promoted)) = written_as(back, *node, param)
                    {
                        *node = instance;
                        *param = promoted.to_owned();
                    }
                    if !written.contains(&edit) {
                        written.push(edit);
                    }
                }
                (label, written)
            }),
            Event::Take { .. } => None,
        };
        let (cues, rest) = std::mem::take(&mut self.events)
            .into_iter()
            .partition(|e| matches!(e, Event::CueEdit { .. }));
        self.events = rest;
        Vec::into_iter(cues).filter_map(edits).collect()
    }

    /// The takes of the Stage that ended, oldest first, for the caller to
    /// put into the timeline ([`TransportCommand::RecordStage`]). A take of
    /// the project before is left out, as a cue's edits are.
    pub fn take_stage_takes(&mut self) -> Vec<(lsr_timeline::Take, lsr_timeline::Moves)> {
        self.pull_events();
        let loaded = self.load_sent;
        let (takes, rest) = std::mem::take(&mut self.events)
            .into_iter()
            .partition(|e| matches!(e, Event::Take { .. }));
        self.events = rest;
        Vec::into_iter(takes)
            .filter_map(|e| match e {
                Event::Take {
                    commands,
                    take,
                    moves,
                } => (commands >= loaded).then_some((take, moves)),
                Event::CueEdit { .. } => None,
            })
            .collect()
    }

    /// Takes in what happened in the show since the last call.
    fn pull_events(&mut self) {
        match &mut self.link {
            Link::Inline(show) => self.events.extend(show.take_events()),
            Link::Thread(remote) => self.events.extend(remote.take_events()),
        }
    }

    /// Tells the running Stage something; it happens at the next frame.
    pub fn stage(&mut self, command: StageCommand) {
        self.stage_sent = self.send(Command::Stage(command));
    }

    /// The running Stage as of the last frame.
    pub fn stage_report(&self) -> &StageReport {
        &self.show_report().stage
    }

    /// Whether [`Self::stage_report`] has everything asked for with
    /// [`Self::stage`]: until then it is older than the editor's own
    /// knowledge of what it sent.
    pub fn stage_settled(&self) -> bool {
        self.done(self.stage_sent)
    }

    /// Tells the running Panel something (`panel_run.rs`).
    pub fn panel(&mut self, command: PanelCommand) {
        let set = match &command {
            PanelCommand::Set { widget, value } => Some((*widget, value.clone())),
            PanelCommand::LetGo { .. } => None,
        };
        let at = self.send(Command::Panel(command));
        self.panel_sent = at;
        let done = self.raw_report().commands;
        self.panel_set.retain(|s| s.2 > done);
        if let Some((widget, value)) = set {
            self.panel_set.retain(|s| s.0 != widget);
            self.panel_set.push((widget, value, at));
        }
    }

    /// The running Panel as of the last frame.
    pub fn panel_report(&self) -> &PanelReport {
        &self.show_report().panel
    }

    /// Whether [`Self::panel_report`] has everything asked for with
    /// [`Self::panel`].
    pub fn panel_settled(&self) -> bool {
        self.done(self.panel_sent)
    }

    /// What `widget` was set to with [`Self::panel`], while the show's
    /// report does not have it yet: a Panel draws that, so a widget does
    /// not jump back for the frames a move takes to come round.
    pub fn panel_pending(&self, widget: NodeId) -> Option<&Value> {
        self.panel_set
            .iter()
            .find(|s| s.0 == widget && !self.done(s.2))
            .map(|s| &s.1)
    }

    /// Where the show gets the output windows' surfaces (once, at start).
    pub fn set_outputs(&mut self, hub: crate::output_windows::OutputHub) {
        self.send(Command::Outputs(hub));
    }

    /// Has the show time every frame into `log`, or stop (a show test).
    pub fn frame_log(&mut self, log: Option<crate::show_test::log::SharedLog>) {
        self.send(Command::FrameLog(log));
    }

    /// The output windows as of the last frame.
    pub fn outputs_report(&self) -> &crate::present::OutputsReport {
        &self.raw_report().outputs
    }

    /// How the viewed node's picture is drawn (sent when it changes).
    pub fn set_viewer(&mut self, mode: Mode, ev: f32) {
        if self.viewer != Some((mode, ev)) {
            self.viewer = Some((mode, ev));
            self.send(Command::Viewer(mode, ev));
        }
    }

    /// Whether the show makes pictures of the Stage's clips (sent when it
    /// changes): the Stage tab is shown.
    pub fn want_clip_pictures(&mut self, wanted: bool) {
        if self.clip_pictures != wanted {
            self.clip_pictures = wanted;
            self.send(Command::ClipPictures(wanted));
        }
    }

    /// The Stage's clip pictures as of the last frame, by the clip's
    /// source in the cooked network ([`Self::shown`]).
    pub fn clip_pictures(&self) -> &[(NodeId, Picture)] {
        &self.show_report().pictures.clips
    }

    /// The viewed node's picture as of the last frame, with the node it
    /// is of (which may not be the one viewed now).
    pub fn viewed_picture(&self) -> Option<&(NodeId, Picture)> {
        self.show_report().pictures.viewed.as_ref()
    }

    /// The picture of a node cooked for an output.
    pub fn output_picture(&self, node: NodeId) -> Option<&Picture> {
        self.show_report().pictures.output(node)
    }

    pub fn record(&mut self, command: RecordCommand) {
        self.record_sent = self.send(Command::Record(command));
    }

    /// The recording as of the last frame.
    pub fn record_report(&self) -> &RecordReport {
        &self.raw_report().record
    }

    /// Whether [`Self::record_report`] has what was last asked for with
    /// [`Self::record`].
    pub fn record_settled(&self) -> bool {
        self.done(self.record_sent)
    }

    /// Tells the mappings' running half something. The mappings name the
    /// project's network: one on a promoted parameter of a Pack instance
    /// drives the parameters inside that take its value
    /// (`lsr_format::cooked`). Give them again when [`Self::expansion`]
    /// moves.
    pub fn control(&mut self, mut command: ControlCommand) {
        let mut back = None;
        if let ControlCommand::Mappings { doc, .. } = &mut command {
            let named = back.insert(Vec::new());
            if let Some(flat) = &self.doc.flat {
                **doc = lsr_format::cooked::mappings(doc, flat);
                let targets = doc.mappings.iter().map(|m| &m.target);
                named.extend(targets.filter_map(|t| back_of(flat, t.node, &t.param)));
                named.dedup();
            }
        }
        let at = self.send(Command::Control(command));
        if let Some(back) = back {
            let done = self.raw_report().commands;
            self.mapped.record(at, back, done);
        }
    }

    /// The mappings' running half as of the last frame.
    pub fn control_report(&self) -> &ControlReport {
        &self.raw_report().control
    }

    /// What the mappings last wrote, for a save to store, by the
    /// parameter of the document each drives (the promoted one for a
    /// parameter inside a Pack): nothing while the show's report is still
    /// about the project before.
    pub fn control_written(&self) -> Vec<(lsr_format::mappings::Target, f64)> {
        let report = self.show_report();
        let written = &report.control.written;
        // By the mappings the show had when it made the report.
        let back = self.mapped.at(report.commands);
        if back.is_empty() {
            return written.clone();
        }
        let mut out = Vec::with_capacity(written.len());
        for (target, value) in written {
            let mut target = target.clone();
            if let Some((instance, promoted)) = written_as(back, target.node, &target.param) {
                target.node = instance;
                target.param = promoted.to_owned();
            }
            let item = (target, *value);
            if !out.contains(&item) {
                out.push(item);
            }
        }
        out
    }

    /// Whether the show has yet to carry out something sent to it: it
    /// needs a frame.
    pub fn waiting(&self) -> bool {
        !self.done(self.sent) && !self.show_stopped()
    }

    /// Carries out what was sent without cooking a frame, for tests that
    /// look at the engine between frames.
    #[cfg(test)]
    pub fn settle(&mut self) {
        self.send_operators();
        self.inline().settle();
    }

    /// The show, in a test that runs it inline.
    #[cfg(test)]
    fn inline(&mut self) -> &mut Show {
        match &mut self.link {
            Link::Inline(show) => show,
            Link::Thread(_) => panic!("the show runs on its own thread"),
        }
    }

    /// The editor's turn of a frame: tells the show what to cook and
    /// picture every frame (`viewed` and the `outputs`) when that changed,
    /// takes its newest report, and returns how many nodes cooked since
    /// the last call. A show without a thread runs one frame at `time`
    /// here first; one with a thread keeps its own time.
    pub fn run_frame(&mut self, viewed: Option<NodeId>, outputs: &[NodeId], time: f64) -> usize {
        self.resync();
        self.send_operators();
        let viewed = viewed.map(|v| self.shown(v));
        if self.view.0 != viewed || self.view.1 != outputs {
            self.view = (viewed, outputs.to_vec());
            self.send(Command::View {
                viewed,
                outputs: outputs.to_vec(),
            });
        }
        match &mut self.link {
            Link::Inline(show) => show.frame(time),
            Link::Thread(remote) => {
                // Everything sent since the last frame goes together.
                remote.flush();
                remote.refresh();
                // An editor frame is input (it publishes the pointer and
                // the keys): a show that is asleep takes a frame too.
                remote.wake();
            }
        }
        let total = self.raw_report().cooked;
        let cooked = total.saturating_sub(self.cooked_seen);
        self.cooked_seen = total;
        usize::try_from(cooked).unwrap_or(usize::MAX)
    }

    /// Why the last frame's cook failed, if it did.
    pub fn cook_error(&self) -> Option<&str> {
        let error = self.raw_report().error.as_str();
        (!error.is_empty()).then_some(error)
    }

    /// [`Self::run_frame`], with the cook's error as a test wants it.
    #[cfg(test)]
    pub fn cook_frame_with(
        &mut self,
        viewed: Option<NodeId>,
        outputs: &[NodeId],
        time: f64,
    ) -> Result<usize, String> {
        let cooked = self.run_frame(viewed, outputs, time);
        match self.cook_error() {
            Some(e) => Err(e.to_owned()),
            None => Ok(cooked),
        }
    }

    /// What the engine cooked last.
    fn report(&self) -> &Report {
        &self.show_report().cook
    }

    /// The live values at the last cook.
    pub fn live_values(&self) -> &LiveValues {
        self.report().live_values()
    }

    /// The live value on `param` of `node` at the last cook; for a
    /// promoted parameter of a Pack instance, the one on the first
    /// parameter inside that takes its value.
    pub fn live_value(&self, node: NodeId, param: &str) -> Option<&serde_json::Value> {
        let (_, node, param) = self.read_at(node, param);
        self.live_values().get(node, param)
    }

    // What is read back: results of the last cook, from the report.

    /// The frame cooked last.
    pub fn frame(&self) -> u64 {
        self.report().frame
    }

    /// The node of the cooked network that shows `node`: itself, or for a
    /// Pack instance the node inside it that makes its first output.
    pub fn shown(&self, node: NodeId) -> NodeId {
        self.doc
            .flat
            .as_ref()
            .and_then(|f| f.view(node))
            .unwrap_or(node)
    }

    /// Where `param` of `node` is read in the cooked network: for a
    /// promoted parameter of a Pack instance, the first parameter inside
    /// that takes its value.
    fn read_at<'a>(&'a self, node: NodeId, param: &'a str) -> (&'a Network, NodeId, &'a str) {
        let Some(flat) = &self.doc.flat else {
            return (&self.doc.net, node, param);
        };
        match flat.targets(node, param) {
            [(inner, name), ..] => (&flat.network, *inner, name),
            // The flat copy of a node has its bindings to instances
            // pointed at the nodes inside them.
            [] if flat.network.node(node).is_some() => (&flat.network, node, param),
            [] => (&self.doc.net, node, param),
        }
    }

    pub fn expression_value(&self, node: NodeId, param: &str) -> Option<ExprValue> {
        let (_, node, param) = self.read_at(node, param);
        self.report().expression_value(node, param)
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
        let (net, node, param) = self.read_at(node, param);
        self.report()
            .params(net, self.registry(), node, with_live)
            .component(param, i)
    }

    /// A number, integer or toggle parameter as `node` read it at the last
    /// cook; see [`Engine::param_number`].
    pub fn param_number(&self, node: NodeId, param: &str, with_live: bool) -> Option<f64> {
        let (net, node, param) = self.read_at(node, param);
        self.report()
            .params(net, self.registry(), node, with_live)
            .number(param)
    }

    /// The node's channels; for a Pack instance, those of its first SIG
    /// output, which is what a binding to it follows.
    pub fn channels(&self, node: NodeId) -> Option<&Channels> {
        let at = match &self.doc.flat {
            Some(flat) => flat.followed(node)?,
            None => node,
        };
        self.report().channels(at)
    }

    pub fn dat(&self, node: NodeId) -> Option<&Dat> {
        self.report().dat(self.shown(node))
    }

    /// The node's error at the last cook; for a Pack instance, the error
    /// of a node inside it.
    pub fn error(&self, node: NodeId) -> Option<&str> {
        let report = self.report();
        match &self.doc.flat {
            Some(flat) if flat.network.node(node).is_none() => {
                flat.inside(node).find_map(|inner| report.error(inner))
            }
            _ => report.error(node),
        }
    }

    pub fn status(&self, node: NodeId) -> Option<&str> {
        self.report().status(self.shown(node))
    }

    pub fn stat(&self, node: NodeId) -> Option<&CookStat> {
        self.report().stat(self.shown(node))
    }

    /// The engine itself, for tests to compare with the document
    /// ([`Self::settle`] first: it follows at its next frame). Panels never
    /// see it.
    #[cfg(test)]
    pub fn engine(&self) -> &Engine {
        match &self.link {
            Link::Inline(show) => show.engine(),
            Link::Thread(_) => panic!("the show runs on its own thread"),
        }
    }

    /// The engine, with everything sent so far carried out, for tests to
    /// act as a writer inside the show.
    #[cfg(test)]
    pub fn engine_mut(&mut self) -> &mut Engine {
        self.settle();
        self.inline().engine_mut()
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
pub(crate) mod tests {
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
        let types = ["img.noise", "img.level", "img.blur", "sig.lfo"];
        let [applied, refused, undone] =
            random_edits(&mut s, &types, &|s: &Session| s.network().clone());
        // The run exercised every path, not only refusals.
        assert!(applied > 200, "{applied} applied");
        assert!(refused > 20, "{refused} refused");
        assert!(undone > 40, "{undone} undone");
    }

    /// The example project with one Pack, loaded as the session's.
    fn with_a_pack(s: &mut Session) {
        with_example(s, "pack-chromatic-aberration.lasair");
    }

    pub(crate) fn with_example(s: &mut Session, name: &str) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples")
            .join(name);
        let mut project = lsr_format::load(&dir).unwrap();
        let net = project.networks.remove(lsr_format::MAIN).unwrap();
        s.load_project(net, project.packs).unwrap();
    }

    /// A Pack with a picture and a signal: the viewer shows the output it
    /// declares first, and a binding reads the channels of its signal.
    #[test]
    fn a_pack_instance_is_viewed_by_its_first_output_and_followed_by_its_signal() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        with_example(&mut s, "pack-beat-flash.lasair");
        s.settle();
        let flash1 = s.network().node_by_name("flash1").unwrap().id;
        let inner = |s: &Session, name: &str| s.engine().network().node_by_name(name).unwrap().id;
        assert_eq!(s.shown(flash1), inner(&s, "flash1__flash"));
        for frame in 0..3 {
            s.run_frame(Some(flash1), &[], f64::from(frame) / 60.0);
        }
        let boost = inner(&s, "flash1__boost");
        let want: Vec<String> = s
            .report()
            .channels(boost)
            .unwrap()
            .names()
            .map(str::to_owned)
            .collect();
        let got: Vec<String> = s
            .channels(flash1)
            .unwrap()
            .names()
            .map(str::to_owned)
            .collect();
        assert!(!got.is_empty() && got == want, "{got:?} {want:?}");
        assert!(s.error(flash1).is_none());
    }

    /// With Packs the engine has the document expanded, after any edit,
    /// undo or redo: what it was brought to by the edits between two flat
    /// networks is what expanding the document afresh gives.
    #[test]
    fn the_engine_follows_a_project_with_packs_expanded() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        with_a_pack(&mut s);
        let types = [
            "img.noise",
            "cmp.pack_chromatic_aberration",
            "img.blur",
            "sig.lfo",
            "cmp.pack_chromatic_aberration",
        ];
        let expanded = |s: &Session| {
            s.packs()
                .flatten(s.network(), s.registry())
                .unwrap()
                .network
        };
        assert!(
            s.network().len() < expanded(&s).len(),
            "an instance is one node here and several in the show"
        );
        let [applied, refused, undone] = random_edits(&mut s, &types, &expanded);
        assert!(applied > 150, "{applied} applied");
        assert!(refused > 10, "{refused} refused");
        assert!(undone > 40, "{undone} undone");
    }

    /// The canvas goes inside a Pack: a locked one refuses edits, Unlock
    /// gives the instance its own copy, an edit inside reaches every
    /// instance of that copy and is one undo step (a drag is one too), and
    /// undoing the unlock leaves the Pack.
    #[test]
    fn a_pack_is_entered_unlocked_edited_and_left() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        with_example(&mut s, "pack-beat-flash.lasair");
        let follows = |s: &mut Session| {
            s.settle();
            let want = s.packs().flatten(s.network(), s.registry()).unwrap();
            assert_eq!(text(s.engine().network()), text(&want.network));
        };
        let flash1 = s.network().node_by_name("flash1").unwrap().id;
        let wheel = s.network().node_by_name("wheel").unwrap().id;
        assert!(!s.enter(wheel), "not a Pack");
        assert!(s.enter(flash1));
        assert_eq!(s.depth(), 1);
        assert_eq!(s.canvas().len(), 5);
        let entered = s.entered();
        assert_eq!(
            (entered[0].0, entered[0].1.name.as_str()),
            ("flash1", "beat_flash")
        );
        // A node inside is read back under its ID in the cooked network.
        let clock = s.canvas().node_by_name("clock").unwrap().id;
        s.settle();
        let cooked = s
            .engine()
            .network()
            .node_by_name("flash1__clock")
            .unwrap()
            .id;
        assert_eq!(s.cooked_id(clock), cooked);
        assert_eq!(s.display(cooked).as_deref(), Some("flash1/clock"));
        assert_eq!(s.display(flash1).as_deref(), Some("flash1"));
        assert_eq!(s.display(NodeId(987_654)), None);
        for frame in 0..3 {
            s.run_frame(Some(cooked), &[], f64::from(frame) / 60.0);
        }
        assert!(s.channels(cooked).is_some(), "the clock's channels");

        // Locked: nothing changes.
        let before = (s.network().clone(), s.packs().clone());
        let moved = |pos| Edit::Move { node: clock, pos };
        let refused = s.edit_here("move", [moved([40.0, 40.0])]).unwrap_err();
        assert!(refused.to_string().contains("locked"), "{refused}");
        assert_eq!((s.network(), s.packs()), (&before.0, &before.1));
        assert!(!s.history().can_undo());

        // Unlocked: the instance has its own copy, and the canvas stays in.
        s.unlock_entered().unwrap();
        assert_eq!(s.history().undo_label(), Some("unlock beat_flash"));
        let copy = s.inside().unwrap().name.clone();
        assert_eq!((s.depth(), copy.as_str()), (1, "beat_flash_local1"));
        assert!(!s.inside().unwrap().locked);
        assert!(
            s.packs().get("beat_flash").unwrap().locked,
            "the original stays"
        );
        follows(&mut s);

        // A second instance of the copy, then an edit inside the first.
        s.leave_to(0);
        let twin = s.alloc_id();
        let node = Node::new(twin, format!("cmp.pack_{copy}"), "flash2");
        s.edit("add", [Edit::AddNode { node }]).unwrap();
        assert!(s.enter(flash1));
        let added = s.alloc_here();
        assert_ne!(s.alloc_here(), added, "IDs given out stay apart");
        let node = Node::new(added, "sig.lfo", "wobble");
        s.edit_here("add wobble", [Edit::AddNode { node }]).unwrap();
        assert_eq!(s.canvas().len(), 6);
        follows(&mut s);
        for name in ["flash1__wobble", "flash2__wobble"] {
            assert!(s.engine().network().node_by_name(name).is_some(), "{name}");
        }

        // A drag inside is one undo step; sealed, the next is another.
        for x in [10.0, 20.0, 30.0] {
            s.edit_here_coalesced(
                "move wobble",
                "drag",
                [Edit::Move {
                    node: added,
                    pos: [x, 0.0],
                }],
            )
            .unwrap();
        }
        s.seal_history();
        s.edit_here_coalesced(
            "move wobble",
            "drag",
            [Edit::Move {
                node: added,
                pos: [99.0, 0.0],
            }],
        )
        .unwrap();
        follows(&mut s);
        assert!(s.undo().unwrap());
        assert_eq!(s.canvas().node(added).unwrap().pos, [30.0, 0.0]);
        assert!(s.undo().unwrap());
        assert_eq!(s.canvas().node(added).unwrap().pos, [0.0, 0.0]);
        assert_eq!(s.history().undo_label(), Some("add wobble"));
        assert!(s.undo().unwrap());
        assert_eq!((s.depth(), s.canvas().len()), (1, 5));
        follows(&mut s);

        // Undoing the second instance and then the unlock: the copy is
        // gone, and the canvas is inside the locked Pack as before it.
        assert!(s.undo().unwrap());
        assert_eq!(s.depth(), 1);
        assert!(s.undo().unwrap());
        assert_eq!(s.depth(), 1);
        assert_eq!(s.inside().unwrap().name, "beat_flash");
        assert_eq!((s.network(), s.packs()), (&before.0, &before.1));
        follows(&mut s);
        // The unlock, the twin, the new node and the two moves.
        for _ in 0..5 {
            assert!(s.redo().unwrap());
        }
        assert!(!s.history().can_redo());
        assert_eq!(s.inside().unwrap().name, copy);
        assert_eq!(s.packs().get(&copy).unwrap().network.len(), 6);
        follows(&mut s);
    }

    /// An edit after which the network can no longer be expanded is
    /// refused whole: the document, its history and the show stay as they
    /// were.
    #[test]
    fn an_edit_that_cannot_be_expanded_is_refused() {
        use lsr_core::pack::{PackDef, PackOutput, type_id};
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        // `p0` holds ten `p1`, and so on down to ten generators: one
        // instance of `p0` is more nodes than a network may expand to.
        let mut packs = PackSet::default();
        for i in 0..5 {
            let ty = if i < 4 {
                type_id(&format!("p{}", i + 1))
            } else {
                "img.noise".into()
            };
            let nodes: Vec<_> = (0..10)
                .map(|k| {
                    serde_json::json!({
                        "id": k, "type_id": ty, "name": format!("inner{k}"), "pos": [0, 0]
                    })
                })
                .collect();
            let net = serde_json::json!({"next_id": 10, "nodes": nodes, "wires": []});
            let net: Network = serde_json::from_value(net).unwrap();
            packs.insert(PackDef {
                outputs: vec![PackOutput {
                    name: "out".into(),
                    source: Endpoint::new(NodeId(0), "out"),
                }],
                network: net,
                ..PackDef::new(format!("p{i}"))
            });
        }
        s.load_project(Network::default(), packs).unwrap();
        let add = |s: &mut Session, ty: &str| {
            let id = s.alloc_id();
            let node = Node::new(id, ty, format!("n{}", id.0));
            s.edit("add", [Edit::AddNode { node }])
        };
        add(&mut s, &type_id("p4")).unwrap();
        s.settle();
        assert_eq!(s.engine().network().len(), 10);
        let before = text(s.network());
        let e = add(&mut s, &type_id("p0")).unwrap_err().to_string();
        assert!(e.contains("p0"), "{e}");
        assert_eq!(text(s.network()), before, "the step was taken back");
        assert!(s.history().redo_label().is_none(), "and is not a redo");
        s.settle();
        assert_eq!(s.engine().network().len(), 10);
        // The step before it is still the one an undo takes back.
        assert!(s.undo().unwrap());
        s.settle();
        assert!(s.network().is_empty() && s.engine().network().is_empty());
    }

    /// Six hundred random steps on `s`, adding nodes of `types`; after
    /// each, the engine's network is what `cooked` makes of the
    /// document's. Returns how many were applied, refused and undone.
    fn random_edits(
        s: &mut Session,
        types: &[&str],
        cooked: &dyn Fn(&Session) -> Network,
    ) -> [usize; 3] {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let (mut applied, mut refused, mut undone) = (0, 0, 0);
        for step in 0..600 {
            let outcome = match rng.below(10) {
                0 | 1 => {
                    let id = s.alloc_id();
                    let ty = types[rng.below(types.len())];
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
                2 => match some_node(s, &mut rng) {
                    Some(id) => s.edit("remove", [Edit::RemoveNode { id }]).map(|()| true),
                    None => Ok(false),
                },
                3 | 4 => match (some_node(s, &mut rng), some_node(s, &mut rng)) {
                    (Some(a), Some(b)) => {
                        let wire = Wire::new(Endpoint::new(a, "out"), Endpoint::new(b, "in"));
                        s.edit("connect", [Edit::Connect { wire }]).map(|()| true)
                    }
                    _ => Ok(false),
                },
                5 => match some_node(s, &mut rng) {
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
                6 => match some_node(s, &mut rng) {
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
            s.settle();
            assert_eq!(
                text(&cooked(s)),
                text(s.engine().network()),
                "after step {step}"
            );
            if step % 50 == 0 {
                // Cooking must not disturb the copy either.
                let _ = s.cook_frame_with(None, &[], step as f64 / 60.0);
            }
        }
        [applied, refused, undone]
    }

    /// Operator types registered through the session reach the engine
    /// with their implementations, before anything that uses them.
    #[test]
    fn extended_operators_reach_the_engine() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        assert!(s.registry().get("dat.text").is_none());
        s.extend(|r, l| {
            lsr_ops_dat::register(r);
            lsr_ops_dat::library(l);
        });
        assert!(s.registry().get("dat.text").is_some(), "the editor's copy");
        s.settle();
        assert!(
            s.engine().registry().get("dat.text").is_some(),
            "the engine's copy"
        );
        let id = s.alloc_id();
        let node = Node::new(id, "dat.text", "text1");
        s.edit("add", [Edit::AddNode { node }]).unwrap();
        s.settle();
        assert_eq!(text(s.network()), text(s.engine().network()));
        s.cook_frame_with(Some(id), &[], 0.0).unwrap();
        assert_eq!(s.error(id), None);
        assert!(s.dat(id).is_some(), "the engine had the implementation");
        // Polling with nothing new sends nothing.
        let before = s.sent_registry;
        s.extend(|_, _| {});
        assert_eq!(s.sent_registry, before);
    }

    /// The show draws the viewed node's picture and each output's and
    /// reports the textures; a picture is another texture only when its
    /// size changes.
    #[test]
    fn pictures_come_back_in_the_report() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let add = |s: &mut Session, name: &str| {
            let id = s.alloc_id();
            let node = Node::new(id, "img.noise", name);
            s.edit("add", [Edit::AddNode { node }]).unwrap();
            id
        };
        let (a, b) = (add(&mut s, "a"), add(&mut s, "b"));
        assert!(s.viewed_picture().is_none());
        s.cook_frame_with(Some(a), &[b], 0.0).unwrap();
        let (node, first) = s.viewed_picture().cloned().expect("a picture");
        let c = s.config();
        assert_eq!(node, a);
        assert_eq!(first.source, (c.width, c.height, c.format));
        assert_eq!(first.texture.width(), c.width);
        let output = s.output_picture(b).expect("the output's").generation;
        assert_ne!(output, first.generation, "a texture of its own");
        assert!(s.output_picture(a).is_none());

        // Frames, and another viewer mode: the same texture, drawn again.
        s.set_viewer(crate::viewer::Mode::R, 1.0);
        s.cook_frame_with(Some(a), &[b], 0.1).unwrap();
        let (_, again) = s.viewed_picture().unwrap();
        assert_eq!(again.generation, first.generation);

        // Another node viewed: its picture, named as such.
        s.cook_frame_with(Some(b), &[], 0.2).unwrap();
        assert_eq!(s.viewed_picture().unwrap().0, b);
        assert!(s.output_picture(b).is_none(), "no output any more");

        // Another size: another texture.
        s.set_resolution(c.width / 2, c.height / 2);
        s.cook_frame_with(Some(b), &[], 0.3).unwrap();
        let (_, small) = s.viewed_picture().unwrap();
        assert_eq!(small.texture.width(), c.width / 2);
        assert_ne!(small.generation, first.generation);

        // Nothing viewed, or a node without an image: no picture.
        s.cook_frame_with(None, &[], 0.4).unwrap();
        assert!(s.viewed_picture().is_none());
    }

    /// The engine refusing an edit the document committed is a bug; if it
    /// happens, the show says so and is sent the whole document, once.
    #[test]
    fn an_engine_that_lost_step_gets_the_whole_document() {
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let id = s.alloc_id();
        let node = Node::new(id, "img.noise", "a");
        s.edit("add", [Edit::AddNode { node }]).unwrap();
        // Behind the session's back, as a bug would.
        s.engine_mut().apply([Edit::RemoveNode { id }]).unwrap();
        let pos = [1.0, 2.0];
        s.edit("move", [Edit::Move { node: id, pos }]).unwrap();
        let _ = s.cook_frame_with(None, &[], 0.0);
        assert_ne!(text(s.network()), text(s.engine().network()), "refused");
        let _ = s.cook_frame_with(None, &[], 0.1);
        assert_eq!(text(s.network()), text(s.engine().network()), "resent");
        let sent = s.sent;
        let _ = s.cook_frame_with(None, &[], 0.2);
        assert_eq!(s.sent, sent, "and only once");
    }

    /// A take of the Stage that ended in the show just before another
    /// project was loaded names the old project's layers: it is not
    /// handed to the new document's timeline.
    #[test]
    fn a_take_of_the_project_before_is_dropped() {
        use lsr_format::timeline::TimelineDoc;
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        crate::stage::tests::deck(&mut s);
        s.set_timeline(TimelineDoc::default(), true);
        let mut time = 0.0;
        let mut take = |s: &mut Session| {
            s.transport(TransportCommand::RecordStage(true));
            for _ in 0..10 {
                time += 1.0 / 60.0;
                s.cook_frame_with(None, &[], time).unwrap();
            }
            assert!(s.taking());
            s.transport(TransportCommand::RecordStage(false));
            time += 1.0 / 60.0;
            s.cook_frame_with(None, &[], time).unwrap();
            assert!(!s.taking());
        };
        take(&mut s);
        assert_eq!(s.take_stage_takes().len(), 1, "of the open project");
        take(&mut s);
        s.load(Network::default()).unwrap();
        assert!(s.take_stage_takes().is_empty(), "ended before the load");
    }

    /// A cue that fired in the show just before another project was
    /// loaded names the old project's nodes: its edits are not committed
    /// to the new document.
    #[test]
    fn a_cue_of_the_project_before_is_dropped() {
        use lsr_format::timeline::{Cue, CueAction, TimelineDoc};
        let Some(mut s) = crate::project::tests::engine() else {
            return;
        };
        let level = s.alloc_id();
        let node = Node::new(level, "img.level", "level1");
        s.edit("add", [Edit::AddNode { node }]).unwrap();
        let doc = TimelineDoc {
            length: 10.0,
            cues: vec![Cue {
                id: 1,
                name: "Dim".into(),
                t: Some(0.0),
                when: None,
                actions: vec![CueAction::Set {
                    node: level,
                    param: "brightness".into(),
                    value: serde_json::json!(0.25),
                }],
            }],
            ..TimelineDoc::default()
        };
        let fire = |s: &mut Session, time: f64| {
            s.set_timeline(doc.clone(), true);
            s.transport(TransportCommand::Toggle);
            s.cook_frame_with(None, &[], time).unwrap();
            assert!(s.timeline_report().cues[0].fired);
        };
        fire(&mut s, 0.0);
        assert_eq!(s.take_cue_edits().len(), 1, "the cue of the open project");
        fire(&mut s, 1.0);
        let mut net = Network::default();
        let other = net.alloc_id();
        let node = Node::new(other, "img.level", "b");
        net.apply(s.registry(), Edit::AddNode { node }).unwrap();
        s.load(net).unwrap();
        assert!(s.take_cue_edits().is_empty(), "fired before the load");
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
        s.cook_frame_with(Some(id), &[], 0.0).unwrap();
        assert!(s.stat(id).is_some(), "cooked, and reported");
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
        assert_eq!(id, other, "the new node has the old one's ID");
        // Until the show has loaded it, its report is about the old
        // network, whose nodes may share IDs with the new one's.
        assert!(s.waiting());
        assert!(s.stat(id).is_none() && s.stat(other).is_none());
        assert_eq!(s.frame(), 0, "a blank report");
        // Loaded but not cooked yet: not the old node's timing.
        s.cook_frame_with(None, &[], 0.05).unwrap();
        assert!(!s.waiting());
        assert!(s.stat(other).is_none(), "the old node's cook");
        s.cook_frame_with(Some(other), &[], 0.1).unwrap();
        assert!(!s.waiting());
        assert!(s.stat(other).is_some(), "the new network's results");
        assert_eq!(text(s.network()), text(s.engine().network()));
        assert!(s.network().node_by_name("b").is_some());
        assert!(!s.history().can_undo(), "the history starts afresh");
        assert!(s.revision() > revision && s.generation() > generation);
        assert!(!s.undo().unwrap());
    }
}
