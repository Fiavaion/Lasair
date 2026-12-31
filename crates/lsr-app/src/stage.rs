//! The Stage tab (M3, FR-S1, FR-S8): the clip grid of the Stage deck, a
//! view and controller over the graph (decision A54). Launches are live
//! state (A80) and run in the show (A78, `stage_run.rs`): the tab sends
//! [`StageCommand`]s and reads what plays from the show's report. They are
//! no undo steps and do not mark the project unsaved; Save stores what
//! plays ([`StagePanel::stored_values`]). A real edit of a layer's stored
//! `target` (the Parameters panel, undo, the agent, a cue) hands the layer
//! back to it: the tab, which has the undo history, tells the show to let
//! go. The layers switch, quantise and fade inside their own cooks. The
//! autopilot, one-shot returns and flash releases are app behaviour (not
//! run by `lasair render`).
//!
//! The tab learns of a launch from the report, a frame or two after it was
//! asked for: an edit of the layer's `target` committed in between is not
//! seen as an edit after the launch, and the launch plays on.
//!
//! **Edit clips** turns each clip into its fields (label, launch mode,
//! length, its own transition): ordinary undoable edits of the layer's
//! `slots` text, and no launch happens while it is on.

use crate::session::Session;
use crate::stage_run::StageCommand;
use egui::Ui;
use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_stage::{
    ClipTransition, Deck, Launch, LaunchMode, Layer, LayerStatus, SlotSettings, Stage,
};
use serde_json::{Value, json};

/// Grid cell size: a clip's picture over its label.
const CELL: egui::Vec2 = egui::vec2(96.0, 74.0);
/// The height of the label's strip at the bottom of a cell.
const LABEL: f32 = 18.0;

/// A layer the show's Stage launched on, as the tab follows it: the
/// layer's stored `target` parameter as last seen (to tell a real edit of
/// it from the Stage's own playing).
#[derive(Debug)]
struct Launched {
    layer: NodeId,
    base: Option<Param>,
    /// The show was told to let go of it; it leaves with the report that
    /// has done so.
    let_go: bool,
}

#[derive(Debug, Default)]
pub struct StagePanel {
    /// A flash clip held down: (layer, slot).
    held: Option<(NodeId, usize)>,
    message: Option<String>,
    /// The Stage model and the document revision it was read at: read
    /// again only when the network changes, so a frame allocates nothing.
    /// The live targets are put on it every time it is taken.
    model: Option<(u64, Stage)>,
    /// The layers the show's Stage launched on, one entry each.
    launched: Vec<Launched>,
    /// The session's [`Session::generation`] all of the above belongs to.
    generation: u64,
    /// The undo step in which the last save stored what plays
    /// ([`crate::project::ProjectState::store_step`]).
    store_step: Option<u64>,
    /// The newest undo step seen on top of the history (stamps only grow):
    /// a newer one was committed since.
    newest_step: u64,
    /// The undo and the redo step when the history was last looked at:
    /// which step moved since ([`moved_step`]).
    steps: (Option<u64>, Option<u64>),
    /// Edit clips: the grid shows each clip's fields instead of launching.
    editing: bool,
    /// Batch results to use as clips (FR-B3).
    bin: crate::media_bin::MediaBinPanel,
    /// The clips' pictures, as the show draws them (FR-S2).
    thumbs: crate::clip_pictures::ClipThumbs,
    /// The tab was drawn since [`Self::frame`] last ran: the show makes
    /// clip pictures only while it is.
    shown: bool,
    /// An effect pressed in a strip, for the app to select.
    pub select: Option<NodeId>,
}

/// The first empty clip slot of the deck's top layer.
fn free_slot(deck: &Deck) -> Option<(NodeId, usize)> {
    let layer = deck.layers.last()?;
    (0..lsr_stage::SLOTS)
        .find(|s| layer.clip(*s).is_none())
        .map(|s| (layer.node, s))
}

/// The first deck's beat position (for cues), as [`now`] reads it; seconds
/// at 120 BPM without a deck.
pub fn show_beat(engine: &Session, time: f64) -> f64 {
    match Stage::read(engine.network(), engine.registry()).deck() {
        Some(deck) => now(engine, deck, time),
        None => lsr_stage::beat_position(None, None, time),
    }
}

/// The deck's beat position: its clock's `beat` + `beat_phase` at the last
/// cook, or seconds at 120 BPM without one.
fn now(engine: &Session, deck: &Deck, time: f64) -> f64 {
    let ch = deck.clock().and_then(|c| engine.channels(c));
    lsr_stage::beat_position(
        ch.and_then(|c| c.value("beat")),
        ch.and_then(|c| c.value("beat_phase")),
        time,
    )
}

/// The edits a save applies to store live state (`ProjectState::save`'s
/// `store`): mapped values, then what the Stage plays.
pub fn stored_values(stage: &StagePanel, engine: &Session) -> Vec<Edit> {
    let mut store = crate::mappings::stored_values(engine);
    store.extend(stage.stored_values(engine));
    store
}

/// The undo step that moved between two looks at the history, each the
/// (undo, redo) steps then: the one undone (it is the redo step now), or
/// the one committed or redone (the undo step now). `None` when nothing
/// moved.
pub(crate) fn moved_step(
    before: (Option<u64>, Option<u64>),
    now: (Option<u64>, Option<u64>),
) -> Option<u64> {
    if now.1.is_some() && now.1 == before.0 {
        now.1
    } else if now.0 != before.0 {
        now.0
    } else {
        None
    }
}

/// Puts the layers' live targets on `stage` (allocates nothing).
fn follow_live(engine: &Session, stage: &mut Stage) {
    let live = engine.live_values();
    stage.follow_live(|n| live.get(n, "target").and_then(lsr_stage::target_of));
}

/// `base` (a stored parameter, if any) with its value replaced by `value`;
/// a binding or expression stays.
fn with_value(base: Option<&Param>, value: &Value) -> Param {
    let mut p = base
        .cloned()
        .unwrap_or_else(|| Param::constant(value.clone()));
    p.value = value.clone();
    p
}

const FADER_HELP: &str = "While a take is recorded (the disc), a move of this fader is kept in \
     the timeline from the moment you move it. Outside a take a fader the timeline plays \
     stays with its track: record a take, or stop the timeline, to change it";

const LEVEL_HELP: &str = "The layer's level: its opacity in the Mixer it is wired into. Recorded \
     in a take like the deck's faders";

/// What a fader is now: the live value on it (a timeline track, a mapped
/// controller), else its stored value.
fn fader_now(engine: &Session, node: NodeId, param: &str, stored: f64) -> f64 {
    engine
        .live_value(node, param)
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(stored)
}

const DRIVEN_HELP: &str = "Follows a channel or an expression: change it in the Parameters \
     panel, where the binding is";
const BLEND_HELP: &str = "How this is combined with what is below it in the Mixer (its Blend \
     for this input)";
const CHAIN_HELP: &str = "The nodes the picture passes from here to the Mixer, in order. Wire \
     an image node or a Pack in between in the Patch tab to add one";
const SIDE_HELP: &str = "The side of the deck's crossfader this is on: A shows at 0, B at 1, \
     both in the middle. With no side the crossfader leaves it alone";

/// Whether `node.param` follows a channel or an expression: the tab shows
/// it and does not change it (an edit here would take the binding away).
fn driven(engine: &Session, node: NodeId, param: &str) -> bool {
    engine
        .network()
        .node(node)
        .and_then(|n| n.params.get(param))
        .is_some_and(|p| p.bind.is_some() || p.expr.is_some())
}

/// A fader as the tab shows it, and whether it can be moved here: what a
/// driven fader read at the last cook, else [`fader_now`].
fn fader_shown(engine: &Session, node: NodeId, param: &str, stored: f64) -> (f64, bool) {
    if driven(engine, node, param) {
        let v = engine.param_number(node, param, true).unwrap_or(stored);
        return (v, false);
    }
    (fader_now(engine, node, param, stored), true)
}

/// A menu parameter of a Mixer's input as a strip of the tab shows it. (A
/// menu cannot follow a channel or an expression, so it is never driven.)
#[derive(Debug, PartialEq)]
struct StripMenu<'a> {
    options: &'a [String],
    /// What plays: a live value on it, else the stored one.
    now: &'a str,
}

fn strip_menu<'a>(engine: &'a Session, node: NodeId, param: &str) -> Option<StripMenu<'a>> {
    let (net, reg) = (engine.network(), engine.registry());
    let schema = reg.get(&net.node(node)?.type_id)?;
    let lsr_core::registry::ParamKind::Menu { options } =
        &schema.params.iter().find(|p| p.name == param)?.kind
    else {
        return None;
    };
    let now = engine
        .live_value(node, param)
        .or_else(|| net.param_value(reg, node, param))
        .and_then(Value::as_str)?;
    Some(StripMenu { options, now })
}

/// A crossfader side in words.
fn side_label(side: &str) -> &str {
    match side {
        "a" => "side A",
        "b" => "side B",
        _ => "no side",
    }
}

/// Draws the menu of `node.param` in a strip; gives the option chosen, if
/// another than the one it has was.
fn strip_combo(
    ui: &mut Ui,
    engine: &Session,
    (node, param): (NodeId, &'static str),
    label: fn(&str) -> &str,
    help: &str,
) -> Option<Edit> {
    let menu = strip_menu(engine, node, param)?;
    let mut chosen = None;
    egui::ComboBox::from_id_salt(("strip", node, param))
        .selected_text(label(menu.now))
        .width(72.0)
        .show_ui(ui, |ui| {
            for option in menu.options {
                let on = option == menu.now;
                if ui.selectable_label(on, label(option)).clicked() && !on {
                    chosen = Some(option.clone());
                }
            }
        })
        .response
        .on_hover_text(help);
    chosen.map(|option| strip_edit(node, param, &option))
}

/// Draws the effects of a strip as buttons, in the order the picture
/// passes them; gives the one pressed. Nothing without effects.
fn strip_chain(ui: &mut Ui, engine: &Session, chain: &[NodeId]) -> Option<NodeId> {
    if chain.is_empty() {
        return None;
    }
    let mut pressed = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.weak("Effects").on_hover_text(CHAIN_HELP);
        for id in chain {
            let Some(node) = engine.network().node(*id) else {
                continue;
            };
            let kind = engine
                .registry()
                .get(&node.type_id)
                .map_or(node.type_id.as_str(), |s| s.label.as_str());
            if ui
                .small_button(&node.name)
                .on_hover_text(format!("{kind}: select it, for its parameters"))
                .clicked()
            {
                pressed = Some(*id);
            }
        }
    });
    pressed
}

/// The edit a strip's menu makes.
fn strip_edit(node: NodeId, param: &str, option: &str) -> Edit {
    Edit::SetParam {
        node,
        param: param.into(),
        value: Some(Param::constant(json!(option))),
    }
}

impl StagePanel {
    /// The Stage model, taken out of the cache (put it back after use),
    /// with what plays now; read again only if the network changed since,
    /// when launches whose layer's `target` was really edited are released.
    fn take_model(&mut self, engine: &mut Session) -> (u64, Stage) {
        if self.generation != engine.generation() {
            self.forget_network(engine.generation());
        }
        let rev = engine.revision();
        let mut model = match self.model.take() {
            Some(m) if m.0 == rev => m,
            _ => {
                self.release_edited(engine);
                let (net, reg) = (engine.network(), engine.registry());
                let mut stage = Stage::read(net, reg);
                stage.find_chains(net, reg);
                (rev, stage)
            }
        };
        follow_live(engine, &mut model.1);
        model
    }

    /// Another network was loaded: node IDs start again there, so nothing
    /// remembered about launches applies (the show forgot its own half
    /// when it loaded the network).
    fn forget_network(&mut self, generation: u64) {
        self.generation = generation;
        self.held = None;
        self.message = None;
        self.model = None;
        self.launched.clear();
        self.store_step = None;
    }

    /// Tells the Stage which undo step the last save stored live values in
    /// (call it after every save, before the Stage is next shown or run).
    pub fn saved_in(&mut self, store_step: Option<u64>) {
        self.store_step = store_step;
    }

    /// After the network changed: the Stage lets go of a layer whose
    /// `target` was really edited since it launched on it (the Parameters
    /// panel, undo or redo, the agent, a cue), so the edit plays, and
    /// forgets the layer's pending return. A real edit is one that changed
    /// the stored parameter, or a newly committed step that set it, even to
    /// the value it had. Save storing what plays, and undoing or redoing
    /// that step, is not one: the launch stays. Layers that are gone are
    /// forgotten.
    fn release_edited(&mut self, engine: &mut Session) {
        let history = engine.history();
        let (undo, redo) = (history.undo_stamp(), history.redo_stamp());
        // Save's step is the one that moved: just committed or redone
        // (undo would revert it), or just undone. A step above it that was
        // undone leaves it at the top without having moved it.
        let by_save =
            self.store_step.is_some() && moved_step(self.steps, (undo, redo)) == self.store_step;
        self.steps = (undo, redo);
        let committed = undo.is_some_and(|step| step > self.newest_step);
        if let Some(step) = undo {
            self.newest_step = self.newest_step.max(step);
        }
        self.launched.retain_mut(|l| {
            let Some(node) = engine.network().node(l.layer) else {
                return false;
            };
            if l.let_go {
                return true;
            }
            let now = node.params.get("target");
            let changed = now != l.base.as_ref();
            if by_save {
                if changed {
                    l.base = now.cloned();
                }
                return true;
            }
            if !changed && !(committed && engine.history().undo_step_sets(l.layer, "target")) {
                return true;
            }
            engine.stage(StageCommand::LetGo { layer: l.layer });
            l.let_go = true;
            true
        });
    }

    /// Takes in the layers the show's Stage launched on, from a report
    /// that has everything this tab asked for. A layer new here starts
    /// from the document as it is now: the steps committed so far are not
    /// edits after its launch.
    fn follow_show(&mut self, engine: &Session) {
        if !engine.stage_settled() {
            return;
        }
        let launched = &engine.stage_report().launched;
        // The steady case: the same layers, nothing to do or allocate.
        if launched.len() == self.launched.len()
            && launched
                .iter()
                .zip(&self.launched)
                .all(|(a, b)| a.layer == b.layer && !b.let_go)
        {
            return;
        }
        self.launched
            .retain(|l| launched.iter().any(|r| r.layer == l.layer));
        for r in launched {
            match self.launched.iter_mut().find(|l| l.layer == r.layer) {
                // Launched on again after it was let go.
                Some(l) => l.let_go = false,
                None => {
                    let base = engine
                        .network()
                        .node(r.layer)
                        .and_then(|n| n.params.get("target"))
                        .cloned();
                    self.launched.push(Launched {
                        layer: r.layer,
                        base,
                        let_go: false,
                    });
                }
            }
        }
        if let Some(step) = engine.history().undo_stamp() {
            self.newest_step = self.newest_step.max(step);
        }
    }

    /// Edits storing what each layer the Stage launched on plays as its
    /// `target`, for saving (A80, as mapped values are stored): a held
    /// flash or a one-shot stores the clip it returns to. Layers whose live
    /// target another writer (the timeline, a mapping) has set since are
    /// left to it, and so are layers a real edit has taken back; a binding
    /// or expression stays.
    pub fn stored_values(&self, engine: &Session) -> Vec<Edit> {
        let (net, reg) = (engine.network(), engine.registry());
        engine
            .stage_report()
            .launched
            .iter()
            .filter(|l| !self.launched.iter().any(|x| x.layer == l.layer && x.let_go))
            .filter(|l| engine.live_values().get(l.layer, "target") == Some(&l.value))
            .filter_map(|l| {
                let value = match l.resting {
                    Some(target) => Launch {
                        layer: l.layer,
                        target,
                    }
                    .value(),
                    None => l.value.clone(),
                };
                if net.param_value(reg, l.layer, "target") == Some(&value) {
                    return None;
                }
                let stored = net.node(l.layer)?.params.get("target");
                Some(Edit::SetParam {
                    node: l.layer,
                    param: "target".into(),
                    value: Some(with_value(stored, &value)),
                })
            })
            .collect()
    }

    /// The tab's part of a frame, shown or not: lets go of launches a real
    /// edit has overridden, then takes in what the show's Stage launched.
    /// Allocates nothing while the network does not change and nothing is
    /// launched.
    pub fn frame(&mut self, engine: &mut Session) {
        engine.want_clip_pictures(std::mem::take(&mut self.shown));
        let model = self.take_model(engine);
        self.model = Some(model);
        self.follow_show(engine);
        let history = engine.history();
        self.steps = (history.undo_stamp(), history.redo_stamp());
    }

    /// Gives egui the clips' pictures, as the show drew them.
    pub fn present(&mut self, engine: &Session, rs: &eframe::egui_wgpu::RenderState) {
        self.thumbs
            .follow(&rs.device, &mut rs.renderer.write(), engine.clip_pictures());
    }

    /// Whether the Stage needs frames although nothing changes on screen:
    /// a one-shot or flash waiting to return, the autopilot on, or a
    /// command the show has yet to carry out.
    pub fn wants_frames(engine: &Session) -> bool {
        engine.stage_report().busy || !engine.stage_settled()
    }

    /// Applies an edit made in the Stage tab (one undo step).
    fn apply(&mut self, engine: &mut Session, label: &str, edits: Vec<Edit>) {
        if edits.is_empty() {
            return;
        }
        if let Err(e) = engine.edit(label, edits) {
            self.message = Some(e.to_string());
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, engine: &mut Session, time: f64) {
        self.shown = true;
        let model = self.take_model(engine);
        let free = model.1.deck().and_then(free_slot);
        let bin = &mut self.bin;
        let action = egui::Panel::bottom("stage-media-bin")
            .resizable(true)
            .default_size(170.0)
            .show(ui, |ui| bin.ui(ui, engine, free))
            .inner;
        if let Some((label, edits)) = action {
            self.message = None;
            self.apply(engine, label, edits);
        }
        self.deck_ui(ui, engine, &model.1, time);
        self.model = Some(model);
    }

    fn deck_ui(&mut self, ui: &mut Ui, engine: &mut Session, stage: &Stage, time: f64) {
        let Some(deck) = stage.deck() else {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 3.0);
                ui.label(
                    "No deck yet. A deck is a Mixer with Layers wired into it; any image \
                     node wired into a layer's clip slot appears here as a clip.",
                );
                if ui
                    .button("Create a deck")
                    .on_hover_text("Adds a Mixer with one Layer wired in (one undo step)")
                    .clicked()
                {
                    let edits = create_deck(engine);
                    self.apply(engine, "Create a deck", edits);
                }
                if let Some(msg) = &self.message {
                    ui.colored_label(ui.visuals().error_fg_color, msg);
                }
            });
            return;
        };
        let beat = now(engine, deck, time);
        self.toolbar(ui, engine, deck, stage, beat);
        if let Some(msg) = &self.message {
            ui.colored_label(ui.visuals().error_fg_color, msg);
        }
        ui.separator();
        egui::ScrollArea::both().show(ui, |ui| self.grid(ui, engine, deck));
        // A held flash returns when the button is let go anywhere.
        if let Some((layer, slot)) = self.held
            && !ui.input(|i| i.pointer.primary_down())
        {
            self.held = None;
            engine.stage(StageCommand::Release { layer, slot });
        }
    }

    fn toolbar(
        &mut self,
        ui: &mut Ui,
        engine: &mut Session,
        deck: &Deck,
        stage: &Stage,
        beat: f64,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.strong(&deck.name);
            // A group of another deck is no deck to choose, unless marked.
            let decks = stage.decks.iter().filter(|d| d.stage || !d.grouped).count();
            if decks > 1 {
                ui.weak(format!(
                    "(1 of {decks} decks: set Stage Deck on a Mixer to show another)"
                ));
            }
            ui.separator();
            if ui
                .add_enabled(!self.editing, egui::Button::new("Stop all"))
                .on_hover_text("Stops every layer of the deck (not an undo step)")
                .on_disabled_hover_text("Turn Edit clips off to launch and stop")
                .clicked()
            {
                self.message = None;
                engine.stage(StageCommand::StopAll);
            }
            ui.toggle_value(&mut self.editing, "Edit clips")
                .on_hover_text(
                    "Shows each clip's label, launch mode and length to edit (undo steps); \
                 clips do not launch while this is on",
                );
            let input = free_input(engine, deck.mixer);
            if ui
                .add_enabled(input.is_some(), egui::Button::new("Add layer"))
                .on_hover_text("Adds a Layer wired into the deck's next free input (one undo step)")
                .on_disabled_hover_text("Every Mixer input is in use")
                .clicked()
                && let Some(input) = input
            {
                self.message = None;
                let edits = add_layer(engine, deck.mixer, input);
                self.apply(engine, "Add layer", edits);
            }
            if ui
                .add_enabled(input.is_some(), egui::Button::new("Add group"))
                .on_hover_text(
                    "Adds a group of layers: a Mixer wired into the deck's next free input, \
                     with one Layer in it (one undo step). A group has a level and a Stop of \
                     its own, and effects wired after its Mixer work on all its layers",
                )
                .on_disabled_hover_text("Every Mixer input is in use")
                .clicked()
                && let Some(input) = input
            {
                self.message = None;
                let edits = add_group(engine, deck.mixer, input);
                self.apply(engine, "Add group", edits);
            }
        });
        // A row of their own: a slider does not wrap in a narrow tab.
        ui.horizontal_wrapped(|ui| {
            for (param, label, value) in [
                ("crossfader", "Crossfader A/B", deck.crossfader),
                ("master", "Master", deck.master),
            ] {
                let (mut v, free) = fader_shown(engine, deck.mixer, param, value);
                // What plays is shown as it is, also outside the range (a
                // curve that overshoots): only a move of the slider is an
                // edit.
                let r = ui
                    .add_enabled(
                        free,
                        egui::Slider::new(&mut v, 0.0..=1.0)
                            .clamping(egui::SliderClamping::Edits)
                            .text(label),
                    )
                    .on_hover_text(FADER_HELP)
                    .on_disabled_hover_text(DRIVEN_HELP);
                if r.changed() {
                    let edit = Edit::SetParam {
                        node: deck.mixer,
                        param: param.into(),
                        value: Some(Param::constant(json!(v))),
                    };
                    let key = format!("{}:{param}", deck.mixer);
                    if let Err(e) =
                        engine.edit_coalesced(&format!("{}.{param}", deck.name), &key, [edit])
                    {
                        self.message = Some(e.to_string());
                    }
                }
                // A drag, or a run of key presses while the slider has
                // focus, is one undo step.
                if r.drag_stopped() || r.lost_focus() {
                    engine.seal_history();
                }
            }
            ui.separator();
            let autopilot = match deck.autopilot.mode {
                lsr_stage::AutopilotMode::Off => "off".to_owned(),
                lsr_stage::AutopilotMode::Next => "next column".to_owned(),
                lsr_stage::AutopilotMode::Random => "random column".to_owned(),
                lsr_stage::AutopilotMode::Column(c) => format!("column {}", c + 1),
            };
            ui.label(format!("Autopilot: {autopilot}"))
                .on_hover_text("Set on the Mixer's Autopilot parameters");
            ui.weak(format!("beat {:.1}", beat));
            if let Some(bank) = engine.control_report().pad_bank {
                ui.weak(bank.to_string());
            }
            ui.separator();
            crate::timeline::record_button(ui, engine);
        });
        if let Some(id) = strip_chain(ui, engine, &deck.chain) {
            self.select = Some(id);
        }
    }

    fn grid(&mut self, ui: &mut Ui, engine: &mut Session, deck: &Deck) {
        let columns = deck.columns().max(1);
        // What the grid asks of the show (a group's Stop is several).
        let mut launches: Vec<StageCommand> = Vec::new();
        // A level, changed: the mixer, its parameter, the undo step's name
        // and the new value.
        let mut level: Option<(NodeId, &'static str, String, f64)> = None;
        let mut edits: Option<(&str, Vec<Edit>)> = None;
        let mut clip_change: Option<ClipChange> = None;
        let mut seal = false;
        let mut select = None;
        let editing = self.editing;
        egui::Grid::new(("stage-grid", deck.mixer))
            .striped(true)
            .spacing([6.0, 6.0])
            .min_col_width(CELL.x)
            .show(ui, |ui| {
                ui.weak("Layer");
                for col in 0..columns {
                    if ui
                        .add_enabled(!editing, egui::Button::new(format!("Column {}", col + 1)))
                        .on_hover_text("Launches this column on every layer")
                        .on_disabled_hover_text("Turn Edit clips off to launch")
                        .clicked()
                    {
                        launches.push(StageCommand::Column(col));
                    }
                }
                ui.end_row();
                // Top layer first, as it sits on top of the composite.
                let mut heading = None;
                for layer in deck.layers.iter().rev() {
                    // A group's layers follow its heading row.
                    if layer.group != heading {
                        heading = layer.group;
                        if let Some(index) = layer.group
                            && let Some(group) = deck.groups.get(index)
                        {
                            ui.vertical(|ui| {
                                ui.strong(format!("{} (group)", group.name));
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(!editing, egui::Button::new("Stop").small())
                                        .on_hover_text("Stops every layer of this group")
                                        .on_disabled_hover_text(
                                            "Turn Edit clips off to launch and stop",
                                        )
                                        .clicked()
                                    {
                                        launches.extend(
                                            deck.group_layers(index)
                                                .map(|l| StageCommand::Stop { layer: l.node }),
                                        );
                                    }
                                    let input = free_input(engine, group.mixer);
                                    if ui
                                        .add_enabled(
                                            input.is_some(),
                                            egui::Button::new("Add layer").small(),
                                        )
                                        .on_hover_text("Adds a Layer to this group (one undo step)")
                                        .on_disabled_hover_text(
                                            "Every input of the group's Mixer is in use",
                                        )
                                        .clicked()
                                        && let Some(input) = input
                                    {
                                        edits = Some((
                                            "Add layer",
                                            add_layer(engine, group.mixer, input),
                                        ));
                                    }
                                });
                                // The group as a whole, in the deck.
                                ui.horizontal(|ui| {
                                    let at = (deck.mixer, lsr_stage::BLENDS[group.input]);
                                    if let Some(e) = strip_combo(ui, engine, at, |b| b, BLEND_HELP)
                                    {
                                        edits = Some(("Blend", vec![e]));
                                    }
                                    let at = (deck.mixer, lsr_stage::SIDES[group.input]);
                                    if let Some(e) =
                                        strip_combo(ui, engine, at, side_label, SIDE_HELP)
                                    {
                                        edits = Some(("Crossfader side", vec![e]));
                                    }
                                });
                                select = select.or(strip_chain(ui, engine, &group.chain));
                            });
                            let (mut v, free) =
                                fader_shown(engine, group.mixer, "master", group.level);
                            let r = ui
                                .add_enabled(
                                    free,
                                    egui::DragValue::new(&mut v)
                                        .range(0.0..=1.0)
                                        .clamp_existing_to_range(false)
                                        .speed(0.01)
                                        .fixed_decimals(2)
                                        .prefix("level "),
                                )
                                .on_hover_text(
                                    "The group's level: its Mixer's Master. The effects \
                                     between that Mixer and the deck are the group's chain",
                                )
                                .on_disabled_hover_text(DRIVEN_HELP);
                            if r.changed() {
                                let name = format!("{}.master", group.name);
                                level = Some((group.mixer, "master", name, v));
                            }
                            // A drag, or typing a value, is one undo step.
                            seal |= r.drag_stopped() || r.lost_focus();
                            ui.end_row();
                        }
                    }
                    let status = engine.status(layer.node).and_then(LayerStatus::parse);
                    ui.vertical(|ui| {
                        if layer.group.is_some() {
                            ui.strong(format!("· {}", layer.name));
                        } else {
                            ui.strong(&layer.name);
                        }
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!editing, egui::Button::new("Stop").small())
                                .on_hover_text("Stops this layer")
                                .on_disabled_hover_text("Turn Edit clips off to launch and stop")
                                .clicked()
                            {
                                launches.push(StageCommand::Stop { layer: layer.node });
                            }
                            let mut legato = layer.legato;
                            if ui
                                .checkbox(&mut legato, "Legato")
                                .on_hover_text(
                                    "A clip launched over a playing clip takes over its place \
                                     in time: its movies play as if launched with the clip \
                                     before (movies that restart On Launch)",
                                )
                                .changed()
                            {
                                edits = Some((
                                    if legato { "Legato on" } else { "Legato off" },
                                    vec![Edit::SetParam {
                                        node: layer.node,
                                        param: "legato".into(),
                                        value: Some(Param::constant(json!(legato))),
                                    }],
                                ));
                            }
                            let param = lsr_stage::LEVELS[layer.mixer_input];
                            let (mut v, free) =
                                fader_shown(engine, layer.mixer, param, layer.level);
                            let r = ui
                                .add_enabled(
                                    free,
                                    egui::DragValue::new(&mut v)
                                        .range(0.0..=1.0)
                                        .clamp_existing_to_range(false)
                                        .speed(0.01)
                                        .fixed_decimals(2)
                                        .prefix("level "),
                                )
                                .on_hover_text(LEVEL_HELP)
                                .on_disabled_hover_text(DRIVEN_HELP);
                            if r.changed() {
                                let name = format!("{} level", layer.name);
                                level = Some((layer.mixer, param, name, v));
                            }
                            // A drag, or typing a value, is one undo step.
                            seal |= r.drag_stopped() || r.lost_focus();
                        });
                        ui.horizontal(|ui| {
                            let at = (layer.mixer, lsr_stage::BLENDS[layer.mixer_input]);
                            if let Some(e) = strip_combo(ui, engine, at, |b| b, BLEND_HELP) {
                                edits = Some(("Blend", vec![e]));
                            }
                            // The crossfader is the deck's: a layer of a
                            // group is on a side with its group.
                            if layer.group.is_none() {
                                let at = (layer.mixer, lsr_stage::SIDES[layer.mixer_input]);
                                if let Some(e) = strip_combo(ui, engine, at, side_label, SIDE_HELP)
                                {
                                    edits = Some(("Crossfader side", vec![e]));
                                }
                            }
                        });
                        select = select.or(strip_chain(ui, engine, &layer.chain));
                        for w in &layer.warnings {
                            ui.colored_label(ui.visuals().warn_fg_color, w);
                        }
                    });
                    let slots = editing.then(|| slots_text(engine, layer.node));
                    for col in 0..columns {
                        let Some(clip) = layer.clip(col) else {
                            // An empty slot takes a Media Bin image.
                            let (rect, r) = ui.allocate_exact_size(CELL, egui::Sense::hover());
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "·",
                                egui::FontId::default(),
                                ui.visuals().weak_text_color(),
                            );
                            if let Some(c) = r.dnd_release_payload::<crate::media_bin::BinClip>() {
                                let id = engine.alloc_id();
                                edits = Some((
                                    "Use media bin clip",
                                    crate::media_bin::clip_edits(
                                        engine.network(),
                                        id,
                                        &c,
                                        Some((layer.node, col)),
                                    ),
                                ));
                            }
                            continue;
                        };
                        let playing =
                            status.map_or(layer.target == Some(col), |s| s.playing == Some(col));
                        let queued = status.is_some_and(|s| s.queued == Some(Some(col)));
                        // State in words as well as colour.
                        let mark = if playing {
                            "> "
                        } else if queued {
                            "... "
                        } else {
                            ""
                        };
                        if let Some(text) = &slots {
                            let source = engine
                                .network()
                                .node(clip.source)
                                .map_or(String::new(), |n| n.name.clone());
                            let state = if playing {
                                "playing"
                            } else if queued {
                                "queued"
                            } else {
                                ""
                            };
                            let (change, sealed) =
                                clip_fields(ui, layer, col, text, &source, state);
                            seal |= sealed;
                            if change.is_some() {
                                clip_change = change;
                            }
                            continue;
                        }
                        let colours = &crate::theme::Theme::of(ui).views;
                        let fill = if playing {
                            Some(colours.clip_playing)
                        } else if queued {
                            Some(colours.clip_queued)
                        } else {
                            None
                        };
                        // The label keeps its contrast on the fill.
                        let fill = fill.map(|f| (f, colours.on_clip));
                        let picture = self.thumbs.get(engine.shown(clip.source));
                        let label = format!("{mark}{}", clip.label);
                        let mode = match clip.mode {
                            LaunchMode::Trigger => "trigger",
                            LaunchMode::Toggle => "toggle: again stops",
                            LaunchMode::Flash => "flash: plays while held",
                            LaunchMode::OneShot => "one-shot: returns after its length",
                        };
                        let r = clip_cell(ui, &label, picture, fill).on_hover_text(format!(
                            "{} · slot {col} · {mode}{}{}",
                            clip.label,
                            transition_note(clip.transition),
                            if layer.target_driven {
                                " · target follows a channel; a launch or a track of the timeline replaces it"
                            } else {
                                ""
                            }
                        ));
                        if clip.mode == LaunchMode::Flash {
                            if r.is_pointer_button_down_on() && self.held.is_none() {
                                self.held = Some((layer.node, col));
                                launches.push(StageCommand::Press {
                                    layer: layer.node,
                                    slot: col,
                                });
                            }
                        } else if r.clicked() {
                            launches.push(StageCommand::Press {
                                layer: layer.node,
                                slot: col,
                            });
                        }
                    }
                    ui.end_row();
                }
            });
        if select.is_some() {
            self.select = select;
        }
        if !launches.is_empty() {
            self.message = None;
        }
        for command in launches {
            engine.stage(command);
        }
        if let Some((mixer, param, name, v)) = level {
            self.message = None;
            let edit = Edit::SetParam {
                node: mixer,
                param: param.into(),
                value: Some(Param::constant(json!(v))),
            };
            let key = format!("{mixer}:{param}");
            if let Err(e) = engine.edit_coalesced(&name, &key, [edit]) {
                self.message = Some(e.to_string());
            }
        }
        if let Some((label, e)) = edits {
            self.message = None;
            self.apply(engine, label, e);
        }
        if let Some(c) = clip_change {
            self.message = None;
            let done = match &c.key {
                Some(key) => engine.edit_coalesced(c.label, key, [c.edit]),
                None => engine.edit(c.label, [c.edit]),
            };
            if let Err(e) = done {
                self.message = Some(e.to_string());
            }
        }
        if seal {
            engine.seal_history();
        }
    }
}

/// A clip's cell: its picture, if the show has made one, over its label;
/// the label alone in the middle without one. `fill`: the cell's colour
/// and the label's on it, for a clip that plays or is queued. A button to
/// egui: Tab reaches it, Space or Enter presses it.
fn clip_cell(
    ui: &mut Ui,
    label: &str,
    picture: Option<(egui::TextureId, egui::Vec2)>,
    fill: Option<(egui::Color32, egui::Color32)>,
) -> egui::Response {
    let (rect, r) = ui.allocate_exact_size(CELL, egui::Sense::click_and_drag());
    let enabled = ui.is_enabled();
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if !ui.is_rect_visible(rect) {
        return r;
    }
    let visuals = ui.style().interact(&r);
    let (bg, colour) = fill.unwrap_or((visuals.weak_bg_fill, visuals.text_color()));
    let painter = ui.painter();
    painter.rect(
        rect,
        visuals.corner_radius,
        bg,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let galley = painter.layout_no_wrap(label.to_owned(), egui::FontId::proportional(12.0), colour);
    let mut strip = rect.shrink2(egui::vec2(4.0, 0.0));
    if let Some((id, size)) = picture {
        strip.min.y = rect.bottom() - LABEL;
        let room =
            egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), strip.top())).shrink(3.0);
        let scale = (room.width() / size.x).min(room.height() / size.y);
        painter.image(
            id,
            egui::Rect::from_center_size(room.center(), size * scale),
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
    // A label wider than the cell is cut at its edge; without a picture
    // it sits in the middle.
    let left = if picture.is_some() {
        strip.left()
    } else {
        strip.left().max(strip.center().x - galley.size().x / 2.0)
    };
    let at = egui::pos2(left, strip.center().y - galley.size().y / 2.0);
    painter.with_clip_rect(strip).galley(at, galley, colour);
    r
}

/// A layer's `slots` text.
fn slots_text(engine: &Session, layer: NodeId) -> String {
    engine
        .network()
        .param_value(engine.registry(), layer, "slots")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// How a launch mode reads in the clip editor.
fn mode_label(mode: LaunchMode) -> &'static str {
    match mode {
        LaunchMode::Trigger => "Trigger",
        LaunchMode::Toggle => "Toggle",
        LaunchMode::Flash => "Flash",
        LaunchMode::OneShot => "One-shot",
    }
}

/// How a clip's transition reads in the clip editor.
fn transition_label(transition: Option<ClipTransition>) -> &'static str {
    match transition.map(|t| t.kind) {
        None => "Layer's transition",
        Some(0) => "Cut",
        Some(1) => "Fade",
        Some(_) => "Wipe",
    }
}

/// What a clip's hover text says of its own transition (empty without
/// one).
fn transition_note(transition: Option<ClipTransition>) -> String {
    match transition {
        None => String::new(),
        Some(t) => {
            let name = lsr_stage::TRANSITIONS.get(t.kind).copied().unwrap_or("cut");
            match t.length.filter(|_| t.kind != 0) {
                Some(length) => format!(" · its own {name} over {length}"),
                None => format!(" · its own {name}"),
            }
        }
    }
}

/// The edit setting `slot`'s settings in `layer`'s `slots` text.
fn slot_edit(layer: NodeId, text: &str, slot: usize, settings: &SlotSettings) -> Edit {
    Edit::SetParam {
        node: layer,
        param: "slots".into(),
        value: Some(Param::constant(json!(lsr_stage::with_slot(
            text, slot, settings
        )))),
    }
}

/// A change made in a clip's fields: its undo label, the edit, and the
/// gesture key that coalesces a drag or typing into one step.
struct ClipChange {
    label: &'static str,
    edit: Edit,
    key: Option<String>,
}

/// A clip's fields in Edit clips: label, launch mode, length and its own
/// transition, all reachable with Tab. Typing a label is one undo step (on Enter or leaving
/// the field; Escape cancels), a mode one step, a length drag or typed
/// value one step. Returns the change to make, and whether a length
/// gesture ended.
fn clip_fields(
    ui: &mut Ui,
    layer: &Layer,
    slot: usize,
    text: &str,
    source: &str,
    state: &str,
) -> (Option<ClipChange>, bool) {
    let current = lsr_stage::parse_slots(text)
        .0
        .remove(&slot)
        .unwrap_or_default();
    let mut out = None;
    let mut sealed = false;
    ui.vertical(|ui| {
        ui.set_width(CELL.x * 1.4);
        ui.weak(if state.is_empty() {
            format!("slot {slot}")
        } else {
            format!("slot {slot} · {state}")
        });
        let id = egui::Id::unique(("stage-clip-label", layer.node, slot));
        let mut label = ui
            .data_mut(|d| d.get_temp::<String>(id))
            .unwrap_or_else(|| current.label.clone());
        let r = ui
            .add(
                egui::TextEdit::singleline(&mut label)
                    .id(id.with("field"))
                    .hint_text(source)
                    .desired_width(CELL.x * 1.4),
            )
            .on_hover_text("Clip label (empty: the source node's name)");
        if r.has_focus() {
            ui.data_mut(|d| d.insert_temp(id, label));
        } else {
            ui.data_mut(|d| d.remove::<String>(id));
            let cancelled = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if r.lost_focus() && !cancelled && label.trim() != current.label {
                let s = SlotSettings {
                    label: label.trim().to_owned(),
                    ..current.clone()
                };
                out = Some(ClipChange {
                    label: "Stage clip label",
                    edit: slot_edit(layer.node, text, slot, &s),
                    key: None,
                });
            }
        }
        let mut mode = current.mode;
        egui::ComboBox::from_id_salt(("stage-clip-mode", layer.node, slot))
            .selected_text(mode_label(mode))
            .width(CELL.x * 1.4)
            .show_ui(ui, |ui| {
                for m in LaunchMode::ALL {
                    ui.selectable_value(&mut mode, m, mode_label(m));
                }
            })
            .response
            .on_hover_text(
                "Trigger plays; Toggle: again stops; Flash plays while held; \
                 One-shot plays its length, then returns",
            );
        if mode != current.mode {
            let s = SlotSettings {
                mode,
                ..current.clone()
            };
            out = Some(ClipChange {
                label: "Stage clip mode",
                edit: slot_edit(layer.node, text, slot, &s),
                key: None,
            });
        }
        let mut beats = current.beats;
        let r = ui
            .add(
                egui::DragValue::new(&mut beats)
                    .range(0.0..=1024.0)
                    .speed(0.25)
                    .suffix(" beats"),
            )
            .on_hover_text(format!(
                "Clip length: how long a one-shot plays (0: {} beats) and when Autopilot \
                 After Clip End moves on",
                lsr_stage::DEFAULT_ONE_SHOT_BEATS
            ));
        if beats != current.beats {
            let s = SlotSettings {
                beats,
                ..current.clone()
            };
            out = Some(ClipChange {
                label: "Stage clip length",
                edit: slot_edit(layer.node, text, slot, &s),
                key: Some(format!("{}:slots:{slot}:beats", layer.node)),
            });
        }
        sealed = r.drag_stopped() || r.lost_focus();
        let mut transition = current.transition;
        egui::ComboBox::from_id_salt(("stage-clip-transition", layer.node, slot))
            .selected_text(transition_label(transition))
            .width(CELL.x * 1.4)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut transition, None, transition_label(None));
                for kind in 0..lsr_stage::TRANSITIONS.len() {
                    // A cut has no length; a fade or wipe keeps the one set.
                    let length = current.transition.and_then(|t| t.length);
                    let own = Some(ClipTransition {
                        kind,
                        length: length.filter(|_| kind != 0),
                    });
                    ui.selectable_value(&mut transition, own, transition_label(own));
                }
            })
            .response
            .on_hover_text(
                "How the layer changes to this clip when it is launched: the layer's \
                 Transition, or one of the clip's own",
            );
        if transition != current.transition {
            let s = SlotSettings {
                transition,
                ..current.clone()
            };
            out = Some(ClipChange {
                label: "Stage clip transition",
                edit: slot_edit(layer.node, text, slot, &s),
                key: None,
            });
        }
        if let Some(own) = current.transition.filter(|t| t.kind != 0) {
            let mut length = own.length.unwrap_or(0.0);
            let r = ui
                .add(
                    egui::DragValue::new(&mut length)
                        .range(0.0..=1024.0)
                        .speed(0.05)
                        .prefix("over "),
                )
                .on_hover_text(
                    "Length of the clip's own fade or wipe, in the layer's Transition Unit; \
                     0: the layer's Transition Length",
                );
            if length != own.length.unwrap_or(0.0) {
                let s = SlotSettings {
                    transition: Some(ClipTransition {
                        kind: own.kind,
                        length: (length > 0.0).then_some(length),
                    }),
                    ..current.clone()
                };
                out = Some(ClipChange {
                    label: "Stage clip transition length",
                    edit: slot_edit(layer.node, text, slot, &s),
                    key: Some(format!("{}:slots:{slot}:transition", layer.node)),
                });
            }
            sealed |= r.drag_stopped() || r.lost_focus();
        }
    });
    (out, sealed)
}

/// The Mixer's first input with nothing wired in, if any.
fn free_input(engine: &Session, mixer: NodeId) -> Option<usize> {
    let net = engine.network();
    (0..lsr_stage::SLOTS).find(|i| {
        let socket = format!("layer{i}");
        net.inputs_of(mixer).all(|(name, _)| name != socket)
    })
}

/// Right of every node on the canvas, so new nodes do not land on others.
fn free_position(engine: &Session) -> [f32; 2] {
    let x = engine
        .network()
        .nodes()
        .map(|n| n.pos[0])
        .fold(None, |m: Option<f32>, x| Some(m.map_or(x, |m| m.max(x))));
    [x.map_or(0.0, |x| x + 260.0), 0.0]
}

/// Edits adding a Layer wired into `mixer`'s input `input`.
fn add_layer(engine: &mut Session, mixer: NodeId, input: usize) -> Vec<Edit> {
    let id = engine.alloc_id();
    let net = engine.network();
    let mut node = Node::new(id, lsr_stage::LAYER, net.unique_name("layer"));
    if let Some(m) = net.node(mixer) {
        node.pos = [m.pos[0] - 220.0, m.pos[1] + 120.0 * input as f32];
    }
    vec![
        Edit::AddNode { node },
        Edit::Connect {
            wire: Wire::new(
                Endpoint::new(id, "out"),
                Endpoint::new(mixer, format!("layer{input}")),
            ),
        },
    ]
}

/// The edits adding a group to `mixer`'s input `input` (FR-S1): a Mixer
/// wired into it, with one Layer wired into that.
fn add_group(engine: &mut Session, mixer: NodeId, input: usize) -> Vec<Edit> {
    let group = engine.alloc_id();
    let layer = engine.alloc_id();
    let net = engine.network();
    let at = net.node(mixer).map_or([0.0, 0.0], |m| {
        [m.pos[0] - 220.0, m.pos[1] + 120.0 * input as f32]
    });
    let mut g = Node::new(group, lsr_stage::MIXER, net.unique_name("group"));
    g.pos = at;
    let mut l = Node::new(layer, lsr_stage::LAYER, net.unique_name("layer"));
    l.pos = [at[0] - 220.0, at[1]];
    vec![
        Edit::AddNode { node: g },
        Edit::AddNode { node: l },
        Edit::Connect {
            wire: Wire::new(Endpoint::new(layer, "out"), Endpoint::new(group, "layer0")),
        },
        Edit::Connect {
            wire: Wire::new(
                Endpoint::new(group, "out"),
                Endpoint::new(mixer, format!("layer{input}")),
            ),
        },
    ]
}

/// Edits adding a deck: a Mixer with one Layer wired into its first input.
fn create_deck(engine: &mut Session) -> Vec<Edit> {
    let [x, y] = free_position(engine);
    let mixer = engine.alloc_id();
    let layer = engine.alloc_id();
    let net = engine.network();
    let mut m = Node::new(mixer, lsr_stage::MIXER, net.unique_name("deck"));
    m.pos = [x + 220.0, y];
    let mut l = Node::new(layer, lsr_stage::LAYER, net.unique_name("layer"));
    l.pos = [x, y];
    vec![
        Edit::AddNode { node: m },
        Edit::AddNode { node: l },
        Edit::Connect {
            wire: Wire::new(Endpoint::new(layer, "out"), Endpoint::new(mixer, "layer0")),
        },
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    //! CLAUDE.md rule 2 for the Stage's per-frame work.

    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    use lsr_core::graph::{Endpoint, Node, Wire};
    use serde_json::Value;

    use super::*;
    use crate::stage_run::{StageReport, StageRun};

    /// Counts allocations on the thread that turned counting on, so other
    /// tests running in parallel do not disturb the count.
    struct Counting;
    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
        static ALLOCS: Cell<usize> = const { Cell::new(0) };
    }
    fn tally() {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
        }
    }
    // SAFETY: forwards to the system allocator; only counts calls.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            tally();
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            tally();
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }
    #[global_allocator]
    static GLOBAL: Counting = Counting;

    /// The allocations `f` makes on this thread.
    pub(crate) fn count(f: impl FnOnce()) -> usize {
        ALLOCS.with(|n| n.set(0));
        COUNTING.with(|c| c.set(true));
        f();
        COUNTING.with(|c| c.set(false));
        ALLOCS.with(Cell::get)
    }

    pub(crate) fn node(e: &mut Session, ty: &str, name: &str, params: &[(&str, Value)]) -> NodeId {
        let id = e.alloc_id();
        let mut edits = vec![Edit::AddNode {
            node: Node::new(id, ty, name),
        }];
        for (p, v) in params {
            edits.push(Edit::SetParam {
                node: id,
                param: (*p).into(),
                value: Some(Param::constant(v.clone())),
            });
        }
        e.edit("add", edits).unwrap();
        id
    }

    pub(crate) fn wire(e: &mut Session, from: NodeId, to: NodeId, input: &str) {
        e.edit(
            "wire",
            [Edit::Connect {
                wire: Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, input)),
            }],
        )
        .unwrap();
    }

    /// One app frame at `time`: the tab's part, then the show's, which
    /// carries out what was asked for and cooks.
    fn step(panel: &mut StagePanel, e: &mut Session, time: f64) {
        panel.frame(e);
        e.cook_frame_with(None, &[], time).unwrap();
    }

    /// A deck with a clock, two clips and the autopilot on (waiting long
    /// enough not to launch while measured): after warm-up, frames
    /// allocate nothing in the tab or in the show, and an edit is still
    /// seen.
    #[test]
    fn steady_stage_frames_allocate_nothing() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let clock = node(&mut e, "sig.beat", "clock", &[]);
        let mixer = node(
            &mut e,
            "img.mixer",
            "deck",
            &[
                ("autopilot", json!("next")),
                ("autopilot_beats", json!(1000)),
            ],
        );
        let layer = node(&mut e, "img.layer", "layer", &[("target", json!(0))]);
        for s in 0..2 {
            let c = node(&mut e, "img.constant", &format!("clip{s}"), &[]);
            wire(&mut e, c, layer, &format!("clip{s}"));
        }
        wire(&mut e, clock, layer, "clock");
        wire(&mut e, layer, mixer, "layer0");

        let mut panel = StagePanel::default();
        for f in 0..30 {
            step(&mut panel, &mut e, f64::from(f) / 60.0);
        }
        assert!(e.stat(mixer).is_some(), "the deck cooks, viewed or not");
        assert!(StagePanel::wants_frames(&e), "the autopilot runs");
        let n = count(|| {
            for _ in 0..120 {
                panel.frame(&mut e);
            }
        });
        assert_eq!(n, 0, "allocations in 120 frames of the tab");

        // The show's half, as a runner of its own on the same engine: the
        // cook that follows it in a show frame is not what is measured.
        let mut run = StageRun::default();
        let mut report = StageReport::default();
        let frames = |run: &mut StageRun,
                      report: &mut StageReport,
                      e: &mut Session,
                      frames: std::ops::Range<u32>| {
            for f in frames {
                let deck = run.frame(e.engine_mut(), f64::from(f) / 60.0);
                assert_eq!(deck, Some(mixer));
                run.report(report);
            }
        };
        frames(&mut run, &mut report, &mut e, 30..60);
        let n = count(|| frames(&mut run, &mut report, &mut e, 60..180));
        assert_eq!(n, 0, "allocations in 120 frames of the running Stage");

        // A live launch, then steady frames again.
        press(&mut e, layer, 1);
        for f in 180..183 {
            step(&mut panel, &mut e, f64::from(f) / 60.0);
        }
        assert_eq!(panel.launched.len(), 1, "the tab follows the launch");
        let n = count(|| {
            for _ in 0..120 {
                panel.frame(&mut e);
            }
        });
        assert_eq!(n, 0, "allocations in 120 frames of the tab after a launch");
        run.send(StageCommand::Press { layer, slot: 1 });
        frames(&mut run, &mut report, &mut e, 183..186);
        let n = count(|| frames(&mut run, &mut report, &mut e, 186..306));
        assert_eq!(n, 0, "allocations in 120 running frames after a launch");
        assert_eq!(report.launched.len(), 1);
        assert_eq!(target(&mut panel, &mut e, layer), Some(1), "the launch");

        // The cached model follows edits (a real edit of target wins).
        set_target(&mut e, layer, -1);
        step(&mut panel, &mut e, 5.0);
        let (rev, _) = panel.model.as_ref().unwrap();
        assert_eq!(*rev, e.revision());
        assert_eq!(target(&mut panel, &mut e, layer), None);
    }

    /// What `layer` plays in the panel's model, as the grid shows it now.
    fn target(panel: &mut StagePanel, e: &mut Session, layer: NodeId) -> Option<usize> {
        let model = panel.take_model(e);
        let target = model.1.deck().unwrap().layer(layer).unwrap().target;
        panel.model = Some(model);
        target
    }

    /// A press on `layer`'s clip `slot`, as the grid sends it: it happens
    /// at the next [`step`], at that frame's beat.
    pub(crate) fn press(e: &mut Session, layer: NodeId, slot: usize) {
        e.stage(StageCommand::Press { layer, slot });
    }

    /// A deck of one layer (stored target 0) with triggers (0, 3), a
    /// two-beat one-shot (1) and a flash (2); no clock, so the beat is
    /// seconds × 2.
    pub(crate) fn deck(e: &mut Session) -> (NodeId, NodeId) {
        let mixer = node(e, "img.mixer", "deck", &[]);
        let layer = node(
            e,
            "img.layer",
            "layer",
            &[
                ("target", json!(0)),
                ("slots", json!("1,one_shot,2,Hit\n2,flash,0,Strobe\n")),
            ],
        );
        for s in 0..4 {
            let c = node(e, "img.constant", &format!("clip{s}"), &[]);
            wire(e, c, layer, &format!("clip{s}"));
        }
        wire(e, layer, mixer, "layer0");
        (mixer, layer)
    }

    fn stored(e: &Session, layer: NodeId) -> Value {
        e.network()
            .param_value(e.registry(), layer, "target")
            .unwrap()
            .clone()
    }

    /// The pad grid (PRD A114) end to end: a pad pressed on the hub the
    /// show listens on launches the clip under it, as a click would.
    #[test]
    fn a_pad_launches_the_clip_under_it() {
        use crate::control_run::ControlCommand;
        use lsr_format::mappings::{Mappings, PadGrid};
        use lsr_io::midi::Message;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let hub = lsr_io::mapping::ControlHub::default();
        e.control(ControlCommand::Hub(hub.clone()));
        e.control(ControlCommand::Mappings {
            doc: Box::new(Mappings {
                pad_grid: Some(PadGrid {
                    rows: 1,
                    first: 60,
                    row_step: 0,
                    ..PadGrid::default()
                }),
                ..Mappings::default()
            }),
            name: "pads".into(),
            fresh: false,
        });
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        assert_eq!(target(&mut panel, &mut e, layer), Some(0));
        hub.push_midi(
            "pads",
            Message::NoteOn {
                channel: 1,
                note: 63,
                velocity: 90,
            },
        );
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.2);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(3),
            "pad 4 launched clip 4"
        );
    }

    /// A80: a launch is no undo step and leaves the project saved; Save
    /// stores what plays (one step, as for mapped values), the project
    /// reopens on it, and it keeps playing.
    #[test]
    fn launches_are_live_and_saved_projects_reopen_on_them() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        let rev = e.revision();
        let undo = e.history().undo_label().map(str::to_owned);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 3);
        step(&mut panel, &mut e, 0.1);
        assert_eq!(target(&mut panel, &mut e, layer), Some(3), "playing, live");
        assert_eq!(e.revision(), rev, "no edit");
        assert_eq!(
            e.history().undo_label().map(str::to_owned),
            undo,
            "no undo step"
        );
        assert!(!state.dirty(&e), "not unsaved");
        assert_eq!(stored(&e, layer), json!(0));

        let dir = std::env::temp_dir().join(format!("lsr-app-stage-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stored_values(&panel, &e);
        assert_eq!(store.len(), 1, "{store:?}");
        state.save_to(&mut e, &dir, store);
        panel.saved_in(state.store_step());
        assert_eq!(
            state.message.as_ref().map(|m| m.1),
            Some(false),
            "{:?}",
            state.message
        );
        assert!(!state.dirty(&e));
        assert_eq!(stored(&e, layer), json!(3), "the patch has it");
        let project = lsr_format::load(&dir).unwrap();
        let saved = project.main().unwrap().node(layer).unwrap();
        assert_eq!(saved.params["target"].value, json!(3), "the file has it");
        step(&mut panel, &mut e, 0.2);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(3),
            "still playing after saving"
        );
        assert_eq!(
            e.live_values().get(layer, "target"),
            Some(&json!(3)),
            "as a launch still"
        );
        assert!(stored_values(&panel, &e).is_empty());

        // Reopened, the layer plays what was saved.
        crate::project::open(&mut e, &dir).unwrap();
        e.clear_live();
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        assert_eq!(target(&mut panel, &mut e, layer), Some(3));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Packs on a deck: one as an effect between a layer and the mixer
    /// (Vignette has a node with two wired inputs inside), one as a clip.
    /// The show's Stage reads the expanded network and must find the same
    /// layer the tab shows, or a press would do nothing.
    #[test]
    fn a_layer_behind_a_pack_effect_launches() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        crate::session::tests::with_example(&mut e, "pack-vignette.lasair");
        let clip_pack = e.network().node_by_name("vignette1").unwrap().id;
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(&mut e, "img.layer", "layer", &[("target", json!(0))]);
        let effect = node(&mut e, "cmp.pack_vignette", "vignette2", &[]);
        let plain = node(&mut e, "img.constant", "clip0", &[]);
        wire(&mut e, plain, layer, "clip0");
        wire(&mut e, clip_pack, layer, "clip1");
        wire(&mut e, layer, effect, "in");
        wire(&mut e, effect, mixer, "layer0");
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        {
            let model = panel.take_model(&mut e);
            let deck = model.1.deck().expect("the tab shows the deck");
            let shown = deck.layer(layer).expect("and the layer behind the Pack");
            assert_eq!(shown.clip(1).unwrap().label, "vignette1");
            panel.model = Some(model);
        }
        press(&mut e, layer, 1);
        step(&mut panel, &mut e, 0.1);
        assert_eq!(e.live_values().get(layer, "target"), Some(&json!(1)));
        assert_eq!(target(&mut panel, &mut e, layer), Some(1), "the Pack plays");
        assert_eq!(stored_values(&panel, &e).len(), 1, "and Save stores it");
    }

    /// A Pack that holds a deck of its own, marked as the Stage's, and
    /// promotes its layer's `target`: the Stage's deck is still the one in
    /// the project's network, which the tab shows, and a cue that launches
    /// on the instance sets its `target` (and so the layer's inside).
    #[test]
    fn a_deck_inside_a_pack_is_not_the_stages_and_a_cue_launches_on_it() {
        use lsr_core::graph::Network;
        use lsr_core::pack::{PackDef, PackOutput, ParamTarget, PromotedParam};
        use lsr_format::timeline::{Cue, CueAction, TimelineDoc};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let sub = e
            .change_project("Add Pack", |net, packs, reg| {
                let mut inside = Network::default();
                let add = |net: &mut Network, id: u64, ty: &str, name: &str| {
                    let node = Node::new(NodeId(id), ty, name);
                    net.apply(reg, Edit::AddNode { node })
                        .map_err(|e| e.to_string())
                };
                add(&mut inside, 0, "img.mixer", "inner_deck")?;
                add(&mut inside, 1, "img.layer", "inner_layer")?;
                add(&mut inside, 2, "img.constant", "inner_clip")?;
                for edit in [
                    Edit::SetParam {
                        node: NodeId(0),
                        param: "stage".into(),
                        value: Some(Param::constant(json!(true))),
                    },
                    Edit::Connect {
                        wire: Wire::new(
                            Endpoint::new(NodeId(2), "out"),
                            Endpoint::new(NodeId(1), "clip2"),
                        ),
                    },
                    Edit::Connect {
                        wire: Wire::new(
                            Endpoint::new(NodeId(1), "out"),
                            Endpoint::new(NodeId(0), "layer0"),
                        ),
                    },
                ] {
                    inside.apply(reg, edit).map_err(|e| e.to_string())?;
                }
                let mut def = PackDef::new("subdeck");
                def.network = inside;
                def.params = vec![PromotedParam {
                    name: "target".into(),
                    label: String::new(),
                    default: json!(-1),
                    min: None,
                    max: None,
                    help: String::new(),
                    targets: vec![ParamTarget::new(NodeId(1), "target")],
                }];
                def.outputs = vec![PackOutput {
                    name: "out".into(),
                    source: Endpoint::new(NodeId(0), "out"),
                }];
                packs.insert(def);
                let full = packs.register(reg).map_err(|e| e.to_string())?;
                let id = net.alloc_id();
                let node = Node::new(id, "cmp.pack_subdeck", "sub1");
                net.apply(&full, Edit::AddNode { node })
                    .map_err(|e| e.to_string())?;
                Ok(id)
            })
            .unwrap();
        let inner_layer = lsr_core::pack::cooked_id(&[sub], NodeId(1));
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 3);
        step(&mut panel, &mut e, 0.1);
        assert_eq!(
            e.live_values().get(layer, "target"),
            Some(&json!(3)),
            "the deck shown is the one launched on"
        );

        e.set_timeline(
            TimelineDoc {
                cues: vec![Cue {
                    id: 1,
                    name: "Sub".into(),
                    t: Some(0.0),
                    when: None,
                    actions: vec![CueAction::Launch {
                        layers: vec![sub],
                        slot: 2,
                    }],
                }],
                ..TimelineDoc::default()
            },
            true,
        );
        e.transport(crate::show::TransportCommand::Toggle);
        step(&mut panel, &mut e, 0.2);
        assert!(e.timeline_problems().is_empty());
        let fired = e.take_cue_edits();
        assert_eq!(
            fired,
            [(
                "Cue Sub".to_owned(),
                vec![Edit::SetParam {
                    node: sub,
                    param: "target".into(),
                    value: Some(Param::constant(json!(2))),
                }]
            )]
        );
        for (label, edits) in fired {
            e.edit(&label, edits).unwrap();
        }
        e.settle();
        let engine = e.engine();
        assert_eq!(
            engine
                .network()
                .param_value(engine.registry(), inner_layer, "target"),
            Some(&json!(2))
        );
    }

    fn set_target(e: &mut Session, layer: NodeId, v: i64) {
        e.edit(
            "target",
            [lsr_stage::set_target(layer, usize::try_from(v).ok())],
        )
        .unwrap();
    }

    /// A real edit of a layer's `target` (the Parameters panel, the agent,
    /// undo) while a launch plays on it: the edit plays, and the Stage's
    /// pending return is dropped. Other edits leave the launch alone.
    #[test]
    fn a_real_edit_of_target_wins_over_a_launch() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, layer) = deck(&mut e);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 1);
        step(&mut panel, &mut e, 0.1);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(1),
            "the one-shot plays"
        );
        assert!(StagePanel::wants_frames(&e));

        // An unrelated edit (and its undo) keeps the launch.
        step(&mut panel, &mut e, 0.15);
        e.edit(
            "master",
            [Edit::SetParam {
                node: mixer,
                param: "master".into(),
                value: Some(Param::constant(json!(0.5))),
            }],
        )
        .unwrap();
        step(&mut panel, &mut e, 0.2);
        e.undo().unwrap();
        step(&mut panel, &mut e, 0.3);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(1),
            "still the one-shot"
        );

        set_target(&mut e, layer, 2);
        // The tab tells the show to let go; a save before the show has
        // done so must not store the launch over the edit.
        panel.frame(&mut e);
        assert!(!e.stage_settled());
        assert!(stored_values(&panel, &e).is_empty());
        e.cook_frame_with(None, &[], 0.4).unwrap();
        assert_eq!(target(&mut panel, &mut e, layer), Some(2), "the edit plays");
        assert_eq!(e.live_values().get(layer, "target"), None, "released");
        assert!(
            !StagePanel::wants_frames(&e),
            "the one-shot's return is dropped"
        );
        step(&mut panel, &mut e, 10.0);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(2),
            "and does not come back"
        );
        assert!(panel.launched.is_empty(), "the tab let go of it too");

        // Undo is a real edit too: the stored 0 plays again.
        press(&mut e, layer, 3);
        step(&mut panel, &mut e, 11.0);
        step(&mut panel, &mut e, 11.05);
        assert_eq!(target(&mut panel, &mut e, layer), Some(3));
        e.undo().unwrap();
        step(&mut panel, &mut e, 11.1);
        assert_eq!(target(&mut panel, &mut e, layer), Some(0));
        assert_eq!(e.live_values().get(layer, "target"), None, "released");
        assert_eq!(stored(&e, layer), json!(0));
    }

    /// An agent's or a cue's launch of the clip that is already stored
    /// changes no value, but it is a real edit and plays.
    #[test]
    fn setting_the_stored_clip_again_wins_over_a_launch() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 3);
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.15);
        assert_eq!(target(&mut panel, &mut e, layer), Some(3));
        set_target(&mut e, layer, 0);
        step(&mut panel, &mut e, 0.2);
        assert_eq!(stored(&e, layer), json!(0));
        assert_eq!(target(&mut panel, &mut e, layer), Some(0), "the edit plays");
        assert_eq!(e.live_values().get(layer, "target"), None, "released");
    }

    /// The tab hears of a launch from the show's report. An edit of the
    /// layer's `target` committed before it has (the frame of the press)
    /// is not an edit after the launch: the launch plays on.
    #[test]
    fn an_edit_before_the_tab_hears_of_a_launch_does_not_end_it() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 3);
        set_target(&mut e, layer, 2);
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.2);
        assert_eq!(stored(&e, layer), json!(2));
        assert_eq!(target(&mut panel, &mut e, layer), Some(3));
        // The next real edit ends it as usual.
        set_target(&mut e, layer, 0);
        step(&mut panel, &mut e, 0.3);
        assert_eq!(target(&mut panel, &mut e, layer), Some(0));
    }

    /// Undo straight after a save takes back the step that stored what
    /// plays, not the launch: the stage does not change, nor on redo.
    #[test]
    fn undoing_saves_store_step_keeps_the_launch() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 3);
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.15);
        let dir =
            std::env::temp_dir().join(format!("lsr-app-stage-undo-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stored_values(&panel, &e);
        state.save_to(&mut e, &dir, store);
        panel.saved_in(state.store_step());
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(e.history().undo_label(), Some("Store mapped values"));
        step(&mut panel, &mut e, 0.2);

        assert!(e.undo().unwrap());
        step(&mut panel, &mut e, 0.3);
        assert_eq!(stored(&e, layer), json!(0), "the stored value went back");
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(3),
            "the launch plays on"
        );
        assert!(e.redo().unwrap());
        step(&mut panel, &mut e, 0.4);
        assert_eq!(target(&mut panel, &mut e, layer), Some(3));

        // An earlier, real edit of the layer undone after that is an edit.
        assert!(e.undo().unwrap());
        step(&mut panel, &mut e, 0.5);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(3),
            "only Save's step so far"
        );
        set_target(&mut e, layer, 2);
        step(&mut panel, &mut e, 0.6);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(2),
            "a real edit after it plays"
        );
    }

    /// Save's step lying on top of the history does not make every undo
    /// Save's: an edit made after the save and then undone is a real edit,
    /// although the step left on top is the one Save stored in.
    #[test]
    fn undoing_an_edit_made_after_a_save_is_a_real_edit() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 3);
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.15);
        let dir = std::env::temp_dir().join(format!(
            "lsr-app-stage-undo-edit-{}.lasair",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stored_values(&panel, &e);
        state.save_to(&mut e, &dir, store);
        panel.saved_in(state.store_step());
        std::fs::remove_dir_all(&dir).ok();
        step(&mut panel, &mut e, 0.2);
        assert_eq!(stored(&e, layer), json!(3));

        set_target(&mut e, layer, 0);
        step(&mut panel, &mut e, 0.3);
        step(&mut panel, &mut e, 0.35);
        assert_eq!(target(&mut panel, &mut e, layer), Some(0), "the edit plays");
        press(&mut e, layer, 2);
        for f in 0..4 {
            step(&mut panel, &mut e, 0.4 + f64::from(f) / 20.0);
        }
        assert_eq!(e.live_values().get(layer, "target"), Some(&json!(2)));
        // Undo takes the edit back: Save's step is on top again, but it is
        // not the step that moved.
        assert!(e.undo().unwrap());
        assert_eq!(e.history().undo_label(), Some("Store mapped values"));
        for f in 0..4 {
            step(&mut panel, &mut e, 0.7 + f64::from(f) / 20.0);
        }
        assert_eq!(stored(&e, layer), json!(3));
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(3),
            "the undone edit plays, not the launch"
        );
    }

    /// Loading a network forgets launches and pending returns: node IDs
    /// start again, so the old project's one-shot must not fire in it.
    #[test]
    fn a_loaded_project_starts_with_no_launches() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 3);
        press(&mut e, layer, 1);
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.15);
        assert!(StagePanel::wants_frames(&e), "a one-shot is out");
        assert_eq!(panel.launched.len(), 1);

        // The same network again, as a project with the same IDs would be;
        // a press still on its way was meant for the old one.
        let mut net = e.network().clone();
        net.apply(e.registry(), lsr_stage::set_target(layer, Some(1)))
            .unwrap();
        press(&mut e, layer, 3);
        e.load(net).unwrap();
        assert!(!e.stage_report().busy, "the old report is not read");
        step(&mut panel, &mut e, 0.2);
        assert!(!StagePanel::wants_frames(&e), "no return is pending here");
        assert!(panel.launched.is_empty());
        step(&mut panel, &mut e, 10.0);
        assert_eq!(e.live_values().get(layer, "target"), None, "nothing fired");
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(1),
            "the loaded project's clip"
        );
        assert!(stored_values(&panel, &e).is_empty());
    }

    /// Save during a held flash or a one-shot stores the clip the layer
    /// returns to, and the passing clip plays on until it returns.
    #[test]
    fn save_stores_where_a_flash_or_one_shot_returns() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        set_target(&mut e, layer, -1);
        let mut state = crate::project::ProjectState::untitled(e.network());
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 0);
        press(&mut e, layer, 2);
        step(&mut panel, &mut e, 0.1);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(2),
            "the flash is held"
        );
        let dir =
            std::env::temp_dir().join(format!("lsr-app-stage-flash-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stored_values(&panel, &e);
        state.save_to(&mut e, &dir, store);
        panel.saved_in(state.store_step());
        assert!(!state.dirty(&e), "{:?}", state.message);
        assert_eq!(stored(&e, layer), json!(0), "the clip it returns to");
        step(&mut panel, &mut e, 0.2);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(2),
            "the flash still plays"
        );
        e.stage(StageCommand::Release { layer, slot: 2 });
        step(&mut panel, &mut e, 0.3);
        assert_eq!(target(&mut panel, &mut e, layer), Some(0), "released");
        assert!(stored_values(&panel, &e).is_empty(), "nothing new to store");

        // A one-shot pending (two beats = one second here).
        press(&mut e, layer, 1);
        step(&mut panel, &mut e, 0.3);
        assert_eq!(target(&mut panel, &mut e, layer), Some(1));
        assert!(
            stored_values(&panel, &e).is_empty(),
            "returns to the stored 0"
        );
        step(&mut panel, &mut e, 1.2);
        assert_eq!(target(&mut panel, &mut e, layer), Some(1), "not yet");
        step(&mut panel, &mut e, 1.4);
        assert_eq!(
            target(&mut panel, &mut e, layer),
            Some(0),
            "returned after its length"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The show's Stage keeps time without the tab: a one-shot returns
    /// though the tab's frames stop (the editor is busy, A78).
    #[test]
    fn a_one_shot_returns_without_the_tab() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        press(&mut e, layer, 1);
        for f in 0..90 {
            e.cook_frame_with(None, &[], f64::from(f) / 60.0).unwrap();
        }
        assert_eq!(e.live_values().get(layer, "target"), Some(&json!(0)));
        assert!(!e.stage_report().busy);
    }

    /// The timeline's Follow-Stage sees a live launch and jumps to the cue
    /// that launches the same clip (recording the show by following it).
    #[test]
    fn follow_stage_sees_live_launches() {
        use lsr_format::timeline::{Cue, CueAction, TimelineDoc};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let doc = TimelineDoc {
            follow_stage: true,
            cues: vec![Cue {
                id: 1,
                name: "Hit".into(),
                t: Some(8.0),
                when: None,
                actions: vec![CueAction::Launch {
                    layers: vec![layer],
                    slot: 2,
                }],
            }],
            ..TimelineDoc::default()
        };
        e.set_timeline(doc, true);
        e.transport(crate::show::TransportCommand::Toggle);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, layer, 2);
        // The launch happens in this frame, the player sees it in the next.
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.2);
        let timeline = e.timeline_report();
        assert_eq!(timeline.current, Some(0), "the Stage launched the cue");
        assert!(
            timeline.transport.time() >= 8.0,
            "the playhead jumped to it"
        );
    }

    /// One app frame at `time` with the Stage tab on screen.
    fn shown_step(panel: &mut StagePanel, e: &mut Session, time: f64) {
        panel.shown = true;
        step(panel, e, time);
    }

    /// FR-S2: while the tab is shown every clip gets a picture. The clip
    /// that plays is drawn as it cooks; a clip that does not play cooks a
    /// few times for a still and then no more, until an edit; nothing is
    /// made or cooked for the tab while it is hidden.
    #[test]
    fn clips_get_pictures_while_the_tab_is_shown() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(&mut e, "img.layer", "layer", &[("target", json!(0))]);
        // Clips that cook whenever they are asked to.
        let mut colours = Vec::new();
        let clips: Vec<NodeId> = (0..3)
            .map(|s| {
                let colour = node(&mut e, "img.constant", &format!("colour{s}"), &[]);
                let clip = node(
                    &mut e,
                    "img.cache",
                    &format!("clip{s}"),
                    &[("delay", json!(0))],
                );
                wire(&mut e, colour, clip, "in");
                wire(&mut e, clip, layer, &format!("clip{s}"));
                colours.push(colour);
                clip
            })
            .collect();
        wire(&mut e, layer, mixer, "layer0");
        let cooks = |e: &Session, n: NodeId| e.stat(n).map_or(0, |s| s.cooks);
        let mut frame = 0u32;
        let mut run = |panel: &mut StagePanel, e: &mut Session, frames: u32, shown: bool| {
            for _ in 0..frames {
                let time = f64::from(frame) / 60.0;
                if shown {
                    shown_step(panel, e, time);
                } else {
                    step(panel, e, time);
                }
                frame += 1;
            }
        };

        // Hidden: no pictures, and a clip that does not play does not cook
        // (but once, before the layer is there to say what it reads).
        let mut panel = StagePanel::default();
        run(&mut panel, &mut e, 10, false);
        assert!(e.clip_pictures().is_empty());
        assert!(cooks(&e, clips[0]) >= 9, "the playing clip cooks");
        let first = cooks(&e, clips[1]);
        assert!(first <= 1, "{first}");

        // Shown: a picture each; the others cooked for their stills only.
        run(&mut panel, &mut e, 240, true);
        let pictures: Vec<(NodeId, u64)> = e
            .clip_pictures()
            .iter()
            .map(|(n, p)| (*n, p.generation))
            .collect();
        assert_eq!(pictures.len(), 3, "{pictures:?}");
        for clip in &clips {
            assert!(pictures.iter().any(|p| p.0 == *clip), "{clip:?}");
        }
        let (_, picture) = &e.clip_pictures()[0];
        assert_eq!(picture.texture.width(), 192);
        assert_eq!(picture.source.0, e.config().width);
        assert_eq!(cooks(&e, clips[1]), first + 3, "three cooks for a still");
        assert_eq!(cooks(&e, clips[2]), first + 3);
        run(&mut panel, &mut e, 120, true);
        assert_eq!(cooks(&e, clips[1]), first + 3, "and no more");
        let again: Vec<(NodeId, u64)> = e
            .clip_pictures()
            .iter()
            .map(|(n, p)| (*n, p.generation))
            .collect();
        assert_eq!(again, pictures, "the same textures, drawn again");

        // Another clip plays: the one that played gets no still for it.
        press(&mut e, layer, 1);
        run(&mut panel, &mut e, 120, true);
        let stopped = cooks(&e, clips[0]);
        assert!(cooks(&e, clips[1]) > 100, "it plays");
        run(&mut panel, &mut e, 120, true);
        assert_eq!(cooks(&e, clips[0]), stopped, "paused while hidden");

        // An edit may have changed a clip: one more still each.
        let edit = Edit::SetParam {
            node: colours[2],
            param: "colour".into(),
            value: Some(Param::constant(json!([1.0, 0.0, 0.0, 1.0]))),
        };
        e.edit("colour", [edit]).unwrap();
        run(&mut panel, &mut e, 120, true);
        assert_eq!(cooks(&e, clips[2]), first + 4);
        assert_eq!(cooks(&e, clips[0]), stopped + 1);
        assert_eq!(e.clip_pictures().len(), 3);

        // Hidden again: the pictures go, and nothing cooks for them.
        run(&mut panel, &mut e, 2, false);
        assert!(e.clip_pictures().is_empty());
        e.edit(
            "colour",
            [Edit::SetParam {
                node: colours[2],
                param: "colour".into(),
                value: Some(Param::constant(json!([0.0, 1.0, 0.0, 1.0]))),
            }],
        )
        .unwrap();
        run(&mut panel, &mut e, 120, false);
        assert_eq!(cooks(&e, clips[2]), first + 4);
    }

    /// A clip that passes through an AI node is never cooked for a still:
    /// a request there costs time or money.
    #[test]
    fn an_ai_clip_gets_no_still() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        e.extend(|registry, _| lsr_ops_ai::register(registry));
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(&mut e, "img.layer", "layer", &[("target", json!(0))]);
        let playing = node(&mut e, "img.constant", "playing", &[]);
        let plain = node(&mut e, "img.cache", "plain", &[("delay", json!(0))]);
        let prompt = node(&mut e, "ai.prompt", "prompt", &[]);
        let after = node(&mut e, "img.cache", "after", &[("delay", json!(0))]);
        wire(&mut e, prompt, after, "in");
        wire(&mut e, playing, layer, "clip0");
        wire(&mut e, plain, layer, "clip1");
        wire(&mut e, after, layer, "clip2");
        wire(&mut e, layer, mixer, "layer0");
        let cooks = |e: &Session, n: NodeId| e.stat(n).map_or(0, |s| s.cooks);
        let mut panel = StagePanel::default();
        for f in 0..240 {
            shown_step(&mut panel, &mut e, f64::from(f) / 60.0);
        }
        assert!(cooks(&e, plain) >= 3, "the plain clip got its stills");
        assert!(cooks(&e, after) <= 1, "{}", cooks(&e, after));
        assert!(cooks(&e, prompt) <= 1, "{}", cooks(&e, prompt));
    }

    /// Rule 2: once every clip has its picture and nothing new is to be
    /// drawn, a frame of the clip pictures allocates nothing.
    #[test]
    fn steady_clip_pictures_allocate_nothing() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, _) = deck(&mut e);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        let mut run = StageRun::default();
        let mut pictures = crate::clip_pictures::ClipPictures::default();
        pictures.want(true);
        let mut out = Vec::new();
        let mut frames = |e: &mut Session, frames: std::ops::Range<u32>| {
            for f in frames {
                let time = f64::from(f) / 60.0;
                assert_eq!(run.frame(e.engine_mut(), time), Some(mixer));
                let _ = pictures.still(e.engine(), run.deck(), time);
                pictures.frame(e.engine(), time, &mut out);
            }
        };
        // The stills are asked for and the pictures drawn.
        frames(&mut e, 1..240);
        let n = count(|| frames(&mut e, 240..360));
        assert_eq!(n, 0, "allocations in 120 frames of the clip pictures");
        assert_eq!(out.len(), 4, "a picture for each clip");
    }

    /// Live, a text wired into a Prompt Clip is asked for from the first
    /// frame and reaches the node that follows the deck; while it stays the
    /// same, a frame of the feed allocates nothing (rule 2).
    #[test]
    fn a_clips_wired_text_reaches_its_follower_without_allocating() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        e.extend(|registry, _| lsr_ops_ai::register(registry));
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(&mut e, "img.layer", "layer", &[("target", json!(0))]);
        let clip = node(&mut e, "ai.prompt", "clip", &[]);
        let field = node(
            &mut e,
            "cmp.field",
            "typed",
            &[("value", json!("a red moon"))],
        );
        wire(&mut e, clip, layer, "clip0");
        wire(&mut e, layer, mixer, "layer0");
        e.edit(
            "wire",
            [Edit::Connect {
                wire: Wire::new(Endpoint::new(field, "text"), Endpoint::new(clip, "prompt")),
            }],
        )
        .unwrap();
        let deck = [("prompts_from", json!("deck"))];
        let follower = node(&mut e, "ai.diffusion", "follower", &deck);
        let mut run = StageRun::default();
        run.frame(e.engine_mut(), 0.0);
        let texts: Vec<_> = run.clip_texts().collect();
        assert_eq!(texts, [field]);
        e.engine_mut().cook(&texts, 0.0).unwrap();
        for f in 1..10 {
            run.frame(e.engine_mut(), f64::from(f) / 60.0);
        }
        assert_eq!(
            e.engine().live_values().get(follower, "prompt1"),
            Some(&json!("a red moon"))
        );
        let n = count(|| {
            for f in 10..130 {
                run.frame(e.engine_mut(), f64::from(f) / 60.0);
            }
        });
        assert_eq!(n, 0, "allocations in 120 frames of the feed");
    }

    /// A second deck with a layer, and a group of one layer in `mixer`:
    /// what a take reads beside the deck the Stage shows (PRD A103).
    /// Gives the second deck, its layer, the group and its layer.
    fn more_decks(e: &mut Session, mixer: NodeId) -> [NodeId; 4] {
        let other = node(e, "img.mixer", "other", &[]);
        let second = node(e, "img.layer", "second", &[("target", json!(0))]);
        wire(e, second, other, "layer0");
        let group = node(e, "img.mixer", "group", &[]);
        let grouped = node(e, "img.layer", "grouped", &[("target", json!(0))]);
        wire(e, grouped, group, "layer0");
        wire(e, group, mixer, "layer1");
        [other, second, group, grouped]
    }

    /// The show's part of a take of the Stage (PRD A98, A103) allocates
    /// nothing in a frame, with a launch or without (rule 2). It reads
    /// every deck's layers, a group's once.
    #[test]
    fn recording_the_stage_allocates_nothing() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, layer) = deck(&mut e);
        let [_, second, _, grouped] = more_decks(&mut e, mixer);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        let mut run = StageRun::default();
        let mut recorder = lsr_timeline::Recorder::default();
        recorder.arm();
        let mut frames = |e: &mut Session,
                          recorder: &mut lsr_timeline::Recorder,
                          frames: std::ops::Range<u32>| {
            for f in frames {
                // A launch, as the Stage makes one (a parameter's first
                // live value allocates: in the warm-up).
                if f == 30 || f == 100 {
                    let slot = if f == 30 { 1 } else { 3 };
                    e.engine_mut().set_live(layer, "target", Some(&json!(slot)));
                }
                let time = f64::from(f) / 60.0;
                assert_eq!(run.frame(e.engine_mut(), time), Some(mixer));
                let motion = lsr_timeline::Motion::Forward {
                    from: time,
                    to: time,
                    include_from: false,
                };
                crate::show::record_stage(recorder, motion, run.model(), e.engine());
            }
        };
        frames(&mut e, &mut recorder, 1..60);
        let n = count(|| frames(&mut e, &mut recorder, 60..180));
        assert_eq!(n, 0, "allocations in 120 frames of a take");
        assert_eq!(recorder.changed(), 2, "the launches at frames 30 and 100");
        assert_eq!(recorder.span(), Some((1.0 / 60.0, 179.0 / 60.0)));
        let take = recorder.finish();
        let pass = take.passes()[0];
        let mut began: Vec<_> = take.changes(&pass)[..3].iter().map(|c| c.node).collect();
        began.sort();
        let mut layers = [layer, second, grouped];
        layers.sort();
        assert_eq!(began, layers, "every deck's layers, each once");
        assert_eq!(take.changes(&pass).len(), 5, "and the two launches");
    }

    /// The same for the faders of a take (PRD A100), with one moving in
    /// every frame.
    #[test]
    fn recording_faders_allocates_nothing() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, _) = deck(&mut e);
        let [other, _, group, _] = more_decks(&mut e, mixer);
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        let mut run = StageRun::default();
        let mut mover = lsr_timeline::MoveRecorder::default();
        mover.arm();
        let mut faders = Vec::with_capacity(64);
        // A timeline that plays the crossfader, so the player has a slot
        // to keep off and one to set.
        let mut doc = lsr_format::timeline::TimelineDoc {
            length: 60.0,
            ..Default::default()
        };
        for param in ["crossfader", "master"] {
            let track = doc.track_mut(mixer, param, None);
            track.keys.push(lsr_format::timeline::Key::new(0.0, 0.0));
            track.keys.push(lsr_format::timeline::Key::new(60.0, 1.0));
        }
        let mut player = lsr_timeline::Player::new(doc, e.engine());
        player.transport.play();
        let mut frames = |e: &mut Session,
                          mover: &mut lsr_timeline::MoveRecorder,
                          frames: std::ops::Range<u32>| {
            for f in frames {
                // A controller on the master (a parameter's first live
                // value allocates: in the warm-up).
                let v = json!(f64::from(f % 50) / 50.0);
                e.engine_mut().set_live(mixer, "master", Some(&v));
                let time = f64::from(f) / 60.0;
                assert_eq!(run.frame(e.engine_mut(), time), Some(mixer));
                crate::show::touch_faders(mover, &mut faders, run.model(), e.engine(), &player);
                assert_eq!(mover.held().count(), usize::from(f > 1), "frame {f}");
                // The player's part of a take's frame: it lets go of
                // every fader, keeps off those in a hand, and ticks.
                player.release();
                for f in mover.held() {
                    player.hold(e.engine_mut(), f.node, f.param);
                }
                player.tick(e.engine_mut(), time);
                crate::show::record_faders(mover, e.engine(), &player);
            }
        };
        frames(&mut e, &mut mover, 1..60);
        let n = count(|| frames(&mut e, &mut mover, 60..180));
        assert_eq!(n, 0, "allocations in 120 frames of a take");
        assert_eq!(mover.runs(), 1, "the master, and no other fader");
        let moves = mover.finish();
        assert_eq!(moves.runs()[0].fader.param, "master");
        assert_eq!(moves.points(0).count(), 179);
        // Every deck's faders were read, a group's once: the Stage's
        // deck (crossfader, master, its layer's level), its group (level
        // in the deck's list; crossfader in its own; its layer's level)
        // and the other deck (crossfader, master, its layer's level).
        let read = |node: NodeId| faders.iter().filter(|f| f.node == node).count();
        assert_eq!((read(mixer), read(group), read(other)), (3, 3, 3));
        assert_eq!(faders.len(), 9);
    }

    /// FR-S1: Add group makes a group of the deck, and a launch on a layer
    /// of a group plays as on any other.
    #[test]
    fn a_layer_of_a_group_launches() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, _) = deck(&mut e);
        let input = free_input(&e, mixer).expect("a free input");
        let edits = add_group(&mut e, mixer, input);
        e.edit("Add group", edits).unwrap();
        let model = Stage::read(e.network(), e.registry());
        let d = model.deck().expect("a deck");
        assert_eq!(d.mixer, mixer, "the deck, not its group");
        assert_eq!(d.groups.len(), 1);
        let grouped = d.group_layers(0).next().expect("its layer").node;
        assert_eq!(d.layers.last().map(|l| l.node), Some(grouped), "on top");

        let clip = node(&mut e, "img.constant", "accent", &[]);
        wire(&mut e, clip, grouped, "clip2");
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);
        press(&mut e, grouped, 2);
        step(&mut panel, &mut e, 0.1);
        step(&mut panel, &mut e, 0.2);
        assert_eq!(target(&mut panel, &mut e, grouped), Some(2));
        assert_eq!(e.live_values().get(grouped, "target"), Some(&json!(2)));
        assert_eq!(
            e.status(grouped)
                .and_then(LayerStatus::parse)
                .map(|s| s.playing),
            Some(Some(2)),
            "the group cooks with the deck"
        );
    }

    /// A strip's menus read the Mixer's blend and crossfader side for the
    /// layer's input and for a group's, and an edit of one shows; a level
    /// that follows a channel is shown as driven, and the drawn tab leaves
    /// the binding alone.
    #[test]
    fn a_strip_reads_and_sets_blend_and_side() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, _) = deck(&mut e);
        let input = free_input(&e, mixer).expect("a free input");
        let edits = add_group(&mut e, mixer, input);
        e.edit("Add group", edits).unwrap();
        let model = Stage::read(e.network(), e.registry());
        let d = model.deck().expect("a deck");
        let layer = d.layers.first().expect("a layer of the deck").clone();
        assert!(layer.group.is_none());
        let group = d.groups[0].clone();
        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, 0.0);

        let blend = (layer.mixer, lsr_stage::BLENDS[layer.mixer_input]);
        let side = (layer.mixer, lsr_stage::SIDES[layer.mixer_input]);
        let menu = strip_menu(&e, blend.0, blend.1).expect("the blend menu");
        assert_eq!(menu.now, "over");
        assert!(menu.options.iter().any(|o| o == "add"));
        let menu = strip_menu(&e, side.0, side.1).expect("the side menu");
        assert_eq!(menu.now, "none");
        assert_eq!(menu.options, ["none", "a", "b"]);
        assert_eq!(side_label(menu.now), "no side");
        assert!(strip_menu(&e, layer.mixer, "master").is_none(), "no menu");

        // The edits the menus make, for the layer and for the group.
        let of_group = (mixer, lsr_stage::SIDES[group.input]);
        e.edit(
            "sides",
            [
                strip_edit(blend.0, blend.1, "add"),
                strip_edit(side.0, side.1, "a"),
                strip_edit(of_group.0, of_group.1, "b"),
            ],
        )
        .unwrap();
        step(&mut panel, &mut e, 0.1);
        assert_eq!(strip_menu(&e, blend.0, blend.1).unwrap().now, "add");
        assert_eq!(strip_menu(&e, side.0, side.1).unwrap().now, "a");
        assert_eq!(strip_menu(&e, of_group.0, of_group.1).unwrap().now, "b");

        // Driven: the level follows a channel.
        let lfo = node(&mut e, "sig.lfo", "lfo1", &[]);
        let level = lsr_stage::LEVELS[layer.mixer_input];
        assert_eq!(fader_shown(&e, layer.mixer, level, 1.0), (1.0, true));
        e.edit(
            "drive",
            [Edit::SetParam {
                node: layer.mixer,
                param: level.into(),
                value: Some(Param::bound(json!(1.0), lfo, "lfo")),
            }],
        )
        .unwrap();
        step(&mut panel, &mut e, 0.2);
        step(&mut panel, &mut e, 0.3);
        let (_, free) = fader_shown(&e, layer.mixer, level, 1.0);
        assert!(!free, "a driven level is not moved in the tab");

        // The tab draws with all of this, and drawing changes nothing.
        let before = e.network().clone();
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 800.0),
                )),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| panel.ui(ui, &mut e, 0.4))
                .textures_delta
                .clear();
            step(&mut panel, &mut e, 0.4);
        }
        assert_eq!(e.network(), &before);
        assert!(panel.message.is_none(), "{:?}", panel.message);
    }

    /// PRD A97: the show tells a pressed clip's movie to wait, then the
    /// time at which its layer switched to it; with Legato on the layer,
    /// the time the clip before was launched, and already at the press.
    /// Steady frames of the Stage's runner (not the cook) still allocate
    /// nothing with movie clips on the deck.
    #[test]
    fn a_launched_clips_movie_is_told_when() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(&mut e, "img.layer", "layer", &[]);
        let a = node(&mut e, "img.movie_in", "a", &[]);
        let b = node(&mut e, "img.movie_in", "b", &[]);
        wire(&mut e, a, layer, "clip0");
        wire(&mut e, b, layer, "clip1");
        wire(&mut e, layer, mixer, "layer0");
        let launched = |e: &Session, movie| e.live_values().get(movie, "launched").cloned();
        let at = |f: u32| f64::from(f) / 60.0;

        let mut panel = StagePanel::default();
        step(&mut panel, &mut e, at(0));
        step(&mut panel, &mut e, at(1));
        assert_eq!(launched(&e, a), None, "nothing was launched");
        press(&mut e, layer, 0);
        step(&mut panel, &mut e, at(2));
        assert_eq!(launched(&e, a), Some(json!(lsr_stage::handover::WAIT)));
        step(&mut panel, &mut e, at(3));
        assert_eq!(
            launched(&e, a),
            Some(json!(at(2))),
            "the frame it switched in"
        );
        assert_eq!(launched(&e, b), None);

        e.edit(
            "legato",
            [Edit::SetParam {
                node: layer,
                param: "legato".into(),
                value: Some(Param::constant(json!(true))),
            }],
        )
        .unwrap();
        for f in 4..60 {
            step(&mut panel, &mut e, at(f));
        }
        press(&mut e, layer, 1);
        step(&mut panel, &mut e, at(60));
        assert_eq!(launched(&e, b), Some(json!(at(2))), "legato: at the press");
        step(&mut panel, &mut e, at(61));
        assert_eq!(launched(&e, b), Some(json!(at(2))));
        assert_eq!(launched(&e, a), None, "off the screen: taken away");
        // The first clip comes back and is told the same origin again.
        press(&mut e, layer, 0);
        step(&mut panel, &mut e, at(62));
        assert_eq!(launched(&e, a), Some(json!(at(2))));

        let mut run = StageRun::default();
        let mut frames = |e: &mut Session, frames: std::ops::Range<u32>| {
            for f in frames {
                assert_eq!(run.frame(e.engine_mut(), at(f)), Some(mixer));
            }
        };
        frames(&mut e, 63..93);
        let n = count(|| frames(&mut e, 93..213));
        assert_eq!(n, 0, "allocations in 120 frames with movie clips");
    }

    /// `movie`'s picture at `time`, once decoding has caught up: the show
    /// is stepped at that time until the picture stays the same.
    fn settled(panel: &mut StagePanel, e: &mut Session, movie: NodeId, time: f64) -> Vec<u8> {
        let start = std::time::Instant::now();
        let (mut last, mut same) = (Vec::new(), 0);
        loop {
            step(panel, e, time);
            let engine = e.engine();
            let px = lsr_interop::readback::read_rgba8(
                engine.device(),
                engine.queue(),
                engine.result(movie).expect("the movie cooks"),
            )
            .unwrap();
            same = if px == last { same + 1 } else { 0 };
            if same >= 4 && px.iter().any(|v| *v != 0) {
                return px;
            }
            last = px;
            assert!(start.elapsed().as_secs() < 10, "no picture at {time} s");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The largest difference between two pictures of one size.
    fn worst(a: &[u8], b: &[u8]) -> u8 {
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    /// The folder of the test movies (64 x 32, 8 frames a second, 1 s).
    fn movie_data() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../lsr-io/tests/data")
    }

    /// PRD A97, with real movies: on a Legato layer a clip launched over
    /// a playing clip is where that clip is, and so is the first clip
    /// when it comes back, though it was hidden meanwhile.
    #[test]
    fn legato_clips_take_over_the_place_in_time() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let file = movie_data().join("hap1.mov").to_string_lossy().into_owned();
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(&mut e, "img.layer", "layer", &[("legato", json!(true))]);
        let a = node(&mut e, "img.movie_in", "a", &[("file", json!(file))]);
        let b = node(&mut e, "img.movie_in", "b", &[("file", json!(file))]);
        wire(&mut e, a, layer, "clip0");
        wire(&mut e, b, layer, "clip1");
        wire(&mut e, layer, mixer, "layer0");
        let at = |f: u32| f64::from(f) / 60.0;
        let want = std::fs::read(movie_data().join("hap1.f2.rgba")).unwrap();

        let mut panel = StagePanel::default();
        let mut frame = 0;
        let mut run = |panel: &mut StagePanel, e: &mut Session, to: u32| {
            while frame < to {
                step(panel, e, at(frame));
                frame += 1;
            }
        };
        // Clip 0 is launched from a stopped layer at 1 s: the origin.
        run(&mut panel, &mut e, 60);
        press(&mut e, layer, 0);
        // Clip 1 is pressed 2.15 s later. At 2.3 s after the origin a
        // one-second loop is on frame 2 (0.25 to 0.375 s); a movie that
        // had started at its own press would be on frame 1.
        run(&mut panel, &mut e, 60 + 129);
        press(&mut e, layer, 1);
        run(&mut panel, &mut e, 60 + 138);
        let over = settled(&mut panel, &mut e, b, at(60 + 138));
        assert!(worst(&over, &want) <= 2, "the clip launched over another");
        // Clip 0 again, 4.15 s after the origin, seen at 4.3 s.
        run(&mut panel, &mut e, 60 + 249);
        press(&mut e, layer, 0);
        run(&mut panel, &mut e, 60 + 258);
        let back = settled(&mut panel, &mut e, a, at(60 + 258));
        assert!(worst(&back, &want) <= 2, "the clip that comes back");
    }

    /// PRD A97, with a real movie: a clip launched on a beat starts at Cue
    /// on that beat, though the layer reads it (it prerolls) from the
    /// press on.
    #[test]
    fn a_quantised_movie_clip_starts_on_its_beat() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let data = movie_data();
        let file = data.join("hap1.mov").to_string_lossy().into_owned();
        let clock = node(&mut e, "sig.beat", "clock", &[]);
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(
            &mut e,
            "img.layer",
            "layer",
            &[("target", json!(0)), ("quantise", json!("beat"))],
        );
        let still = node(&mut e, "img.constant", "still", &[]);
        let movie = node(&mut e, "img.movie_in", "movie", &[("file", json!(file))]);
        wire(&mut e, clock, layer, "clock");
        wire(&mut e, still, layer, "clip0");
        wire(&mut e, movie, layer, "clip1");
        wire(&mut e, layer, mixer, "layer0");
        let at = |f: u32| f64::from(f) / 60.0;
        let playing = |e: &Session| {
            e.status(layer)
                .and_then(LayerStatus::parse)
                .and_then(|s| s.playing)
        };

        let mut panel = StagePanel::default();
        for f in 0..78 {
            step(&mut panel, &mut e, at(f));
        }
        // Pressed at 1.3 s; at 120 BPM the next beat is at 1.5 s.
        press(&mut e, layer, 1);
        for f in 78..80 {
            step(&mut panel, &mut e, at(f));
        }
        let first = settled(&mut panel, &mut e, movie, at(80));
        for f in 81..89 {
            step(&mut panel, &mut e, at(f));
        }
        // Just before the beat. A movie that had started at the press
        // would be 0.18 s in by now, on its second frame.
        let waiting = settled(&mut panel, &mut e, movie, at(89));
        assert_eq!(playing(&e), Some(0), "still queued");
        assert!(worst(&waiting, &first) <= 2, "it waits at Cue");
        let mut switched = None;
        for f in 90..96 {
            step(&mut panel, &mut e, at(f));
            if playing(&e) == Some(1) {
                switched = Some(f);
                break;
            }
        }
        let switched = switched.expect("the clip was launched on the beat");
        // 0.3 s after its launch the movie shows frame 2 (0.25 to 0.375 s
        // at 8 frames a second).
        for f in switched + 1..switched + 18 {
            step(&mut panel, &mut e, at(f));
        }
        let later = settled(&mut panel, &mut e, movie, at(switched + 18));
        let want = std::fs::read(data.join("hap1.f2.rgba")).unwrap();
        assert!(worst(&later, &want) <= 2, "it counts from the launch");
        assert!(worst(&later, &first) > 20, "and the frames differ");
    }

    /// Another project opened in the same session: its nodes have the old
    /// ones' IDs, and none of the old pictures is theirs.
    #[test]
    fn another_network_gets_pictures_of_its_own() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        deck(&mut e);
        let mut panel = StagePanel::default();
        let mut frame = 0u32;
        let mut run = |panel: &mut StagePanel, e: &mut Session| {
            for _ in 0..120 {
                shown_step(panel, e, f64::from(frame) / 60.0);
                frame += 1;
            }
        };
        run(&mut panel, &mut e);
        let before: Vec<(NodeId, u64)> = e
            .clip_pictures()
            .iter()
            .map(|(n, p)| (*n, p.generation))
            .collect();
        assert_eq!(before.len(), 4, "{before:?}");

        let net = e.network().clone();
        e.load(net).unwrap();
        run(&mut panel, &mut e);
        let after: Vec<(NodeId, u64)> = e
            .clip_pictures()
            .iter()
            .map(|(n, p)| (*n, p.generation))
            .collect();
        assert_eq!(after.len(), 4, "{after:?}");
        for (node, generation) in &after {
            assert!(
                before.iter().all(|b| b.1 != *generation),
                "{node:?} kept a picture of the network before"
            );
        }
    }

    /// A clip that plays is drawn again at every frame it cooks.
    #[test]
    fn a_playing_clips_picture_follows_its_cooks() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let mixer = node(&mut e, "img.mixer", "deck", &[]);
        let layer = node(&mut e, "img.layer", "layer", &[("target", json!(0))]);
        let colour = node(&mut e, "img.constant", "colour", &[]);
        let clip = node(&mut e, "img.cache", "clip", &[("delay", json!(0))]);
        wire(&mut e, colour, clip, "in");
        wire(&mut e, clip, layer, "clip0");
        wire(&mut e, layer, mixer, "layer0");
        let mut run = StageRun::default();
        let mut pictures = crate::clip_pictures::ClipPictures::default();
        pictures.want(true);
        let mut out = Vec::new();
        let mut last = 0;
        for f in 0..20u32 {
            let time = f64::from(f) / 60.0;
            run.frame(e.engine_mut(), time);
            let still = pictures.still(e.engine(), run.deck(), time);
            // It is seen to play from its second cook on.
            if f >= 2 {
                assert_eq!(still, None, "a clip that plays needs no still");
            }
            e.cook_frame_with(None, &[], time).unwrap();
            pictures.frame(e.engine(), time, &mut out);
            let cooks = e.engine().stat(clip).map(|s| s.cooks).expect("it cooks");
            assert_eq!(pictures.drawn(clip), Some(cooks), "frame {f}");
            assert!(cooks > last, "frame {f}");
            last = cooks;
        }
        assert_eq!(out.len(), 1);
    }
}
