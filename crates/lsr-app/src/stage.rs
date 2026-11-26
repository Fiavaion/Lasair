//! The Stage tab (M3, FR-S1, FR-S8): the clip grid of the Stage deck, a
//! view and controller over the graph (decision A54). Launches are live
//! state (A80): [`lsr_stage::Launcher`] turns presses and the clock into
//! [`Launch`] commands, which [`StagePanel::launch`] applies as live values
//! of the layers' `target` parameter. They are no undo steps and do not
//! mark the project unsaved; Save stores what plays
//! ([`StagePanel::stored_values`]). A real edit of a layer's stored
//! `target` (the Parameters panel, undo, the agent, a cue) hands the layer
//! back to it. The layers switch, quantise and fade inside their own cooks.
//! The autopilot, one-shot returns and flash releases are app behaviour
//! (not run by `lasair render`).
//!
//! **Edit clips** turns each clip into its fields (label, launch mode,
//! length): ordinary undoable edits of the layer's `slots` text, and no
//! launch happens while it is on.

use crate::session::Session;
use egui::{RichText, Ui};
use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_stage::ai::{Feeds, LiveValue};
use lsr_stage::{Deck, Launch, LaunchMode, Launcher, Layer, LayerStatus, SlotSettings, Stage};
use serde_json::{Value, json};

/// Grid cell size.
const CELL: egui::Vec2 = egui::vec2(96.0, 40.0);

/// A launch the Stage applied: the live `target` it set on a layer, and the
/// layer's stored `target` parameter as last seen (to tell a real edit of
/// it from the Stage's own playing).
#[derive(Debug)]
struct Launched {
    layer: NodeId,
    value: Value,
    base: Option<Param>,
}

#[derive(Debug, Default)]
pub struct StagePanel {
    launcher: Launcher,
    /// The deck the launcher's state belongs to.
    deck: Option<NodeId>,
    /// A flash clip held down: (layer, slot).
    held: Option<(NodeId, usize)>,
    message: Option<String>,
    /// The Stage model and the engine revision it was read at: read again
    /// only when the network changes, so a frame allocates nothing. The
    /// live targets are put on it every time it is taken.
    model: Option<(u64, Stage)>,
    /// AI clip feeds (FR-A5) for the model's revision.
    feeds: Option<(u64, Feeds)>,
    /// Crossfaders this frame, by mixer (keeps its capacity).
    crossfaders: Vec<(NodeId, f64)>,
    /// What the Stage launched, one entry per layer.
    launched: Vec<Launched>,
    /// The engine's [`Engine::generation`] all of the above belongs to.
    generation: u64,
    /// The undo step in which the last save stored what plays
    /// ([`crate::project::ProjectState::store_step`]).
    store_step: Option<u64>,
    /// The newest undo step seen on top of the history (stamps only grow):
    /// a newer one was committed since.
    newest_step: u64,
    /// Edit clips: the grid shows each clip's fields instead of launching.
    editing: bool,
    /// Batch results to use as clips (FR-B3).
    bin: crate::media_bin::MediaBinPanel,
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

/// The deck's beat position: its clock's `beat` + `beat_phase`, or
/// seconds at 120 BPM without one.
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
pub fn stored_values(
    control: &crate::mappings::Control,
    stage: &StagePanel,
    engine: &Session,
) -> Vec<Edit> {
    let mut store = control.stored_values(engine);
    store.extend(stage.stored_values(engine));
    store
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
                (rev, Stage::read(engine.network(), engine.registry()))
            }
        };
        follow_live(engine, &mut model.1);
        model
    }

    /// Another network was loaded: node IDs start again there, so nothing
    /// remembered about launches, pending returns or the deck applies.
    fn forget_network(&mut self, generation: u64) {
        self.generation = generation;
        self.launcher = Launcher::default();
        self.deck = None;
        self.held = None;
        self.message = None;
        self.model = None;
        self.feeds = None;
        self.launched.clear();
        self.store_step = None;
    }

    /// Tells the Stage which undo step the last save stored live values in
    /// (call it after every save, before the Stage is next shown or run).
    pub fn saved_in(&mut self, store_step: Option<u64>) {
        self.store_step = store_step;
    }

    /// The one place a [`Launch`] reaches the engine: as the live value of
    /// the layer's `target` (A80), not an edit. A show thread (A78) would
    /// receive these commands instead.
    fn launch(&mut self, engine: &mut Session, launches: Vec<Launch>) {
        // Steps committed before this launch are not edits after it.
        if let Some(step) = engine.history().undo_stamp() {
            self.newest_step = self.newest_step.max(step);
        }
        for l in launches {
            let value = l.value();
            engine.set_live(l.layer, "target", Some(&value));
            match self.launched.iter_mut().find(|x| x.layer == l.layer) {
                Some(x) => x.value = value,
                None => {
                    let base = engine
                        .network()
                        .node(l.layer)
                        .and_then(|n| n.params.get("target"))
                        .cloned();
                    self.launched.push(Launched {
                        layer: l.layer,
                        value,
                        base,
                    });
                }
            }
        }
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
        // Save's step is the newest thing in the history: just committed
        // or redone (undo would revert it), or just undone.
        let by_save =
            self.store_step.is_some() && (undo == self.store_step || redo == self.store_step);
        let committed = undo.is_some_and(|step| step > self.newest_step);
        if let Some(step) = undo {
            self.newest_step = self.newest_step.max(step);
        }
        let launcher = &mut self.launcher;
        self.launched.retain_mut(|l| {
            let Some(node) = engine.network().node(l.layer) else {
                launcher.forget(l.layer);
                return false;
            };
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
            engine.clear_live_if(l.layer, "target", &l.value);
            launcher.forget(l.layer);
            false
        });
    }

    /// Edits storing what each layer the Stage launched on plays as its
    /// `target`, for saving (A80, as mapped values are stored): a held
    /// flash or a one-shot stores the clip it returns to. Layers whose live
    /// target another writer (the timeline, a mapping) has set since are
    /// left to it; a binding or expression stays.
    pub fn stored_values(&self, engine: &Session) -> Vec<Edit> {
        let (net, reg) = (engine.network(), engine.registry());
        self.launched
            .iter()
            .filter(|l| engine.live_values().get(l.layer, "target") == Some(&l.value))
            .filter_map(|l| {
                let value = match self.launcher.resting(l.layer) {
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

    /// Advances the Stage one frame (autopilot, one-shot returns) and
    /// returns the deck's mixer, which the frame cooks whatever node is
    /// viewed (`Engine::cook_frame_with`). Allocates nothing while the
    /// network does not change and nothing is launched.
    pub fn frame(&mut self, engine: &mut Session, time: f64) -> Option<NodeId> {
        let mut model = self.take_model(engine);
        let deck = model.1.deck();
        if self.deck != deck.map(|d| d.mixer) {
            // Another deck is shown: a flash or one-shot still out on the
            // old one returns now, as nothing will time it any more.
            let launcher = &self.launcher;
            let returns: Vec<Launch> = self
                .launched
                .iter()
                .filter_map(|l| {
                    let target = launcher.resting(l.layer)?;
                    Some(Launch {
                        layer: l.layer,
                        target,
                    })
                })
                .collect();
            self.launcher = Launcher::default();
            self.held = None;
            self.deck = deck.map(|d| d.mixer);
            if !returns.is_empty() {
                self.launch(engine, returns);
            }
        }
        if let Some(deck) = deck {
            let launches = self.launcher.tick(deck, now(engine, deck, time));
            if !launches.is_empty() {
                self.launch(engine, launches);
                follow_live(engine, &mut model.1);
            }
        }
        self.feed_ai(engine, &model, time);
        self.model = Some(model);
        self.deck
    }

    /// Feeds the Prompt Clips playing on each deck to the AI nodes that
    /// follow it, as live values (AI clips, FR-A5).
    fn feed_ai(&mut self, engine: &mut Session, model: &(u64, Stage), time: f64) {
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

    /// Whether the Stage needs frames although nothing changes on screen:
    /// a one-shot or flash waiting to return, or the autopilot on.
    pub fn wants_frames(&self) -> bool {
        self.launcher.busy()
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
        egui::ScrollArea::both().show(ui, |ui| self.grid(ui, engine, deck, beat));
        // A held flash returns when the button is let go anywhere.
        if let Some((layer, slot)) = self.held
            && !ui.input(|i| i.pointer.primary_down())
        {
            self.held = None;
            if let Some(l) = deck.layer(layer) {
                let launches = self.launcher.release(l, slot);
                self.launch(engine, launches);
            }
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
            if stage.decks.len() > 1 {
                ui.weak(format!(
                    "(1 of {} decks: set Stage Deck on a Mixer to show another)",
                    stage.decks.len()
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
                let launches = self.launcher.stop_all(deck);
                self.launch(engine, launches);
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
            ui.separator();
            for (param, label, value) in [
                ("crossfader", "Crossfader A/B", deck.crossfader),
                ("master", "Master", deck.master),
            ] {
                let mut v = value;
                let r = ui.add(egui::Slider::new(&mut v, 0.0..=1.0).text(label));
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
        });
    }

    fn grid(&mut self, ui: &mut Ui, engine: &mut Session, deck: &Deck, beat: f64) {
        let columns = deck.columns().max(1);
        let mut launches: Option<Vec<Launch>> = None;
        let mut edits: Option<(&str, Vec<Edit>)> = None;
        let mut clip_change: Option<ClipChange> = None;
        let mut seal = false;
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
                        launches = Some(self.launcher.column(deck, col, beat));
                    }
                }
                ui.end_row();
                // Top layer first, as it sits on top of the composite.
                for layer in deck.layers.iter().rev() {
                    let status = engine.status(layer.node).and_then(LayerStatus::parse);
                    ui.vertical(|ui| {
                        ui.strong(&layer.name);
                        if ui
                            .add_enabled(!editing, egui::Button::new("Stop").small())
                            .on_hover_text("Stops this layer")
                            .on_disabled_hover_text("Turn Edit clips off to launch and stop")
                            .clicked()
                        {
                            launches = Some(self.launcher.stop(layer));
                        }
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
                        let mut label = RichText::new(format!("{mark}{}", clip.label));
                        if fill.is_some() {
                            // The label keeps its contrast on the fill.
                            label = label.color(colours.on_clip);
                        }
                        let mut button = egui::Button::new(label)
                            .min_size(CELL)
                            .sense(egui::Sense::click_and_drag());
                        if let Some(fill) = fill {
                            button = button.fill(fill);
                        }
                        let mode = match clip.mode {
                            LaunchMode::Trigger => "trigger",
                            LaunchMode::Toggle => "toggle: again stops",
                            LaunchMode::Flash => "flash: plays while held",
                            LaunchMode::OneShot => "one-shot: returns after its length",
                        };
                        let r = ui.add(button).on_hover_text(format!(
                            "{} · slot {col} · {mode}{}",
                            clip.label,
                            if layer.target_driven {
                                " · target follows a channel; launching replaces it"
                            } else {
                                ""
                            }
                        ));
                        if clip.mode == LaunchMode::Flash {
                            if r.is_pointer_button_down_on() && self.held.is_none() {
                                self.held = Some((layer.node, col));
                                launches = Some(self.launcher.press(layer, col, beat));
                            }
                        } else if r.clicked() {
                            launches = Some(self.launcher.press(layer, col, beat));
                        }
                    }
                    ui.end_row();
                }
            });
        if let Some(l) = launches {
            self.message = None;
            self.launch(engine, l);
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

/// A clip's fields in Edit clips: label, launch mode and length, all
/// reachable with Tab. Typing a label is one undo step (on Enter or leaving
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
mod tests {
    //! CLAUDE.md rule 2 for the Stage's per-frame work.

    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    use lsr_core::graph::{Endpoint, Node, Wire};
    use serde_json::Value;

    use super::*;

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

    fn count(f: impl FnOnce()) -> usize {
        ALLOCS.with(|n| n.set(0));
        COUNTING.with(|c| c.set(true));
        f();
        COUNTING.with(|c| c.set(false));
        ALLOCS.with(Cell::get)
    }

    fn node(e: &mut Session, ty: &str, name: &str, params: &[(&str, Value)]) -> NodeId {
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

    fn wire(e: &mut Session, from: NodeId, to: NodeId, input: &str) {
        e.edit(
            "wire",
            [Edit::Connect {
                wire: Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, input)),
            }],
        )
        .unwrap();
    }

    /// A deck with a clock, two clips and the autopilot on (waiting long
    /// enough not to launch while measured): after warm-up, frames
    /// allocate nothing, and an edit is still seen.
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
            let t = f64::from(f) / 60.0;
            let deck = panel.frame(&mut e, t);
            assert_eq!(deck, Some(mixer));
            e.cook_frame_with(None, &[mixer], t).unwrap();
        }
        assert!(panel.wants_frames(), "the autopilot runs");
        let n = count(|| {
            for f in 30..150 {
                std::hint::black_box(panel.frame(&mut e, f64::from(f) / 60.0));
            }
        });
        assert_eq!(n, 0, "allocations in 120 Stage frames");

        // A live launch, then steady frames again.
        press(&mut panel, &mut e, layer, 1, 2.5);
        panel.frame(&mut e, 2.5);
        let n = count(|| {
            for f in 151..271 {
                std::hint::black_box(panel.frame(&mut e, f64::from(f) / 60.0));
            }
        });
        assert_eq!(n, 0, "allocations in 120 Stage frames after a launch");
        assert_eq!(target(&panel, layer), Some(1), "the model sees the launch");

        // The cached model follows edits (a real edit of target wins).
        set_target(&mut e, layer, -1);
        panel.frame(&mut e, 5.0);
        let (rev, _) = panel.model.as_ref().unwrap();
        assert_eq!(*rev, e.revision());
        assert_eq!(target(&panel, layer), None);
    }

    /// What `layer` plays in the panel's model.
    fn target(panel: &StagePanel, layer: NodeId) -> Option<usize> {
        let (_, stage) = panel.model.as_ref().unwrap();
        stage.deck().unwrap().layer(layer).unwrap().target
    }

    /// A press on `layer`'s clip `slot`, as the grid makes it.
    fn press(panel: &mut StagePanel, e: &mut Session, layer: NodeId, slot: usize, beat: f64) {
        let model = panel.take_model(e);
        let l = model.1.deck().unwrap().layer(layer).unwrap().clone();
        panel.model = Some(model);
        let launches = panel.launcher.press(&l, slot, beat);
        panel.launch(e, launches);
    }

    /// A deck of one layer (stored target 0) with triggers (0, 3), a
    /// two-beat one-shot (1) and a flash (2); no clock, so the beat is
    /// seconds × 2.
    fn deck(e: &mut Session) -> (NodeId, NodeId) {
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
        let undo = e.history().undo_label().map(str::to_owned);
        let rev = e.revision();
        let mut panel = StagePanel::default();
        panel.frame(&mut e, 0.0);
        press(&mut panel, &mut e, layer, 3, 0.0);
        panel.frame(&mut e, 0.1);
        assert_eq!(target(&panel, layer), Some(3), "playing, live");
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
        let store = stored_values(&crate::mappings::Control::new(false), &panel, &e);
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
        panel.frame(&mut e, 0.2);
        assert_eq!(target(&panel, layer), Some(3), "still playing after saving");
        assert!(stored_values(&crate::mappings::Control::new(false), &panel, &e).is_empty());

        // Reopened, the layer plays what was saved.
        crate::project::open(&mut e, &dir).unwrap();
        e.clear_live();
        let mut panel = StagePanel::default();
        panel.frame(&mut e, 0.0);
        assert_eq!(target(&panel, layer), Some(3));
        std::fs::remove_dir_all(&dir).ok();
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
        panel.frame(&mut e, 0.0);
        press(&mut panel, &mut e, layer, 1, 0.0);
        panel.frame(&mut e, 0.1);
        assert_eq!(target(&panel, layer), Some(1), "the one-shot plays");
        assert!(panel.wants_frames());

        // An unrelated edit (and its undo) keeps the launch.
        e.edit(
            "master",
            [Edit::SetParam {
                node: mixer,
                param: "master".into(),
                value: Some(Param::constant(json!(0.5))),
            }],
        )
        .unwrap();
        panel.frame(&mut e, 0.2);
        e.undo().unwrap();
        panel.frame(&mut e, 0.3);
        assert_eq!(target(&panel, layer), Some(1), "still the one-shot");

        set_target(&mut e, layer, 2);
        panel.frame(&mut e, 0.4);
        assert_eq!(target(&panel, layer), Some(2), "the edit plays");
        assert_eq!(e.live_values().get(layer, "target"), None, "released");
        assert!(!panel.wants_frames(), "the one-shot's return is dropped");
        panel.frame(&mut e, 10.0);
        assert_eq!(target(&panel, layer), Some(2), "and does not come back");

        // Undo is a real edit too: the stored 0 plays again.
        press(&mut panel, &mut e, layer, 0, 11.0);
        panel.frame(&mut e, 11.0);
        e.undo().unwrap();
        panel.frame(&mut e, 11.1);
        assert_eq!(target(&panel, layer), Some(0));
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
        panel.frame(&mut e, 0.0);
        press(&mut panel, &mut e, layer, 3, 0.0);
        panel.frame(&mut e, 0.1);
        assert_eq!(target(&panel, layer), Some(3));
        set_target(&mut e, layer, 0);
        panel.frame(&mut e, 0.2);
        assert_eq!(stored(&e, layer), json!(0));
        assert_eq!(target(&panel, layer), Some(0), "the edit plays");
        assert_eq!(e.live_values().get(layer, "target"), None, "released");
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
        panel.frame(&mut e, 0.0);
        press(&mut panel, &mut e, layer, 3, 0.0);
        panel.frame(&mut e, 0.1);
        let dir =
            std::env::temp_dir().join(format!("lsr-app-stage-undo-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stored_values(&crate::mappings::Control::new(false), &panel, &e);
        state.save_to(&mut e, &dir, store);
        panel.saved_in(state.store_step());
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(e.history().undo_label(), Some("Store mapped values"));
        panel.frame(&mut e, 0.2);

        assert!(e.undo().unwrap());
        panel.frame(&mut e, 0.3);
        assert_eq!(stored(&e, layer), json!(0), "the stored value went back");
        assert_eq!(target(&panel, layer), Some(3), "the launch plays on");
        assert!(e.redo().unwrap());
        panel.frame(&mut e, 0.4);
        assert_eq!(target(&panel, layer), Some(3));

        // An earlier, real edit of the layer undone after that is an edit.
        assert!(e.undo().unwrap());
        panel.frame(&mut e, 0.5);
        assert_eq!(target(&panel, layer), Some(3), "only Save's step so far");
        set_target(&mut e, layer, 2);
        panel.frame(&mut e, 0.6);
        assert_eq!(target(&panel, layer), Some(2), "a real edit after it plays");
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
        panel.frame(&mut e, 0.0);
        press(&mut panel, &mut e, layer, 3, 0.0);
        press(&mut panel, &mut e, layer, 1, 0.0);
        panel.frame(&mut e, 0.1);
        assert!(panel.wants_frames(), "a one-shot is out");

        // The same network again, as a project with the same IDs would be.
        let mut net = e.network().clone();
        net.apply(e.registry(), lsr_stage::set_target(layer, Some(1)))
            .unwrap();
        e.load(net).unwrap();
        panel.frame(&mut e, 0.2);
        assert!(!panel.wants_frames(), "no return is pending here");
        assert!(panel.launched.is_empty());
        panel.frame(&mut e, 10.0);
        assert_eq!(e.live_values().get(layer, "target"), None, "nothing fired");
        assert_eq!(target(&panel, layer), Some(1), "the loaded project's clip");
        assert!(stored_values(&crate::mappings::Control::new(false), &panel, &e).is_empty());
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
        panel.frame(&mut e, 0.0);
        press(&mut panel, &mut e, layer, 0, 0.0);
        press(&mut panel, &mut e, layer, 2, 0.0);
        panel.frame(&mut e, 0.1);
        assert_eq!(target(&panel, layer), Some(2), "the flash is held");
        let dir =
            std::env::temp_dir().join(format!("lsr-app-stage-flash-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let control = crate::mappings::Control::new(false);
        let store = stored_values(&control, &panel, &e);
        state.save_to(&mut e, &dir, store);
        panel.saved_in(state.store_step());
        assert!(!state.dirty(&e), "{:?}", state.message);
        assert_eq!(stored(&e, layer), json!(0), "the clip it returns to");
        panel.frame(&mut e, 0.2);
        assert_eq!(target(&panel, layer), Some(2), "the flash still plays");
        let l = panel
            .model
            .as_ref()
            .unwrap()
            .1
            .deck()
            .unwrap()
            .layer(layer)
            .unwrap()
            .clone();
        let back = panel.launcher.release(&l, 2);
        panel.launch(&mut e, back);
        panel.frame(&mut e, 0.3);
        assert_eq!(target(&panel, layer), Some(0), "released");
        assert!(
            stored_values(&control, &panel, &e).is_empty(),
            "nothing new to store"
        );

        // A one-shot pending (two beats = one second here).
        press(&mut panel, &mut e, layer, 1, 0.6);
        panel.frame(&mut e, 0.3);
        assert_eq!(target(&panel, layer), Some(1));
        assert!(
            stored_values(&control, &panel, &e).is_empty(),
            "returns to the stored 0"
        );
        panel.frame(&mut e, 1.4);
        assert_eq!(target(&panel, layer), Some(0), "returned after its length");
        std::fs::remove_dir_all(&dir).ok();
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
        let mut player = lsr_timeline::Player::new(doc, e.engine());
        player.transport.play();
        player.tick(e.engine_mut(), 0.0);
        let mut panel = StagePanel::default();
        panel.frame(&mut e, 0.0);
        press(&mut panel, &mut e, layer, 2, 0.0);
        player.tick(e.engine_mut(), 0.1);
        assert_eq!(
            player.timeline().current(),
            Some(0),
            "the Stage launched the cue"
        );
        assert!(player.transport.time() >= 8.0, "the playhead jumped to it");
    }
}
