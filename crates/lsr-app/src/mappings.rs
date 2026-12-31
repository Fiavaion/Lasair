//! MIDI/OSC mappings in the app (FR-S5, docs/mappings.md): learn from the
//! Parameters panel and the Mappings window (list, edit, delete, live
//! input monitor). What runs (the inputs, the runtime applied each frame,
//! OSCQuery) is in the show (PRD A78, `control_run.rs`); this module sends
//! it the project's mappings and reads back its state.
//!
//! The project's mappings live in `ProjectState::meta.mappings` (saved as
//! `mappings.toml`). Mapped values are live values (A54): not edits, not
//! saved. Saving stores what each mapping last wrote as its parameter's
//! value ([`stored_values`]), so a show reopens where it was left.
//! Learning, editing and deleting a mapping are undo steps
//! ([`MetaHistory`]); a drag or typing in one field is one step.
//!
//! Learn and the input monitor use the hub the inputs deliver to, which
//! this module makes and shares with the show: a learned control becomes a
//! mapping here, in the document.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use crate::session::Session;
use egui::{RichText, Ui};
use lsr_core::graph::{Edit, NodeId, Param};
use lsr_core::registry::ParamSchema;
use lsr_format::Mappings;
use lsr_format::mappings::{Curve, Mode, PadButton, PadGrid, Target};
use lsr_io::mapping::{self, ControlHub, PadArm, PadLearned, Waker};

use crate::control_run::{ControlCommand, ControlSettings, QUIET, QueryStatus};
use crate::meta_undo::{Gesture, MetaHistory};
use crate::settings::UiSettings;

/// A change made in the Mappings window: its undo label and gesture.
type Change = (&'static str, Option<Gesture>);

/// The editor's side of the open project's mappings.
#[derive(Debug)]
pub struct Control {
    /// Where the inputs deliver; the show's running half has a clone.
    hub: ControlHub,
    /// The show was given the hub.
    attached: bool,
    /// The mappings and project name the show has.
    sent: Option<(Mappings, String)>,
    /// [`Session::expansion`] when they were sent.
    expansion: u64,
    sent_settings: Option<ControlSettings>,
    /// `ProjectState::opened` last seen.
    opened: Option<u64>,
    /// `--oscquery`: advertise even if the project does not ask to.
    force_oscquery: bool,
    /// Listen for OSC without an OSC mapping (to watch the monitor); for
    /// this session only.
    pub listen: bool,
    /// The Mappings window is shown.
    pub open: bool,
    /// Asked for in the window, sent with the next frame.
    retry: bool,
    rescan: bool,
    /// A pad grid learn waits ([`PadLearn`]).
    pad_learn: Option<PadLearn>,
    /// The pad grid's buttons as typed, by [`PadField`].
    pad_text: [String; PadField::ALL.len()],
}

/// What the next pad pressed teaches the pad grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PadLearn {
    /// Layer 1's first clip: the device, the channel and `first`.
    First,
    /// The pad under it, layer 2's first clip: `row_step`.
    NextRow,
    /// A button beside the pads.
    Button(PadField),
}

/// A setting of the pad grid that is a button beside the pads, or a list
/// of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PadField {
    Columns,
    Stops,
    StopAll,
    PageUp,
    PageDown,
    PageLeft,
    PageRight,
}

impl PadField {
    const ALL: [Self; 7] = [
        Self::Columns,
        Self::Stops,
        Self::StopAll,
        Self::PageUp,
        Self::PageDown,
        Self::PageLeft,
        Self::PageRight,
    ];

    /// How the window lays them out.
    const ROWS: [&[Self]; 4] = [
        &[Self::Columns, Self::Stops],
        &[Self::StopAll],
        &[Self::PageUp, Self::PageDown],
        &[Self::PageLeft, Self::PageRight],
    ];

    /// Its label, what it does, and its undo gesture.
    fn text(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Columns => (
                "Column buttons",
                "Buttons that launch a column, by column (space between)",
                "pad column notes",
            ),
            Self::Stops => (
                "Stop buttons",
                "Buttons that stop a layer, by layer (space between)",
                "pad stop notes",
            ),
            Self::StopAll => (
                "Stop all",
                "A button that stops every layer; empty for none",
                "pad stop all",
            ),
            Self::PageUp => (
                "Page up",
                "A button that moves the pads to the layers above; empty for none",
                "pad page up",
            ),
            Self::PageDown => (
                "Page down",
                "A button that moves the pads to the layers below; empty for none",
                "pad page down",
            ),
            Self::PageLeft => (
                "Page left",
                "A button that moves the pads to the clips before; empty for none",
                "pad page left",
            ),
            Self::PageRight => (
                "Page right",
                "A button that moves the pads to the clips after; empty for none",
                "pad page right",
            ),
        }
    }

    /// How many buttons it takes.
    fn max(self) -> usize {
        match self {
            Self::Columns | Self::Stops => 16,
            _ => 1,
        }
    }

    fn single(self, g: &mut PadGrid) -> Option<&mut Option<PadButton>> {
        match self {
            Self::Columns | Self::Stops => None,
            Self::StopAll => Some(&mut g.stop_all),
            Self::PageUp => Some(&mut g.page_up),
            Self::PageDown => Some(&mut g.page_down),
            Self::PageLeft => Some(&mut g.page_left),
            Self::PageRight => Some(&mut g.page_right),
        }
    }

    fn get(self, g: &mut PadGrid) -> Vec<PadButton> {
        match self {
            Self::Columns => g.column_notes.clone(),
            Self::Stops => g.stop_notes.clone(),
            _ => self.single(g).and_then(|b| *b).into_iter().collect(),
        }
    }

    fn set(self, g: &mut PadGrid, buttons: Vec<PadButton>) {
        match self {
            Self::Columns => g.column_notes = buttons,
            Self::Stops => g.stop_notes = buttons,
            _ => {
                if let Some(b) = self.single(g) {
                    *b = buttons.first().copied();
                }
            }
        }
    }

    /// Takes a learned button: a list gets it as its next one.
    fn learn(self, g: &mut PadGrid, button: PadButton) {
        let mut buttons = self.get(g);
        if self.max() == 1 {
            buttons.clear();
        }
        if buttons.len() < self.max() && !buttons.contains(&button) {
            buttons.push(button);
        }
        self.set(g, buttons);
    }
}

/// Puts what a pad learn heard into the pad grid; whether that changed it.
fn learn_pad(grid: &mut Option<PadGrid>, learn: PadLearn, heard: PadLearned) -> bool {
    let before = grid.clone();
    match (learn, heard.button) {
        (PadLearn::First, PadButton::Note(note)) => {
            let g = grid.get_or_insert_with(PadGrid::default);
            g.device = heard.device;
            g.channel = Some(heard.channel);
            g.first = note;
        }
        (PadLearn::NextRow, PadButton::Note(note)) => {
            if let Some(g) = grid
                && let Ok(step) = i8::try_from(i16::from(note) - i16::from(g.first))
                && (-64..=64).contains(&step)
            {
                g.row_step = step;
            }
        }
        (PadLearn::Button(field), button) => {
            if let Some(g) = grid {
                field.learn(g, button);
            }
        }
        // The hub gives those two notes only (`PadArm::Pad`).
        (PadLearn::First | PadLearn::NextRow, PadButton::Cc(_)) => {}
    }
    *grid != before
}

impl Control {
    pub fn new(force_oscquery: bool) -> Self {
        Self {
            hub: ControlHub::default(),
            attached: false,
            sent: None,
            expansion: 0,
            sent_settings: None,
            opened: None,
            force_oscquery,
            listen: false,
            open: false,
            retry: false,
            rescan: false,
            pad_learn: None,
            pad_text: Default::default(),
        }
    }

    /// Once per frame: learn (an undo step in `history`), then the show is
    /// given the mappings and switches if they changed (inputs on this
    /// computer only when `local`).
    #[allow(clippy::too_many_arguments)]
    pub fn frame(
        &mut self,
        ctx: &egui::Context,
        engine: &mut Session,
        maps: &mut Mappings,
        name: &str,
        opened: u64,
        history: &mut MetaHistory,
        local: bool,
    ) {
        if !self.attached {
            // A control that arrives asks for a frame, of the show (which
            // may be asleep with nothing to do) and of the editor.
            let (c, show) = (ctx.clone(), engine.show_waker());
            self.hub.set_waker(Some(Waker(Arc::new(move || {
                if let Some(show) = &show {
                    show.unpark();
                }
                crate::wake::editor(&c);
            }))));
        }
        let fresh = self.opened != Some(opened);
        if fresh {
            self.opened = Some(opened);
            self.hub.cancel_learn();
        }
        history.follow(opened, maps);
        if self
            .hub
            .learn_into(maps, |t| {
                param_schema(engine, t.node, &t.param).map(|p| p.kind)
            })
            .is_some()
        {
            history.mappings_changed("Learn mapping", None, maps);
            self.open = true;
        }
        self.sync(engine, maps, name, fresh, local);
        if engine.control_report().waiting {
            // A changed port waits to settle: come back when it has.
            ctx.request_repaint_after(QUIET);
        }
    }

    /// Gives the show what its running half needs: the hub (once), the
    /// mappings and the switches when they changed, and what the window
    /// asked for. `fresh`: another project was opened, whose nodes must
    /// not get the old one's live values.
    fn sync(
        &mut self,
        engine: &mut Session,
        maps: &Mappings,
        name: &str,
        fresh: bool,
        local: bool,
    ) {
        if !self.attached {
            engine.control(ControlCommand::Hub(self.hub.clone()));
            self.attached = true;
        }
        // Also when what a Pack's promoted parameter drives changed: the
        // show gets the mappings for the network as it cooks now.
        if fresh
            || self.expansion != engine.expansion()
            || self
                .sent
                .as_ref()
                .is_none_or(|(m, n)| m != maps || n != name)
        {
            self.expansion = engine.expansion();
            self.sent = Some((maps.clone(), name.to_owned()));
            engine.control(ControlCommand::Mappings {
                doc: Box::new(maps.clone()),
                name: name.to_owned(),
                fresh,
            });
        }
        let settings = ControlSettings {
            local,
            listen: self.listen,
            window: self.open,
            force_oscquery: self.force_oscquery,
        };
        if self.sent_settings != Some(settings) {
            self.sent_settings = Some(settings);
            engine.control(ControlCommand::Settings(settings));
        }
        if std::mem::take(&mut self.retry) {
            engine.control(ControlCommand::Retry);
        }
        if std::mem::take(&mut self.rescan) {
            engine.control(ControlCommand::Rescan);
        }
    }

    /// The parameter waiting for a control, if any.
    fn armed(&self) -> Option<Target> {
        self.hub.armed()
    }

    /// The mapped parameters, as the show has them.
    fn targets(&self) -> impl Iterator<Item = &Target> {
        self.sent
            .iter()
            .flat_map(|(maps, _)| &maps.mappings)
            .map(|m| &m.target)
    }

    /// Adds learn to a parameter's label (right-click) and marks mapped
    /// and armed parameters. Called by the Parameters panel.
    pub fn param_label(&mut self, label: &egui::Response, node: NodeId, p: &ParamSchema) {
        if !mapping::mappable(&p.kind) {
            return;
        }
        let armed = self.armed().filter(|t| t.node == node && t.param == p.name);
        let mapped: Vec<String> = self
            .targets()
            .filter(|t| t.node == node && t.param == p.name)
            .map(|t| match t.component {
                Some(c) => format!("component {c}"),
                None => "mapped".to_owned(),
            })
            .collect();
        let ui_painter = label.ctx.layer_painter(label.layer_id);
        if armed.is_some() || !mapped.is_empty() {
            let theme =
                crate::theme::Theme::for_dark_mode(label.ctx.global_style().visuals.dark_mode);
            let colour = if armed.is_some() {
                theme.views.learn_active
            } else {
                theme.views.learn_mapped
            };
            ui_painter.circle_filled(label.rect.left_center() - egui::vec2(5.0, 0.0), 2.5, colour);
        }
        let n = mapping::components(&p.kind);
        let label = if armed.is_some() {
            label
                .clone()
                .on_hover_text("Waiting for a MIDI or OSC control… (right-click to cancel)")
        } else if !mapped.is_empty() {
            label
                .clone()
                .on_hover_text(format!("MIDI/OSC: {}", mapped.join(", ")))
        } else {
            label.clone()
        };
        label.context_menu(|ui| {
            if armed.is_some() {
                if ui.button("Cancel learn").clicked() {
                    self.hub.cancel_learn();
                    ui.close();
                }
                return;
            }
            let arm = |ui: &mut Ui, text: String, component: Option<usize>| {
                if ui
                    .button(text)
                    .on_hover_text("Move a MIDI control or send OSC to map it here")
                    .clicked()
                {
                    self.hub.arm(Target {
                        node,
                        param: p.name.clone(),
                        component,
                    });
                    ui.close();
                }
            };
            if n == 0 {
                arm(ui, "Learn MIDI/OSC".to_owned(), None);
            } else {
                const NAMES: [&str; 4] = ["x / red", "y / green", "z / blue", "w / alpha"];
                for (c, name) in NAMES.iter().enumerate().take(n) {
                    arm(ui, format!("Learn {name}"), Some(c));
                }
                arm(ui, "Learn all components".to_owned(), None);
            }
            if ui.button("Mappings…").clicked() {
                self.open = true;
                ui.close();
            }
        });
    }

    /// The Mappings window: settings, the list (edit, delete) and the
    /// live input monitor. Each change to the project's settings is an
    /// undo step in `history`; "this computer only" is the user's
    /// (`settings`), saved there.
    pub fn window(
        &mut self,
        ctx: &egui::Context,
        engine: Option<&Session>,
        maps: &mut Mappings,
        history: &mut MetaHistory,
        settings: &mut UiSettings,
    ) {
        let mut open = self.open;
        let mut change = None;
        egui::Window::new("Mappings")
            .open(&mut open)
            .default_size([620.0, 480.0])
            .show(ctx, |ui| {
                change = self.window_ui(ui, engine, maps, settings)
            });
        if let Some((label, gesture)) = change {
            history.mappings_changed(label, gesture, maps);
        }
        self.open = open;
        if open {
            // The monitor updates as messages arrive.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// The window's contents; returns the change made this frame.
    fn window_ui(
        &mut self,
        ui: &mut Ui,
        engine: Option<&Session>,
        maps: &mut Mappings,
        settings: &mut UiSettings,
    ) -> Option<Change> {
        let mut change = self.status_ui(ui, engine, maps, settings);
        ui.separator();
        if let Some(t) = self.armed() {
            ui.horizontal(|ui| {
                ui.colored_label(
                    crate::theme::Theme::of(ui).views.learn_active,
                    format!("Learning {}: move a control…", target_label(engine, &t)),
                );
                if ui.button("Cancel").clicked() {
                    self.hub.cancel_learn();
                }
            });
        }
        ui.strong(format!("{} mappings", maps.mappings.len()));
        let mut remove = None;
        egui::ScrollArea::vertical()
            .id_salt("lsr-mappings-list")
            .max_height(260.0)
            .show(ui, |ui| {
                for m in &mut maps.mappings {
                    ui.push_id(m.id, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(m.source.label());
                            ui.weak("→");
                            let target = target_label(engine, &m.target);
                            let missing =
                                engine.is_some_and(|e| e.network().node(m.target.node).is_none());
                            if missing {
                                ui.colored_label(crate::theme::Theme::of(ui).error_text, target)
                                    .on_hover_text("This node is not in the patch");
                            } else {
                                ui.label(target);
                            }
                            if ui.small_button("delete").clicked() {
                                remove = Some(m.id);
                            }
                        });
                        ui.horizontal(|ui| {
                            let (curve, mode) = (m.curve, m.mode);
                            ui.weak("in");
                            let mut range =
                                ui.add(egui::DragValue::new(&mut m.input[0]).speed(0.1));
                            range |= ui.add(egui::DragValue::new(&mut m.input[1]).speed(0.1));
                            ui.weak("out");
                            range |= ui.add(egui::DragValue::new(&mut m.output[0]).speed(0.01));
                            range |= ui.add(egui::DragValue::new(&mut m.output[1]).speed(0.01));
                            if range.changed() {
                                change = Some(("Edit mapping range", Some(("map range", m.id))));
                            }
                            curve_ui(ui, m.id, &mut m.curve);
                            if m.curve != curve {
                                change = Some(("Edit mapping curve", Some(("map curve", m.id))));
                            }
                            egui::ComboBox::from_id_salt(("lsr-map-mode", m.id))
                                .selected_text(m.mode.name())
                                .show_ui(ui, |ui| {
                                    for mode in Mode::ALL {
                                        ui.selectable_value(&mut m.mode, mode, mode.name());
                                    }
                                });
                            if m.mode != mode {
                                change = Some(("Edit mapping mode", None));
                            }
                            if ui
                                .checkbox(&mut m.pickup, "pick-up")
                                .on_hover_text(
                                    "Soft takeover: wait until the control reaches the value",
                                )
                                .changed()
                            {
                                change = Some(("Edit mapping pick-up", None));
                            }
                        });
                    });
                    ui.separator();
                }
            });
        if let Some(id) = remove {
            maps.remove(id);
            change = Some(("Delete mapping", None));
        }
        ui.separator();
        if let Some(c) = self.pad_grid_ui(ui, engine, maps) {
            change = Some(c);
        }
        ui.separator();
        self.monitor_ui(ui);
        change
    }

    /// The Stage's pad grid (PRD A114, docs/mappings.md): on or off, its
    /// device, layout, extra notes and lights; returns the change made.
    fn pad_grid_ui(
        &mut self,
        ui: &mut Ui,
        engine: Option<&Session>,
        maps: &mut Mappings,
    ) -> Option<Change> {
        let mut change: Option<Change> = None;
        // A learn the hub heard.
        if let (Some(learn), Some(heard)) = (self.pad_learn, self.hub.take_pad_learned()) {
            if learn_pad(&mut maps.pad_grid, learn, heard) {
                change = Some(("Learn pad grid", None));
            }
            self.pad_learn = None;
        }
        let pad_text = &mut self.pad_text;
        let mut learn_click = None;
        let pad_learn = self.pad_learn;
        egui::CollapsingHeader::new("Pad grid (Stage)")
            .id_salt("lsr-pad-grid")
            .default_open(maps.pad_grid.is_some())
            .show(ui, |ui| {
                let mut on = maps.pad_grid.is_some();
                if ui
                    .checkbox(&mut on, "Launch the Stage's clips from a controller's pads")
                    .changed()
                {
                    maps.pad_grid = on.then(PadGrid::default);
                    change = Some(("Pad grid on or off", None));
                }
                let Some(g) = &mut maps.pad_grid else {
                    return;
                };
                // One undo step per field and drag (or typing run).
                let edited = |c: &mut Option<Change>, r: &egui::Response, what: &'static str| {
                    if r.changed() {
                        *c = Some(("Edit pad grid", Some((what, 0))));
                    }
                };
                ui.horizontal(|ui| {
                    let l = ui.label("Device");
                    let r = ui
                        .add(egui::TextEdit::singleline(&mut g.device).desired_width(140.0))
                        .labelled_by(l.id)
                        .on_hover_text(
                            "Part of the controller's name, for its input and the output its \
                             lights go to; empty: any input, no lights",
                        );
                    edited(&mut change, &r, "pad device");
                    let l = ui.label("Channel");
                    let mut ch = g.channel.unwrap_or(0);
                    let r = ui
                        .add(egui::DragValue::new(&mut ch).range(0..=16))
                        .labelled_by(l.id)
                        .on_hover_text("1 to 16; 0 is any channel");
                    if r.changed() {
                        g.channel = (ch > 0).then_some(ch);
                    }
                    edited(&mut change, &r, "pad channel");
                });
                ui.horizontal(|ui| {
                    let l = ui.label("Layers");
                    let r = ui
                        .add(egui::DragValue::new(&mut g.rows).range(1..=16))
                        .labelled_by(l.id);
                    edited(&mut change, &r, "pad rows");
                    let l = ui.label("× clips");
                    let r = ui
                        .add(egui::DragValue::new(&mut g.columns).range(1..=16))
                        .labelled_by(l.id);
                    edited(&mut change, &r, "pad columns");
                    let l = ui.label("from layer");
                    let mut layer = g.layer_offset + 1;
                    let r = ui
                        .add(egui::DragValue::new(&mut layer).range(1..=1024))
                        .labelled_by(l.id)
                        .on_hover_text("The Stage tab's layer the first row plays, top first");
                    if r.changed() {
                        g.layer_offset = layer - 1;
                    }
                    edited(&mut change, &r, "pad layer offset");
                    let l = ui.label("and clip");
                    let mut clip = g.column_offset + 1;
                    let r = ui
                        .add(egui::DragValue::new(&mut clip).range(1..=16))
                        .labelled_by(l.id)
                        .on_hover_text("The clip slot the first column plays (a layer has 16)");
                    if r.changed() {
                        g.column_offset = clip - 1;
                    }
                    edited(&mut change, &r, "pad column offset");
                });
                ui.horizontal(|ui| {
                    let l = ui.label("First pad: note");
                    let r = ui
                        .add(egui::DragValue::new(&mut g.first).range(0..=127))
                        .labelled_by(l.id)
                        .on_hover_text("The note of the first layer's first clip");
                    edited(&mut change, &r, "pad first");
                    let l = ui.label("next row");
                    let r = ui
                        .add(egui::DragValue::new(&mut g.row_step).range(-64..=64))
                        .labelled_by(l.id)
                        .on_hover_text(
                            "Notes from one layer's row to the next: negative on a grid numbered \
                             from the bottom",
                        );
                    edited(&mut change, &r, "pad row step");
                    for (learn, label, hover) in [
                        (
                            PadLearn::First,
                            "Learn first pad",
                            "Press the pad for the top layer's first clip",
                        ),
                        (
                            PadLearn::NextRow,
                            "Learn next row",
                            "Press the pad below the first one",
                        ),
                    ] {
                        if ui
                            .selectable_label(pad_learn == Some(learn), label)
                            .on_hover_text(hover)
                            .clicked()
                        {
                            learn_click = Some(learn);
                        }
                    }
                });
                // Typed with spaces between: the text is kept while the
                // field has the focus, so a space typed stays.
                for row in PadField::ROWS {
                    ui.horizontal(|ui| {
                        for &field in row {
                            let (label, hover, gesture) = field.text();
                            let text = &mut pad_text[field as usize];
                            let l = ui.label(label);
                            let id = egui::Id::unique(("lsr-pad-notes", field as usize));
                            if !ui.memory(|m| m.has_focus(id)) {
                                let shown: Vec<String> =
                                    field.get(g).iter().map(PadButton::to_string).collect();
                                *text = shown.join(" ");
                            }
                            let width = if field.max() == 1 { 44.0 } else { 120.0 };
                            let r = ui
                                .add(egui::TextEdit::singleline(text).id(id).desired_width(width))
                                .labelled_by(l.id)
                                .on_hover_text(format!(
                                    "{hover}. A note is its number, a CC is cc and its number: \
                                     cc104"
                                ));
                            if r.changed() {
                                let typed = text.to_lowercase();
                                let buttons = typed.split_whitespace().filter_map(PadButton::parse);
                                field.set(g, buttons.take(field.max()).collect());
                            }
                            edited(&mut change, &r, gesture);
                            let learn = PadLearn::Button(field);
                            let waits = pad_learn == Some(learn);
                            let r = ui.selectable_label(waits, "Learn").on_hover_text(
                                if field.max() == 1 {
                                    "Press the button on the controller"
                                } else {
                                    "Press the next button of the list on the controller"
                                },
                            );
                            r.widget_info(|| {
                                egui::WidgetInfo::selected(
                                    egui::Role::Button,
                                    true,
                                    waits,
                                    format!("Learn {}", label.to_lowercase()),
                                )
                            });
                            if r.clicked() {
                                learn_click = Some(learn);
                            }
                        }
                    });
                }
                if let Some(bank) = engine.and_then(|e| e.control_report().pad_bank) {
                    ui.weak(bank.to_string());
                }
                ui.horizontal(|ui| {
                    ui.label("Lights (velocity):");
                    for (label, v, key) in [
                        ("empty", &mut g.lights.empty, "pad light empty"),
                        ("clip", &mut g.lights.clip, "pad light clip"),
                        ("queued", &mut g.lights.queued, "pad light queued"),
                        ("playing", &mut g.lights.playing, "pad light playing"),
                    ] {
                        let l = ui.label(label);
                        let r = ui
                            .add(egui::DragValue::new(v).range(0..=127))
                            .labelled_by(l.id)
                            .on_hover_text("Brightness on most controllers, a colour on some");
                        edited(&mut change, &r, key);
                    }
                });
                // Where the lights go, or why they do not.
                if !g.device.is_empty() {
                    let out = engine.and_then(|e| e.control_report().pad_lights.1.as_ref());
                    match out.map(|o| (o.port(), o.error())) {
                        Some((Some(port), _)) => {
                            ui.weak(format!("Lights go to {port}"));
                        }
                        Some((None, Some(e))) => {
                            ui.colored_label(
                                crate::theme::Theme::of(ui).error_text,
                                format!("Lights: {e}"),
                            )
                            .on_hover_text(
                                "No MIDI output's name contains the device: shorten it to a part \
                                 the input and output share",
                            );
                        }
                        _ => {
                            ui.weak("Lights: looking for the output…");
                        }
                    }
                }
                if let Some(learn) = pad_learn {
                    ui.colored_label(
                        crate::theme::Theme::of(ui).views.learn_active,
                        match learn {
                            PadLearn::First => {
                                "Press the pad for the top layer's first clip…".to_owned()
                            }
                            PadLearn::NextRow => "Press the pad below the first one…".to_owned(),
                            PadLearn::Button(field) => format!(
                                "{}: press the button, on the pads' device and channel…",
                                field.text().0
                            ),
                        },
                    );
                }
            });
        if let Some(learn) = learn_click {
            if self.pad_learn == Some(learn) {
                self.pad_learn = None;
                self.hub.cancel_pad();
            } else {
                self.pad_learn = Some(learn);
                self.hub.arm_pad(match learn {
                    PadLearn::First | PadLearn::NextRow => PadArm::Pad,
                    PadLearn::Button(_) => PadArm::Button,
                });
            }
        }
        change
    }

    /// Ports, where OSC is received, OSCQuery and MIDI inputs; returns the
    /// change made to the project.
    fn status_ui(
        &mut self,
        ui: &mut Ui,
        engine: Option<&Session>,
        maps: &mut Mappings,
        settings: &mut UiSettings,
    ) -> Option<Change> {
        // What runs, as of the show's last frame (nothing without a GPU).
        let report = engine.map(Session::control_report);
        let red = crate::theme::Theme::of(ui).error_text;
        let mut change = None;
        ui.horizontal(|ui| {
            ui.label("OSC port");
            if ui
                .add(egui::DragValue::new(&mut maps.osc.port).range(1..=65535))
                .changed()
            {
                change = Some(("OSC port", Some(("osc port", 0))));
            }
            match report.and_then(|r| r.osc.as_ref()) {
                None => ui.weak("not listening (no OSC mapping, learn or Listen)"),
                Some(None) => ui.weak("opening…"),
                Some(Some(Ok(a))) => ui.weak(listening_text(*a)),
                Some(Some(Err(e))) => ui.colored_label(red, format!("cannot listen: {e}")),
            };
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.listen, "Listen").on_hover_text(
                "Receive OSC now, without an OSC mapping (to watch the input monitor). \
                 This session only.",
            );
            if ui
                .checkbox(&mut settings.osc_local, "This computer only")
                .on_hover_text(
                    "Receive OSC and answer OSCQuery on 127.0.0.1 only: phones and \
                     controllers on the network cannot reach them. Off: they can (the \
                     usual). Your setting, not saved in the project.",
                )
                .changed()
            {
                settings.save();
            }
        });
        ui.horizontal(|ui| {
            if ui
                .checkbox(&mut maps.osc.oscquery, "OSCQuery")
                .on_hover_text("Advertise every parameter over HTTP JSON and mDNS (_oscjson._tcp)")
                .changed()
            {
                change = Some(("OSCQuery", None));
            }
            ui.label("HTTP port");
            if ui
                .add(egui::DragValue::new(&mut maps.osc.oscquery_port).range(1..=65535))
                .changed()
            {
                change = Some(("OSCQuery port", Some(("oscquery port", 0))));
            }
            if self.force_oscquery {
                ui.weak("(on: --oscquery)");
            }
            let on = maps.osc.oscquery || self.force_oscquery;
            match report.map(|r| &r.query) {
                None => {}
                // On, but not started yet: the show has not had a frame
                // since, or the port is still changing (see `QUIET`).
                Some(QueryStatus::Off) => {
                    if on {
                        ui.weak("starting…");
                    }
                }
                Some(QueryStatus::Starting) => {
                    ui.weak("starting…");
                }
                Some(QueryStatus::Failed(e)) => {
                    ui.colored_label(red, e);
                    // Holds no socket: started again next frame.
                    self.retry |= ui.small_button("retry").clicked();
                }
                Some(QueryStatus::Running {
                    local,
                    port,
                    mdns_error,
                }) => {
                    let ip = if *local {
                        Ipv4Addr::LOCALHOST
                    } else {
                        Ipv4Addr::UNSPECIFIED
                    };
                    ui.weak(listening_text(SocketAddr::from((ip, *port))));
                    if let Some(e) = mdns_error {
                        ui.colored_label(red, format!("mDNS: {e}"));
                    }
                }
            }
        });
        let inputs = report.map_or(&[][..], |r| &r.midi);
        ui.horizontal_wrapped(|ui| {
            ui.label("MIDI in:");
            if inputs.is_empty() {
                ui.weak("none");
            }
            for (name, error) in inputs {
                match error {
                    Some(e) => ui
                        .colored_label(crate::theme::Theme::of(ui).error_text, name)
                        .on_hover_text(e),
                    None => ui.label(name),
                };
            }
            if ui
                .small_button("rescan")
                .on_hover_text("Open MIDI inputs plugged in since")
                .clicked()
            {
                self.rescan = true;
            }
        });
        change
    }

    fn monitor_ui(&self, ui: &mut Ui) {
        let log = self.hub.monitor();
        ui.horizontal(|ui| {
            ui.strong("Input monitor");
            ui.weak(format!("{} messages", self.hub.received()));
        });
        egui::ScrollArea::vertical()
            .id_salt("lsr-mappings-monitor")
            .stick_to_bottom(true)
            .max_height(160.0)
            .show(ui, |ui| {
                if log.is_empty() {
                    ui.weak("Move a MIDI control or send OSC to see it here.");
                }
                let now = std::time::Instant::now();
                for e in &log {
                    let age = now.saturating_duration_since(e.at).as_secs_f32();
                    ui.label(RichText::new(format!("{age:>6.1}s  {}", e.text)).monospace());
                }
            });
    }
}

/// Where a socket listens, in words.
fn listening_text(a: SocketAddr) -> String {
    if a.ip().is_unspecified() {
        format!(
            "listening on every network interface, port {} ({a})",
            a.port()
        )
    } else {
        format!("listening on {a} (this computer only)")
    }
}

fn curve_ui(ui: &mut Ui, id: u64, curve: &mut Curve) {
    let name = match curve {
        Curve::Linear => "linear",
        Curve::Exp(_) => "exp",
        Curve::Step(_) => "step",
    };
    egui::ComboBox::from_id_salt(("lsr-map-curve", id))
        .selected_text(name)
        .show_ui(ui, |ui| {
            if ui.selectable_label(name == "linear", "linear").clicked() {
                *curve = Curve::Linear;
            }
            if ui.selectable_label(name == "exp", "exponential").clicked() && name != "exp" {
                *curve = Curve::Exp(2.0);
            }
            if ui.selectable_label(name == "step", "step").clicked() && name != "step" {
                *curve = Curve::Step(4);
            }
        });
    match curve {
        Curve::Exp(a) => {
            ui.add(egui::DragValue::new(a).speed(0.05).range(-20.0..=20.0))
                .on_hover_text("Amount: above 0 starts slow, below 0 starts fast");
        }
        Curve::Step(n) => {
            ui.add(egui::DragValue::new(n).range(2..=128))
                .on_hover_text("Levels");
        }
        Curve::Linear => {}
    }
}

fn param_schema(engine: &Session, node: NodeId, param: &str) -> Option<ParamSchema> {
    let n = engine.network().node(node)?;
    engine
        .registry()
        .get(&n.type_id)?
        .params
        .iter()
        .find(|p| p.name == param)
        .cloned()
}

fn target_label(engine: Option<&Session>, t: &Target) -> String {
    let node = engine
        .and_then(|e| e.network().node(t.node))
        .map_or_else(|| t.node.to_string(), |n| n.name.clone());
    match t.component {
        Some(c) => format!("{node}.{}[{c}]", t.param),
        None => format!("{node}.{}", t.param),
    }
}

/// Edits storing what each mapping last wrote as its parameter's value
/// (only the components mappings drive), for saving: a show reopens where
/// the controls left it. Bindings and expressions stay; parameters no
/// mapping has written, and live values from the timeline or OSCQuery,
/// are left alone.
pub fn stored_values(engine: &Session) -> Vec<Edit> {
    let written = engine.control_written();
    store_edits(engine, written.iter().map(|(t, y)| (t, *y)))
}

/// Edits setting each target's stored value to what its mapping wrote,
/// component by component; unchanged values give no edit.
fn store_edits<'a>(
    engine: &Session,
    written: impl Iterator<Item = (&'a Target, f64)>,
) -> Vec<Edit> {
    let (net, reg) = (engine.network(), engine.registry());
    let mut values: Vec<(NodeId, &str, serde_json::Value)> = Vec::new();
    for (t, y) in written {
        let Some((kind, stored)) = mapping::resolve(net, reg, t.node, &t.param, None) else {
            continue;
        };
        let at = values
            .iter()
            .position(|(n, p, _)| *n == t.node && *p == t.param);
        let current = at.map_or(stored, |i| &values[i].2);
        let Some(v) = mapping::live_value(kind, current, t.component, y) else {
            continue;
        };
        match at {
            Some(i) => values[i].2 = v,
            None => values.push((t.node, &t.param, v)),
        }
    }
    values
        .into_iter()
        .filter_map(|(node, param, value)| {
            if net.param_value(reg, node, param) == Some(&value) {
                return None;
            }
            let mut p = net
                .node(node)?
                .params
                .get(param)
                .cloned()
                .unwrap_or_else(|| Param::constant(value.clone()));
            p.value = value;
            Some(Edit::SetParam {
                node,
                param: param.to_owned(),
                value: Some(p),
            })
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lsr_core::registry::ParamKind;
    use lsr_format::mappings::{MidiControl, Source};
    use lsr_io::mapping::MappingRuntime;

    /// What learn gives a parameter kind.
    fn learned_mode(kind: &ParamKind) -> Mode {
        let mut maps = Mappings::default();
        let rt = MappingRuntime::new();
        rt.arm(Target {
            node: NodeId(0),
            param: "p".into(),
            component: None,
        });
        rt.hub().push_midi(
            "d",
            lsr_io::midi::Message::Control {
                channel: 1,
                controller: 1,
                value: 1,
            },
        );
        rt.learn_into(&mut maps, |_| Some(kind.clone()));
        maps.mappings[0].mode
    }

    #[test]
    fn learn_picks_a_mode_for_the_parameter() {
        assert_eq!(learned_mode(&ParamKind::Toggle), Mode::Toggle);
        assert_eq!(learned_mode(&ParamKind::Pulse), Mode::Momentary);
        assert_eq!(
            learned_mode(&ParamKind::Float {
                min: None,
                max: None
            }),
            Mode::Absolute
        );
    }

    #[test]
    fn labels_name_the_node() {
        let t = Target {
            node: NodeId(4),
            param: "colour".into(),
            component: Some(2),
        };
        assert_eq!(target_label(None, &t), "n4.colour[2]");
        assert_eq!(
            Source::Midi {
                control: MidiControl::Cc(7),
                channel: Some(1),
                device: String::new()
            }
            .label(),
            "CC 7 ch1"
        );
    }

    fn add_constant(e: &mut Session, name: &str) -> NodeId {
        let id = e.alloc_id();
        e.edit(
            "add",
            [Edit::AddNode {
                node: lsr_core::graph::Node::new(id, "img.constant", name),
            }],
        )
        .unwrap();
        id
    }

    fn osc_map(maps: &mut Mappings, address: &str, node: NodeId, component: usize) -> u64 {
        maps.add(
            Source::Osc {
                address: address.into(),
                arg: 0,
            },
            Target {
                node,
                param: "colour".into(),
                component: Some(component),
            },
            [0.0, 1.0],
        )
    }

    /// One show frame with `maps`, as the app's frame gives them to it.
    fn apply(c: &mut Control, e: &mut Session, maps: &Mappings) {
        c.sync(e, maps, "", false, true);
        e.cook_frame_with(None, &[], 0.0).unwrap();
    }

    /// Gives the show `maps`; its next frame has them.
    pub(crate) fn sync(c: &mut Control, e: &mut Session, maps: &Mappings) {
        c.sync(e, maps, "", false, true);
    }

    /// `x` arrives on `address`: the show's next frame has it, if a frame
    /// since [`sync`] has taken the mappings in.
    pub(crate) fn push(c: &Control, address: &str, x: f64) {
        c.hub.push_osc(address, &[x]);
    }

    /// Show frames around `x` arriving on `address`.
    pub(crate) fn osc(c: &mut Control, e: &mut Session, maps: &Mappings, address: &str, x: f64) {
        // The hub matches against the mappings the last update synced.
        apply(c, e, maps);
        c.hub.push_osc(address, &[x]);
        apply(c, e, maps);
    }

    fn colour(e: &Session, id: NodeId) -> serde_json::Value {
        e.network()
            .param_value(e.registry(), id, "colour")
            .unwrap()
            .clone()
    }

    /// Saving stores what the mapping wrote, only in the component it
    /// drives (not a timeline's or OSCQuery's live value), and only once
    /// the files were written.
    #[test]
    fn saving_stores_only_what_mappings_wrote() {
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let id = add_constant(&mut e, "constant1");
        let stored = colour(&e, id);
        let s = stored.as_array().unwrap().clone();
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.name = "Mapped".into();
        osc_map(&mut state.meta.mappings, "/red", id, 0);
        let maps = state.meta.mappings.clone();
        let mut c = Control::new(false);
        osc(&mut c, &mut e, &maps, "/red", 0.5);
        assert_eq!(
            e.live_values().get(id, "colour"),
            Some(&json!([0.5, s[1], s[2], s[3]]))
        );
        // Another writer (the timeline, OSCQuery) moves component 1.
        e.set_live(id, "colour", Some(&json!([0.5, 0.9, s[2], s[3]])));

        // A save that fails edits nothing.
        let blocker = std::env::temp_dir().join(format!("lsr-app-blocker-{}", std::process::id()));
        std::fs::write(&blocker, "file").unwrap();
        let before = e.network().clone();
        let store = stored_values(&e);
        assert_eq!(store.len(), 1, "one parameter to store");
        state.save_to(&mut e, &blocker.join("x.lasair"), store);
        assert_eq!(state.message.as_ref().map(|m| m.1), Some(true));
        assert_eq!(e.network(), &before, "no stored-value edit");
        std::fs::remove_file(&blocker).ok();

        let dir =
            std::env::temp_dir().join(format!("lsr-app-mapped-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stored_values(&e);
        state.save_to(&mut e, &dir, store);
        assert_eq!(
            state.message.as_ref().map(|m| m.1),
            Some(false),
            "{:?}",
            state.message
        );
        assert!(!state.dirty(&e));
        let want = json!([0.5, s[1], s[2], s[3]]);
        assert_eq!(colour(&e, id), want, "the patch has it");
        let project = lsr_format::load(&dir).unwrap();
        assert_eq!(project.mappings, state.meta.mappings);
        let node = project.main().unwrap().node(id).unwrap();
        assert_eq!(node.params["colour"].value, want, "the file has it");
        assert!(
            e.live_values().get(id, "colour").is_some(),
            "still live after saving"
        );
        // Stored: nothing more to store.
        assert!(stored_values(&e).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A control mapped to a Pack's promoted parameter moves the
    /// parameters inside that take its value (a number, and one component
    /// of a colour); Save stores what it wrote on the instance; and the
    /// mapping drives again once the instance, deleted, is brought back.
    #[test]
    fn a_control_moves_a_promoted_parameter() {
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        crate::session::tests::with_example(&mut e, "pack-vignette.lasair");
        let v = e.network().node_by_name("vignette1").unwrap().id;
        let inside = |local: u64| lsr_core::pack::cooked_id(&[v], NodeId(local));
        let (falloff, darken) = (inside(0), inside(2));
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.name = "Mapped Pack".into();
        for (address, param, component) in
            [("/amount", "amount", None), ("/blue", "colour", Some(2))]
        {
            state.meta.mappings.add(
                Source::Osc {
                    address: address.into(),
                    arg: 0,
                },
                Target {
                    node: v,
                    param: param.into(),
                    component,
                },
                [0.0, 1.0],
            );
        }
        let maps = state.meta.mappings.clone();
        let mut c = Control::new(false);
        osc(&mut c, &mut e, &maps, "/amount", 0.25);
        osc(&mut c, &mut e, &maps, "/blue", 0.75);
        assert_eq!(e.live_values().get(darken, "opacity"), Some(&json!(0.25)));
        assert_eq!(e.live_value(v, "amount"), Some(&json!(0.25)));
        assert_eq!(e.param_number(v, "amount", true), Some(0.25));
        // The other components stay as the instance has them.
        assert_eq!(
            e.live_values().get(falloff, "colour_b"),
            Some(&json!([0.0, 0.05, 0.75, 1.0]))
        );
        assert!(c.targets().all(|t| t.node == v), "as written, for the UI");

        // Save stores both on the instance, where the document has them.
        let store = stored_values(&e);
        assert_eq!(store.len(), 2, "{store:?}");
        assert!(
            store
                .iter()
                .all(|edit| matches!(edit, Edit::SetParam { node, .. } if *node == v))
        );
        let dir =
            std::env::temp_dir().join(format!("lsr-app-mapped-pack-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        state.save_to(&mut e, &dir, store);
        assert_eq!(
            state.message.as_ref().map(|m| m.1),
            Some(false),
            "{:?}",
            state.message
        );
        let stored = |e: &Session, param: &str| {
            e.network()
                .param_value(e.registry(), v, param)
                .cloned()
                .unwrap()
        };
        assert_eq!(stored(&e, "amount"), json!(0.25));
        assert_eq!(stored(&e, "colour"), json!([0.0, 0.05, 0.75, 1.0]));
        let project = lsr_format::load(&dir).unwrap();
        let node = project.main().unwrap().node(v).unwrap();
        assert_eq!(node.params["amount"].value, json!(0.25), "the file has it");
        assert!(stored_values(&e).is_empty(), "nothing more to store");
        std::fs::remove_dir_all(&dir).ok();

        // The show is given the mappings again when what they drive
        // changes: given while the instance is gone they drive nothing,
        // and once it is back they drive it.
        e.edit("Delete", [Edit::RemoveNode { id: v }]).unwrap();
        let mut c = Control::new(false);
        osc(&mut c, &mut e, &maps, "/amount", 0.5);
        assert_eq!(e.live_values().get(darken, "opacity"), None);
        assert!(e.undo().unwrap());
        osc(&mut c, &mut e, &maps, "/amount", 0.6);
        assert_eq!(e.live_values().get(darken, "opacity"), Some(&json!(0.6)));
        assert_eq!(e.live_value(v, "amount"), Some(&json!(0.6)));
        // What the show reports is read by the mappings it had: still the
        // instance's, although the document has changed since.
        e.edit("Delete", [Edit::RemoveNode { id: v }]).unwrap();
        let written = e.control_written();
        assert!(!written.is_empty());
        assert!(written.iter().all(|(t, _)| t.node == v), "{written:?}");
    }

    /// The whole way round: a learn armed here is collected here as a
    /// mapping in the document (one undo step), the show is given the
    /// mappings, and the control then moves the parameter there.
    #[test]
    fn a_learned_control_reaches_the_show() {
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let id = add_constant(&mut e, "constant1");
        let mut maps = Mappings::default();
        let mut history = MetaHistory::default();
        let ctx = egui::Context::default();
        let mut c = Control::new(false);
        let frame = |c: &mut Control, e: &mut Session, maps: &mut Mappings, h: &mut MetaHistory| {
            c.frame(&ctx, e, maps, "Show", 1, h, true);
            e.cook_frame_with(None, &[], 0.0).unwrap();
        };
        frame(&mut c, &mut e, &mut maps, &mut history);
        c.hub.arm(Target {
            node: id,
            param: "colour".into(),
            component: Some(2),
        });
        c.hub.push_osc("/blue", &[0.25]);
        frame(&mut c, &mut e, &mut maps, &mut history);
        assert_eq!(maps.mappings.len(), 1, "learned into the document");
        assert!(c.open, "the window opens on it");
        assert_eq!(c.targets().count(), 1, "the show has it");
        assert_eq!(c.armed(), None);

        c.hub.push_osc("/blue", &[0.75]);
        frame(&mut c, &mut e, &mut maps, &mut history);
        let live = e.live_values().get(id, "colour").expect("mapped, live");
        assert_eq!(live[2], json!(0.75));
        assert_eq!(e.control_report().written.len(), 1);
    }

    /// Another project opened: the old one's mapped values are cleared
    /// and forgotten, so they neither play on nor get stored in nodes that
    /// share an ID.
    #[test]
    fn another_project_starts_without_the_old_live_values() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let id = add_constant(&mut e, "constant1");
        let mut maps = Mappings::default();
        osc_map(&mut maps, "/red", id, 0);
        let mut c = Control::new(false);
        osc(&mut c, &mut e, &maps, "/red", 0.5);
        assert!(e.live_values().get(id, "colour").is_some());
        assert_eq!(stored_values(&e).len(), 1);

        c.sync(&mut e, &maps, "", true, true);
        e.cook_frame_with(None, &[], 0.0).unwrap();
        assert_eq!(e.live_values().get(id, "colour"), None);
        assert!(stored_values(&e).is_empty());
    }

    /// A deleted or retargeted mapping releases its parameter (or it
    /// would stay frozen), unless another mapping still drives it or
    /// another writer has set it since.
    #[test]
    fn removing_a_mapping_releases_its_parameter() {
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let a = add_constant(&mut e, "constant1");
        let b = add_constant(&mut e, "constant2");
        let mut maps = Mappings::default();
        let red = osc_map(&mut maps, "/red", a, 0);
        let green = osc_map(&mut maps, "/green", a, 1);
        let mut c = Control::new(false);
        osc(&mut c, &mut e, &maps, "/red", 0.5);
        osc(&mut c, &mut e, &maps, "/green", 0.25);
        assert!(e.live_values().get(a, "colour").is_some());

        maps.remove(green);
        apply(&mut c, &mut e, &maps);
        assert!(
            e.live_values().get(a, "colour").is_some(),
            "another mapping still drives it"
        );

        // Retargeted to another node: the first one is released.
        maps.mappings[0].target.node = b;
        apply(&mut c, &mut e, &maps);
        assert_eq!(e.live_values().get(a, "colour"), None, "retargeted");
        osc(&mut c, &mut e, &maps, "/red", 0.75);
        assert!(e.live_values().get(b, "colour").is_some());

        // Another writer set it since: deleting the mapping leaves that.
        let theirs = json!([0.1, 0.2, 0.3, 1.0]);
        e.set_live(b, "colour", Some(&theirs));
        maps.remove(red);
        apply(&mut c, &mut e, &maps);
        assert_eq!(e.live_values().get(b, "colour"), Some(&theirs));

        // Deleted with its value still live: released.
        let blue = osc_map(&mut maps, "/blue", a, 2);
        osc(&mut c, &mut e, &maps, "/blue", 1.0);
        assert!(e.live_values().get(a, "colour").is_some());
        maps.remove(blue);
        apply(&mut c, &mut e, &maps);
        assert_eq!(e.live_values().get(a, "colour"), None, "deleted");
    }

    /// Learn takes a note or a CC for the buttons beside the pads, only
    /// from the pads' device and channel; the pads themselves take notes.
    #[test]
    fn pad_buttons_learn_notes_and_ccs() {
        use lsr_io::midi::Message;
        let hub = ControlHub::default();
        let mut grid = Some(PadGrid {
            device: "pads".into(),
            channel: Some(1),
            ..PadGrid::default()
        });
        hub.set_pads(Some(("pads", Some(1))));
        let press = |device: &str, channel: u8, controller: u8| {
            for value in [127, 0] {
                hub.push_midi(
                    device,
                    Message::Control {
                        channel,
                        controller,
                        value,
                    },
                );
            }
        };
        let mut learn = |learn, arm, controller| {
            hub.arm_pad(arm);
            press("keys", 1, 1);
            press("Pads", 2, 2);
            press("Pads", 1, controller);
            hub.take_pad_learned()
                .map(|heard| learn_pad(&mut grid, learn, heard))
        };
        let up = PadLearn::Button(PadField::PageUp);
        assert_eq!(learn(up, PadArm::Button, 104), Some(true));
        assert_eq!(learn(up, PadArm::Button, 105), Some(true), "replaced");
        let columns = PadLearn::Button(PadField::Columns);
        for (controller, changed) in [(20, true), (21, true), (20, false)] {
            assert_eq!(learn(columns, PadArm::Button, controller), Some(changed));
        }
        assert_eq!(learn(PadLearn::First, PadArm::Pad, 30), None, "no CC pads");
        hub.push_midi(
            "keys",
            Message::NoteOn {
                channel: 3,
                note: 40,
                velocity: 1,
            },
        );
        let heard = hub.take_pad_learned().unwrap();
        assert!(learn_pad(&mut grid, PadLearn::First, heard));
        let g = grid.unwrap();
        assert_eq!(g.page_up, Some(PadButton::Cc(105)));
        assert_eq!(g.column_notes, [PadButton::Cc(20), PadButton::Cc(21)]);
        assert_eq!(
            (g.device.as_str(), g.channel, g.first),
            ("keys", Some(3), 40)
        );
    }
}
