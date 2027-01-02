//! What runs the show (PRD A78, `docs/design/engine-thread.md`).
//!
//! A [`Show`] owns the engine and, as they are moved here, the parts that
//! must keep their beat whatever the editor does. The editor tells it
//! things with [`Command`]s and reads back one [`ShowReport`] per frame;
//! it shares nothing else with it, so the show can run on its own thread.
//!
//! Commands wait for the show's next frame and are carried out at its
//! start, in the order sent. The report counts them
//! ([`ShowReport::commands`]), so the editor can tell whether a report
//! was made after something it sent.

use std::path::PathBuf;

use lsr_core::expr::EvalError;
use lsr_core::graph::{Edit, Network, NodeId};
use lsr_core::registry::Registry;
use lsr_format::timeline::TimelineDoc;
use lsr_gpu::engine::{Engine, OpLibrary};
use lsr_gpu::report::Report;
use lsr_timeline::{
    Fader, MoveRecorder, Moves, PlayState, Player, Reading, Recorder, Take, Transport,
};

use crate::backlog::Backlog;
use crate::clip_pictures::ClipPictures;
use crate::control_run::{ControlCommand, ControlReport, ControlRun};
use crate::output_windows::OutputHub;
use crate::panel_run::{PanelCommand, PanelReport, PanelRun};
use crate::pictures::{Pictures, PicturesReport};
use crate::present::{OutputsReport, Presenter};
use crate::record::{RecordCommand, RecordReport, RecordRun, RecordStatus};
use crate::show_test::log::{Parts, SharedLog};
use crate::stage_run::{StageCommand, StageReport, StageRun};
use crate::viewer::Mode;

/// How long a frame waits for its turn on the GPU device before it goes
/// ahead beside the editor (`lsr_gpu::gate`). The editor has the turn
/// while eframe uploads its frame and while it draws and presents it,
/// about a millisecond each. A frame that waited this long still makes
/// its refresh at 120 Hz, and an editor that takes longer must not hold
/// the show (PRD A78).
pub const TURN: std::time::Duration = std::time::Duration::from_millis(4);

/// What the editor tells the show. Commands take effect in the order
/// sent, at the start of the show's next frame.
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
    /// The format of the engine's images (a project's depth, PRD A112).
    Format(wgpu::TextureFormat),
    /// The timeline document to play. `fresh`: it belongs to another
    /// project, so the old one stops and its values go; otherwise the
    /// player keeps its place and takes the document in.
    Timeline {
        doc: Box<TimelineDoc>,
        fresh: bool,
    },
    Transport(TransportCommand),
    /// Carried out at the frame's beat.
    Stage(StageCommand),
    /// A widget of a Panel was moved (`panel_run.rs`).
    Panel(PanelCommand),
    Control(ControlCommand),
    /// A cue set the stored value of this parameter and takes it from
    /// what holds a live value on it (a mapped controller, a Stage launch,
    /// a hand in a Panel), so the stored value plays (PRD A107). A
    /// parameter the timeline has a value on stays the timeline's.
    Take {
        node: NodeId,
        param: String,
    },
    /// How the viewer shows the viewed node's image: its mode and its
    /// exposure in stops.
    Viewer(Mode, f32),
    Record(RecordCommand),
    /// What cooks every frame and gets a picture for the editor: the
    /// viewed node, and the window nodes the Outputs tab previews.
    View {
        viewed: Option<NodeId>,
        outputs: Vec<NodeId>,
    },
    /// Whether the Stage's clips get pictures: the Stage tab is shown
    /// (`clip_pictures.rs`).
    ClipPictures(bool),
    /// Where the output windows' surfaces come from (once).
    Outputs(OutputHub),
    /// Time every frame into this log, or stop (a show test,
    /// `show_test`).
    FrameLog(Option<SharedLog>),
}

/// What the timeline's transport bar can ask for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransportCommand {
    /// Back to the start; the timeline's live values are cleared.
    Stop,
    /// Play or pause.
    Toggle,
    /// Fire the next manual cue.
    Go,
    Seek(f64),
    Looping(bool),
    /// Record what the Stage's layers play into the timeline (PRD A98):
    /// on starts a take and the playhead; off ends the take, which reaches
    /// the editor as [`Event::Take`]. Stop ends it too.
    RecordStage(bool),
}

/// Something that happened in the show that the editor must not miss (a
/// report only says how things are now).
#[derive(Debug)]
pub enum Event {
    /// A cue fired that sets parameters: its label and edits, for the
    /// document to commit as one undo step. `commands`: how many commands
    /// the show had carried out when it fired, so the editor can tell a
    /// cue of the project it has since replaced.
    CueEdit {
        commands: u64,
        label: String,
        edits: Vec<Edit>,
    },
    /// A take of the Stage ended: what the layers played and what a hand
    /// did with the faders (`moves`), for the document
    /// to put into its timeline as one undo step. `commands` as above.
    Take {
        commands: u64,
        take: Take,
        moves: Moves,
    },
}

/// One cue as the player has it.
#[derive(Debug, Default)]
pub struct CueState {
    pub fired: bool,
    /// Waiting for its condition.
    pub armed: bool,
    code: Option<EvalError>,
    /// The condition's error, empty when there is none.
    pub error: String,
}

/// A take of the Stage under way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Recording {
    /// The stretch of the timeline recorded since the playhead last
    /// jumped or wrapped; `None` while it waits for the playhead to move.
    pub span: Option<(f64, f64)>,
    /// How often a layer changed what it plays: by a launch, the
    /// timeline, or the channel its Target follows.
    pub launches: usize,
    /// How often a fader was taken in hand.
    pub faders: usize,
}

/// The timeline player, as the Timeline tab shows it.
#[derive(Debug)]
pub struct TimelineReport {
    /// The player's transport as it was after the frame's tick.
    pub transport: Transport,
    /// Tracks and cue actions left out, and why.
    pub problems: Vec<String>,
    /// By cue index of the document the player has.
    pub cues: Vec<CueState>,
    /// The cue the playhead is at.
    pub current: Option<usize>,
    /// The Stage is being recorded.
    pub recording: Option<Recording>,
    /// The parameters the player has a value on, and the value
    /// (`Player::holds`): a cue does not take these ([`Command::Take`]).
    pub holds: Vec<(NodeId, String, serde_json::Value)>,
}

impl Default for TimelineReport {
    fn default() -> Self {
        Self {
            transport: Transport::new(0.0),
            problems: Vec::new(),
            cues: Vec::new(),
            current: None,
            recording: None,
            holds: Vec::new(),
        }
    }
}

impl TimelineReport {
    /// Refilled in place: allocates only when the problems, a cue's error
    /// or the parameters held change.
    fn fill(&mut self, player: &Player) {
        self.transport.clone_from(&player.transport);
        let mut n = 0;
        for (node, param, value) in player.holds() {
            match self.holds.get_mut(n) {
                Some(h) => {
                    h.0 = node;
                    if h.1 != param {
                        param.clone_into(&mut h.1);
                    }
                    lsr_core::graph::assign_value(&mut h.2, value);
                }
                None => self.holds.push((node, param.to_owned(), value.clone())),
            }
            n += 1;
        }
        self.holds.truncate(n);
        let tl = player.timeline();
        self.current = tl.current();
        if self.problems != tl.problems() {
            self.problems.clear();
            self.problems.extend_from_slice(tl.problems());
        }
        self.cues
            .resize_with(tl.doc().cues.len(), CueState::default);
        for (i, c) in self.cues.iter_mut().enumerate() {
            c.fired = tl.fired(i);
            c.armed = tl.armed(i);
            let code = tl.cue_error_code(i);
            if code != c.code {
                c.code = code;
                c.error = tl.cue_error(i).unwrap_or_default();
            }
        }
    }
}

/// What the show did last frame, as the editor reads it.
#[derive(Debug, Default)]
pub struct ShowReport {
    /// How many commands the show had carried out when it made this
    /// report: it knows of everything sent up to that one.
    pub commands: u64,
    /// The show's time at this frame, in seconds.
    pub time: f64,
    /// How many node cooks the show has done since it started: more than
    /// in the report before means something cooked since.
    pub cooked: u64,
    /// Why the frame's cook failed (empty when it did not).
    pub error: String,
    /// What the engine cooked.
    pub cook: Report,
    /// The engine refused edits the document had committed: its network
    /// is no longer the document's, and the editor must send all of it.
    pub lost_step: bool,
    pub timeline: TimelineReport,
    pub stage: StageReport,
    pub panel: PanelReport,
    pub control: ControlReport,
    pub pictures: PicturesReport,
    pub record: RecordReport,
    pub outputs: OutputsReport,
}

/// See the module docs.
pub struct Show {
    engine: Engine,
    report: ShowReport,
    events: Vec<Event>,
    /// Commands waiting for the next frame.
    pending: Vec<Command>,
    /// See [`ShowReport`], which is given these every frame: the report
    /// itself may be another buffer each frame, so nothing is kept in it.
    commands: u64,
    lost_step: bool,
    cooked: u64,
    /// See [`Command::View`].
    viewed: Option<NodeId>,
    outputs: Vec<NodeId>,
    /// The timeline player, from the first [`Command::Timeline`] on.
    player: Option<Player>,
    /// The network shape the player was bound at.
    bound: (usize, u64),
    stage: StageRun,
    /// The take of the Stage under way ([`TransportCommand::RecordStage`]).
    recorder: Recorder,
    /// The take's part for the deck's faders (PRD A100).
    mover: MoveRecorder,
    /// This frame's faders (keeps its capacity).
    faders: Vec<Fader>,
    panel: PanelRun,
    control: ControlRun,
    pictures: Pictures,
    clip_pictures: ClipPictures,
    record: RecordRun,
    /// The output windows' surfaces.
    presenter: Presenter,
    /// The first output window paced the last frame by its display.
    paced: bool,
    /// The frames no window paced that the GPU has not finished.
    backlog: Backlog,
    /// Nodes cooked this frame besides the viewed one (reused).
    extra: Vec<NodeId>,
    /// The pad grid's presses this frame (keeps its capacity).
    pad_commands: Vec<StageCommand>,
    /// See [`Self::animating`].
    animating: bool,
    /// See [`Command::FrameLog`].
    log: Option<SharedLog>,
}

// The show moves to a thread of its own (A78): everything in it must be
// free to go there.
const _: fn() = || {
    fn send<T: Send>() {}
    send::<Show>();
};

/// A network's node count and ID sum: it moves when nodes come or go, and
/// the timeline then binds its tracks and cues again.
fn shape(net: &Network) -> (usize, u64) {
    let sum = net.nodes().fold(0u64, |s, n| s.wrapping_add(n.id.0 + 1));
    (net.nodes().count(), sum)
}

/// One frame of a take of the Stage: the slot each layer of every deck
/// of `stage` plays (its `target`, live values included), whoever chose
/// it: a launch, the timeline, or the channel or expression the Target
/// follows (PRD A103). Call it after the frame's cook: a channel's value
/// is then this frame's, as the layer read it. Allocates nothing
/// ([`Recorder`]).
pub(crate) fn record_stage(
    recorder: &mut Recorder,
    motion: lsr_timeline::Motion,
    stage: Option<&lsr_stage::Stage>,
    engine: &Engine,
) {
    let layers = stage
        .into_iter()
        .flat_map(lsr_stage::Stage::own_decks)
        .flat_map(|d| &d.layers)
        .map(|l| l.node);
    recorder.frame(motion, layers, |layer| {
        engine
            .param_number(layer, "target", true)
            .map(lsr_stage::played)
    });
}

/// A take's first part of a frame for the faders of every deck of `stage`
/// (PRD A100, A103), before the timeline sets its values: which of them a
/// hand has moved since the last frame ended. A fader that follows a
/// channel or an expression is left out. `faders` is scratch space;
/// allocates nothing once it has its capacity ([`MoveRecorder`]).
pub(crate) fn touch_faders(
    mover: &mut MoveRecorder,
    faders: &mut Vec<Fader>,
    stage: Option<&lsr_stage::Stage>,
    engine: &Engine,
    player: &Player,
) {
    faders.clear();
    let all = stage
        .into_iter()
        .flat_map(lsr_stage::Stage::own_decks)
        .flat_map(lsr_stage::Deck::faders);
    for (node, param) in all {
        let fader = Fader { node, param };
        // A group's faders are in its deck and in the deck it is in.
        if !faders.contains(&fader) && !fader_driven(engine, fader) {
            faders.push(fader);
        }
    }
    mover.touch(faders.iter().copied(), |f| read_fader(engine, player, f));
}

/// The take's second part, when every value of the frame is set: what the
/// faders in a hand are now.
pub(crate) fn record_faders(mover: &mut MoveRecorder, engine: &Engine, player: &Player) {
    mover.frame(player.motion(), |f| read_fader(engine, player, f));
}

/// A fader as a take reads it (`lsr_timeline::moves`). A live value on it
/// that the timeline did not set is a hand's (a mapped controller's).
fn read_fader(engine: &Engine, player: &Player, fader: Fader) -> Option<Reading> {
    let live = engine.live_values().get(fader.node, fader.param);
    let hand = live
        .filter(|l| player.applied(fader.node, fader.param) != Some(*l))
        .and_then(serde_json::Value::as_f64);
    Some(Reading {
        stored: engine.param_number(fader.node, fader.param, false)?,
        hand,
        value: engine.param_number(fader.node, fader.param, true)?,
    })
}

/// The fader follows a channel or an expression: no hand moves it.
fn fader_driven(engine: &Engine, fader: Fader) -> bool {
    engine
        .network()
        .node(fader.node)
        .and_then(|n| n.params.get(fader.param))
        .is_some_and(|p| p.bind.is_some() || p.expr.is_some())
}

impl Show {
    pub fn new(engine: Engine) -> Self {
        let mut report = ShowReport::default();
        engine.report(&mut report.cook);
        Self {
            engine,
            report,
            events: Vec::new(),
            pending: Vec::new(),
            commands: 0,
            lost_step: false,
            cooked: 0,
            viewed: None,
            outputs: Vec::new(),
            player: None,
            bound: (0, 0),
            stage: StageRun::default(),
            recorder: Recorder::default(),
            mover: MoveRecorder::default(),
            faders: Vec::with_capacity(256),
            panel: PanelRun::default(),
            control: ControlRun::default(),
            pictures: Pictures::default(),
            clip_pictures: ClipPictures::default(),
            record: RecordRun::default(),
            presenter: Presenter::default(),
            paced: false,
            backlog: Backlog::default(),
            extra: Vec::new(),
            pad_commands: Vec::with_capacity(64),
            animating: true,
            log: None,
        }
    }

    /// Queues `command` for the start of the next frame.
    pub fn send(&mut self, command: Command) {
        self.pending.push(command);
    }

    /// Carries out the commands waiting (keeping the queue's capacity).
    fn run_pending(&mut self) {
        let mut pending = std::mem::take(&mut self.pending);
        for command in pending.drain(..) {
            self.run(command);
            self.commands += 1;
        }
        self.pending = pending;
    }

    /// Carries out the commands waiting without cooking a frame, for
    /// tests that look at the engine between frames.
    #[cfg(test)]
    pub fn settle(&mut self) {
        self.run_pending();
    }

    /// Carries out one command.
    fn run(&mut self, command: Command) {
        match command {
            Command::Apply(edits) => {
                if let Err(e) = self.engine.apply(edits) {
                    // Both sides apply the same edits to the same network,
                    // so this is a bug. The document is the truth.
                    log::error!("the engine lost step with the document: {e}");
                    self.lost_step = true;
                }
            }
            Command::Load(net) => {
                match self.engine.load(net) {
                    Ok(()) => self.lost_step = false,
                    Err(e) => log::error!("the engine refused the document's network: {e}"),
                }
                // Node IDs start again: what played on the old network's
                // nodes must not play on the new ones.
                self.stage.forget_network();
                self.panel.forget_network();
                self.clip_pictures.forget_network();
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
            Command::Format(format) => self.engine.set_format(format),
            Command::Timeline { doc, fresh } => {
                if fresh && let Some(mut old) = self.player.take() {
                    old.stop(&mut self.engine);
                    // A take of the project before is no use to this one
                    // (the app ends a take before it leaves a project).
                    self.recorder.finish();
                    self.mover.finish();
                }
                match &mut self.player {
                    Some(p) => p.rebind(*doc, &mut self.engine),
                    None => {
                        let mut p = Player::new(*doc, &self.engine);
                        // Cue edits are undo steps: the document commits them.
                        p.hand_over_cue_edits();
                        self.player = Some(p);
                    }
                }
                self.bound = shape(self.engine.network());
            }
            Command::Transport(command) => {
                if matches!(
                    command,
                    TransportCommand::Stop | TransportCommand::RecordStage(false)
                ) {
                    self.end_take();
                }
                let Some(p) = &mut self.player else { return };
                match command {
                    TransportCommand::Stop => p.stop(&mut self.engine),
                    TransportCommand::Toggle => p.transport.toggle(),
                    TransportCommand::Go => p.go(),
                    TransportCommand::Seek(t) => p.transport.seek(t, false),
                    TransportCommand::Looping(on) => p.transport.looping = on,
                    TransportCommand::RecordStage(true) => {
                        // Sized for the layers of every deck.
                        let layers = self
                            .stage
                            .model()
                            .map_or(0, |s| s.own_decks().map(|d| d.layers.len()).sum::<usize>());
                        self.recorder.arm_for(layers.max(8));
                        self.mover.arm();
                        p.transport.play();
                    }
                    TransportCommand::RecordStage(false) => {}
                }
            }
            Command::Stage(command) => self.stage.send(command),
            Command::Panel(command) => self.panel.run(&mut self.engine, command),
            Command::Control(command) => self.control.run(&mut self.engine, command),
            Command::Take { node, param } => self.take(node, &param),
            Command::Viewer(mode, ev) => self.pictures.set_viewer(mode, ev),
            Command::Record(command) => self.record.run(command),
            Command::View { viewed, outputs } => {
                self.viewed = viewed;
                self.outputs = outputs;
            }
            Command::ClipPictures(wanted) => self.clip_pictures.want(wanted),
            Command::Outputs(hub) => self.presenter.set_hub(hub),
            Command::FrameLog(log) => self.log = log,
        }
    }

    /// See [`Command::Take`]. The writers of live values are told, so
    /// none refreshes what it set or reports it for a save to store; the
    /// next move of a control writes again. Where the timeline has a value
    /// on the parameter that value is the live one from here (also where a
    /// controller had set another over it): the cue's shows once the
    /// timeline lets go.
    fn take(&mut self, node: NodeId, param: &str) {
        self.control.let_go(node, param);
        if param == lsr_ops_cmp::widgets::VALUE {
            self.panel
                .run(&mut self.engine, PanelCommand::LetGo { widget: node });
        }
        let track = self.player.as_ref().and_then(|p| p.applied(node, param));
        // A launch is let go by the Stage's own frame; over a track the
        // editor's Stage does it when it sees the edit (A80).
        if track.is_none() && param == "target" {
            self.stage.send(StageCommand::LetGo { layer: node });
        }
        self.engine.set_live(node, param, track);
    }

    /// Ends the take under way, if any, and hands it to the editor. The
    /// timeline is as long again as its document says, or as the take.
    fn end_take(&mut self) {
        if !self.recorder.armed() {
            return;
        }
        let take = self.recorder.finish();
        let moves = self.mover.finish();
        if let Some(p) = &mut self.player {
            let end = take.end().max(moves.end()).ceil();
            p.transport.length = p.timeline().doc().length.max(end);
            // The faders a hand had are the timeline's again.
            p.release();
        }
        if !take.is_empty() || !moves.is_empty() {
            self.events.push(Event::Take {
                commands: self.commands,
                take,
                moves,
            });
        }
    }

    /// What happened since the last call, oldest first.
    pub fn take_events(&mut self) -> std::vec::Drain<'_, Event> {
        self.events.drain(..)
    }

    /// One frame at `time`: carries out the commands waiting, runs what
    /// keeps the show's beat, cooks the viewed node and the outputs (see
    /// [`Engine::cook_frame_with`]), draws their pictures and fills the
    /// report.
    pub fn frame(&mut self, time: f64) {
        let began = std::time::Instant::now();
        // The frame works on the GPU device, in turn with the editor's
        // painting (`lsr_gpu::gate`): a section, set aside where the
        // frame waits for a display (`present.rs`). The editor configures
        // no surface meanwhile.
        let waited = lsr_gpu::gate::waited();
        let _working = lsr_gpu::gate::working(TURN);
        let waited = (lsr_gpu::gate::waited() - waited).as_secs_f32() * 1e3;
        self.run_pending();
        self.panel.frame(&self.engine);
        self.presenter.intake(self.engine.device());
        self.extra.clear();
        self.extra.extend_from_slice(&self.outputs);
        // A node with a window open cooks whether or not it is viewed.
        self.extra.extend(self.presenter.nodes());
        // What arrived on the controls first: the rest of the frame sees it.
        self.control.frame(&mut self.engine);
        // The pad grid's presses go to the Stage as the tab's clicks do
        // (PRD A114), on the deck as read last frame.
        self.pad_commands.clear();
        let pads = &mut self.pad_commands;
        self.control
            .pad_commands(self.stage.deck(), |c| pads.push(c));
        for c in self.pad_commands.drain(..) {
            self.stage.send(c);
        }
        if let Some(p) = &mut self.player {
            let now = shape(self.engine.network());
            if now != self.bound {
                self.bound = now;
                let doc = p.timeline().doc().clone();
                p.rebind(doc, &mut self.engine);
            }
            // A take does not end where the timeline does: it grows.
            if self.recorder.armed() && p.transport.time() + 1.0 >= p.transport.length {
                p.transport.length = p.transport.time() + 60.0;
            }
            // A take: a fader a hand moved since the last frame is the
            // hand's from here to the end of the pass, and the timeline
            // keeps off it (PRD A100).
            if self.mover.armed() {
                touch_faders(
                    &mut self.mover,
                    &mut self.faders,
                    self.stage.model(),
                    &self.engine,
                    p,
                );
                p.release();
                for f in self.mover.held() {
                    p.hold(&mut self.engine, f.node, f.param);
                }
            }
            p.tick(&mut self.engine, time);
            let commands = self.commands;
            for (label, edits) in p.take_cue_edits() {
                // A cue that sets a fader of the deck is the timeline's
                // doing: when its edit comes back from the document, a
                // take does not read it as a hand.
                for edit in &edits {
                    if let Edit::SetParam {
                        node,
                        param,
                        value: Some(value),
                    } = edit
                        && let Some(stored) = value.value.as_f64()
                        && let Some(f) = self
                            .faders
                            .iter()
                            .find(|f| f.node == *node && f.param == param)
                    {
                        self.mover.expect(*f, stored);
                    }
                }
                self.events.push(Event::CueEdit {
                    commands,
                    label,
                    edits,
                });
            }
            // What cue conditions and the chased clock read cooks too.
            self.extra.extend_from_slice(p.watched());
        }
        // The Stage's deck cooks whatever node is viewed.
        self.extra.extend(self.stage.frame(&mut self.engine, time));
        self.extra.extend(self.stage.clip_texts());
        // A take reads what the faders in a hand are now.
        if let Some(p) = &self.player {
            record_faders(&mut self.mover, &self.engine, p);
        }
        // A clip that has not played cooks once in a while for its still.
        self.extra.extend(
            self.clip_pictures
                .still(&self.engine, self.stage.deck(), time),
        );
        let viewed = self.viewed;
        let cook_began = std::time::Instant::now();
        let before_ms = (((cook_began - began).as_secs_f64() * 1e3) as f32 - waited).max(0.0);
        let cooked = self.engine.cook_frame_with(viewed, &self.extra, time);
        let cook_ms = (cook_began.elapsed().as_secs_f64() * 1e3) as f32;
        // The pads light what the layers play after this cook.
        let engine = &self.engine;
        self.control.pad_lights(self.stage.deck(), |l| {
            engine
                .status(l.node)
                .and_then(lsr_stage::LayerStatus::parse)
        });
        // A take reads what the layers play now: launches of this frame,
        // and what the channels a Target follows chose in this cook.
        if let Some(p) = &self.player {
            record_stage(
                &mut self.recorder,
                p.motion(),
                self.stage.model(),
                &self.engine,
            );
        }
        let report = &mut self.report;
        report.error.clear();
        let any = match &cooked {
            Ok(n) => {
                self.cooked += *n as u64;
                *n > 0
            }
            Err(e) => {
                use std::fmt::Write as _;
                let _ = write!(report.error, "{e}");
                false
            }
        };
        report.commands = self.commands;
        report.lost_step = self.lost_step;
        report.time = time;
        report.cooked = self.cooked;
        self.engine.report(&mut report.cook);
        if let Some(p) = &self.player {
            report.timeline.fill(p);
        }
        report.timeline.recording = self.recorder.armed().then(|| Recording {
            span: self.recorder.span(),
            launches: self.recorder.changed(),
            faders: self.mover.runs(),
        });
        self.stage.report(&mut report.stage);
        self.panel.report(&self.engine, &mut report.panel);
        self.control.report(&mut report.control);
        self.pictures.frame(
            &self.engine,
            viewed,
            &self.outputs,
            any,
            &mut report.pictures,
        );
        self.clip_pictures
            .frame(&self.engine, time, &mut report.pictures.clips);
        // Every show frame is a frame of the movie.
        let image = viewed.and_then(|v| self.engine.result(v));
        self.record
            .frame(self.engine.device(), self.engine.queue(), image);
        self.record.report(&mut report.record);
        // Last: the first window waits here for its display.
        self.paced = self.presenter.frame(&self.engine, any, &mut report.outputs);
        if any && !self.paced {
            self.backlog.add(self.engine.queue());
        }
        self.animating = any
            || report.stage.busy
            || self.clip_pictures.waiting()
            || report.control.waiting
            || report.record.status != RecordStatus::Idle
            || report.timeline.transport.state() == PlayState::Playing;
        if let Some(log) = &self.log {
            let outputs = &report.outputs;
            let parts = Parts {
                before_ms,
                cook_ms,
                acquire_first_ms: outputs.acquire_first_ms,
                acquire_rest_ms: outputs.acquire_rest_ms,
                draw_ms: outputs.draw_ms,
                present_ms: outputs.present_ms,
                turn_ms: waited + outputs.turn_ms,
            };
            log.lock().frame(began, parts);
        }
    }

    /// Whether the next frame has something to do without the show being
    /// told anything: something cooked at the last one (what cooks by
    /// itself cooks again), the timeline plays, the Stage waits for a
    /// return or runs its autopilot, a recording runs or closes, or a
    /// control server is starting. A show that is not animating may sleep
    /// until it is told something (`show_thread.rs`).
    pub fn animating(&self) -> bool {
        self.animating
    }

    /// An output window paced the last frame by its display: the next
    /// may start at once (`present.rs`).
    pub fn paced(&self) -> bool {
        self.paced
    }

    /// The GPU is frames behind (`backlog.rs`): a show no window paces
    /// waits before it makes another.
    pub fn behind(&self) -> bool {
        self.backlog.full(self.engine.device())
    }

    /// The time between two frames when no window paces them.
    pub fn period(&self) -> std::time::Duration {
        self.presenter.period()
    }

    pub fn report(&self) -> &ShowReport {
        &self.report
    }

    /// Hands over the report of the last frame and takes `other` to fill
    /// at the next one: every frame writes all of a report, so any buffer
    /// will do.
    pub fn swap_report(&mut self, other: &mut ShowReport) {
        std::mem::swap(&mut self.report, other);
    }

    /// The engine, for tests to compare with the document.
    #[cfg(test)]
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// The engine, for tests to act as a writer inside the show.
    #[cfg(test)]
    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }
}
