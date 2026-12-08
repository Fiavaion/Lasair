//! A Panel drawn (FR-P6, PRD A99): the widgets wired into a `cmp.panel`
//! as controls, in the Viewer while the Panel is viewed and alone on the
//! screen in perform mode. The model is read from the document
//! (`lsr_ops_cmp::panel`); what a widget shows is what its node read at
//! the show's last cook, so a widget follows a mapped controller or a
//! timeline track as well as the pointer.
//!
//! Moving a widget is not an edit: it sets the live value of the widget's
//! `value` in the show (`panel_run.rs`). Save stores what the Panel set
//! ([`PanelView::stored_values`]), as it stores mapped values and what the
//! Stage plays (A80). A real edit of a widget's stored value (the
//! Parameters panel, undo or redo, the agent, a cue) takes the widget
//! back, so the edit shows.

use egui::{Key, Sense, Ui, vec2};
use lsr_core::graph::{Edit, NodeId, Param};
use lsr_ops_cmp::panel::{Item, Kind, Layout, Panel};
use lsr_ops_cmp::widgets::{self, VALUE, list_index, slider_value};
use serde_json::{Value, json};

use crate::panel_run::PanelCommand;
use crate::session::Session;

/// A widget whose live value a Panel set, as the document knows it.
#[derive(Debug)]
struct Held {
    widget: NodeId,
    /// The stored `value` when the Panel first set it, or as Save left it.
    base: Option<Param>,
    /// Let go after a real edit; it stays here until the show's report
    /// has dropped it.
    let_go: bool,
}

/// The momentary Button that is on.
#[derive(Debug)]
struct Pressed {
    /// Where it is drawn: one widget may be wired into two Panels.
    at: egui::Id,
    widget: NodeId,
    /// Drawn since the last [`PanelView::frame`].
    seen: bool,
}

/// The Field being typed into.
#[derive(Debug)]
struct Draft {
    at: egui::Id,
    text: String,
    /// Drawn since the last [`PanelView::frame`].
    seen: bool,
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct PanelView {
    /// The session's project ([`Session::generation`]) the rest is about.
    generation: u64,
    /// The Panel drawn last and the document revision it was read at.
    model: Option<(u64, NodeId, Option<Panel>)>,
    held: Vec<Held>,
    /// The document revision edits were last looked for at.
    revision: u64,
    /// The newest undo step seen: one newer was committed since.
    newest_step: u64,
    /// The undo and the redo step at the last frame: which step moved
    /// since says whether it was Save's.
    steps: (Option<u64>, Option<u64>),
    /// The undo step the last save stored live values in.
    store_step: Option<u64>,
    pressed: Option<Pressed>,
    draft: Option<Draft>,
}

/// The edits a save applies to store live state: mapped values, what the
/// Stage plays, then what the Panels' widgets are set to. A widget a Panel
/// holds is stored as the Panel set it: a mapping that wrote it earlier
/// reports what it wrote then, not what the widget is at now.
pub fn stored_values(
    stage: &crate::stage::StagePanel,
    panel: &PanelView,
    engine: &Session,
) -> Vec<Edit> {
    let mut store = crate::stage::stored_values(stage, engine);
    store.retain(|edit| match edit {
        Edit::SetParam { node, param, .. } => {
            param != VALUE || !panel.holding(engine).any(|w| w == *node)
        }
        _ => true,
    });
    store.extend(panel.stored_values(engine));
    store
}

/// Whether `node` is a Panel of the project's own network.
pub fn is_panel(engine: &Session, node: NodeId) -> bool {
    engine
        .network()
        .node(node)
        .is_some_and(|n| n.type_id == lsr_ops_cmp::panel::TYPE_ID)
}

/// What perform mode's keys ask for in this frame, `on` being whether it
/// is on: `Some(true)` to enter it, `Some(false)` to leave. The app asks
/// before it draws the Panel. The shortcut switches it. Esc leaves it,
/// unless a Field is being typed into: then Esc leaves the Field (egui has
/// taken the focus from it by now, so the view is asked, not the focus).
/// A kiosk has no editor to go back to, so neither key does anything there.
pub fn perform_keys(ui: &Ui, view: &PanelView, on: bool, kiosk: bool) -> Option<bool> {
    let mut to = None;
    if ui.input_mut(|i| i.consume_shortcut(&crate::help::PERFORM)) && !kiosk {
        to = Some(!on);
    }
    if to.unwrap_or(on)
        && !kiosk
        && !view.typing()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
    {
        to = Some(false);
    }
    to
}

/// What `widget` is set to, as a number (a part of it for an XY Pad).
fn number(engine: &Session, widget: NodeId, part: Option<usize>) -> f64 {
    let of = |v: &Value| v.as_f64().or_else(|| v.as_bool().map(f64::from));
    let read = match (engine.panel_pending(widget), part) {
        (Some(v), None) => of(v),
        (Some(v), Some(i)) => v.get(i).and_then(of),
        (None, None) => engine.param_number(widget, VALUE, true),
        (None, Some(i)) => engine.param_component(widget, VALUE, i, true),
    };
    read.unwrap_or(0.0)
}

/// What a Field holds.
fn text(engine: &Session, widget: NodeId) -> String {
    engine
        .panel_pending(widget)
        .or_else(|| engine.live_value(widget, VALUE))
        .or_else(|| {
            engine
                .network()
                .param_value(engine.registry(), widget, VALUE)
        })
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

impl PanelView {
    /// Tells the view which undo step the last save stored live values in
    /// (call it after every save).
    pub fn saved_in(&mut self, store_step: Option<u64>) {
        self.store_step = store_step;
    }

    /// Whether a Field is being typed into: Esc then leaves the Field, not
    /// perform mode.
    pub fn typing(&self) -> bool {
        self.draft.is_some()
    }

    /// The view's part of a frame, a Panel shown or not: lets go of
    /// widgets a real edit has taken back, takes in what the show holds,
    /// and ends a held Button and a Field's typing when they are no longer
    /// drawn. Allocates nothing while the document does not change and no
    /// widget is moved.
    pub fn frame(&mut self, engine: &mut Session) {
        let history = engine.history();
        let steps = (history.undo_stamp(), history.redo_stamp());
        if self.generation != engine.generation() {
            *self = Self {
                generation: engine.generation(),
                steps,
                ..Self::default()
            };
        }
        if let Some(pressed) = &mut self.pressed
            && !std::mem::take(&mut pressed.seen)
        {
            let widget = pressed.widget;
            self.pressed = None;
            engine.panel(PanelCommand::Set {
                widget,
                value: json!(false),
            });
        }
        if let Some(draft) = &mut self.draft
            && !std::mem::take(&mut draft.seen)
        {
            // Typed into a Field that is gone from the screen: not set.
            self.draft = None;
        }
        let revision = engine.revision();
        if revision != self.revision {
            self.revision = revision;
            self.release_edited(engine);
        }
        self.follow_show(engine);
        self.steps = steps;
    }

    /// After the document changed: the Panel lets go of a widget whose
    /// `value` was really edited since it set it. A real edit is one that
    /// changed the stored parameter, or a newly committed step that set
    /// it, even to the value it had. Save storing the widget's value, and
    /// undoing or redoing that step, is not one. As the Stage does for a
    /// launch (`StagePanel::release_edited`).
    fn release_edited(&mut self, engine: &mut Session) {
        let history = engine.history();
        let (undo, redo) = (history.undo_stamp(), history.redo_stamp());
        let by_save = self.store_step.is_some()
            && crate::stage::moved_step(self.steps, (undo, redo)) == self.store_step;
        let committed = undo.is_some_and(|step| step > self.newest_step);
        if let Some(step) = undo {
            self.newest_step = self.newest_step.max(step);
        }
        self.held.retain_mut(|h| {
            let Some(node) = engine.network().node(h.widget) else {
                return false;
            };
            if h.let_go {
                return true;
            }
            let now = node.params.get(VALUE);
            let changed = now != h.base.as_ref();
            if by_save {
                if changed {
                    h.base = now.cloned();
                }
                return true;
            }
            if !changed && !(committed && engine.history().undo_step_sets(h.widget, VALUE)) {
                return true;
            }
            engine.panel(PanelCommand::LetGo { widget: h.widget });
            h.let_go = true;
            true
        });
    }

    /// Takes in the widgets the show holds, from a report that has
    /// everything asked for. A widget new here starts from the document as
    /// it is now.
    fn follow_show(&mut self, engine: &Session) {
        if !engine.panel_settled() {
            return;
        }
        let held = &engine.panel_report().held;
        if held.len() == self.held.len()
            && held
                .iter()
                .zip(&self.held)
                .all(|(a, b)| *a == b.widget && !b.let_go)
        {
            return;
        }
        self.held.retain(|h| held.contains(&h.widget));
        for widget in held {
            match self.held.iter_mut().find(|h| h.widget == *widget) {
                // Set again after it was let go.
                Some(h) => h.let_go = false,
                None => self.held.push(Held {
                    widget: *widget,
                    base: engine
                        .network()
                        .node(*widget)
                        .and_then(|n| n.params.get(VALUE))
                        .cloned(),
                    let_go: false,
                }),
            }
        }
        // In the report's order, so that the steady case above holds.
        self.held.sort_by_key(|h| {
            held.iter()
                .position(|w| *w == h.widget)
                .unwrap_or(usize::MAX)
        });
        if let Some(step) = engine.history().undo_stamp() {
            self.newest_step = self.newest_step.max(step);
        }
    }

    /// The widgets a Panel holds now: their live value is the one a Panel
    /// set, and no real edit has taken them back.
    fn holding<'a>(&'a self, engine: &'a Session) -> impl Iterator<Item = NodeId> + 'a {
        engine
            .panel_report()
            .held
            .iter()
            .copied()
            .filter(|w| !self.held.iter().any(|h| h.widget == *w && h.let_go))
    }

    /// Edits storing what each widget a Panel holds is set to as its
    /// `value`, for saving; a momentary Button is stored off, held or not,
    /// so a project does not reopen with it on. A binding or an expression
    /// stays.
    pub fn stored_values(&self, engine: &Session) -> Vec<Edit> {
        let (net, reg) = (engine.network(), engine.registry());
        let off = json!(false);
        self.holding(engine)
            .filter_map(|widget| {
                let node = net.node(widget)?;
                let momentary = node.type_id == widgets::BUTTON
                    && net.param_value(reg, widget, "mode").and_then(Value::as_str)
                        != Some("toggle");
                let value = if momentary {
                    &off
                } else {
                    engine.live_values().get(widget, VALUE)?
                };
                if net.param_value(reg, widget, VALUE) == Some(value) {
                    return None;
                }
                let mut stored = node
                    .params
                    .get(VALUE)
                    .cloned()
                    .unwrap_or_else(|| Param::constant(value.clone()));
                stored.value = value.clone();
                Some(Edit::SetParam {
                    node: widget,
                    param: VALUE.into(),
                    value: Some(stored),
                })
            })
            .collect()
    }

    /// Draws the Panel `panel`; `big` for perform mode, where the widgets
    /// are larger.
    pub fn ui(&mut self, ui: &mut Ui, engine: &mut Session, panel: NodeId, big: bool) {
        let revision = engine.revision();
        let model = match self.model.take() {
            Some(m) if m.0 == revision && m.1 == panel => m,
            _ => (
                revision,
                panel,
                Panel::read(engine.network(), engine.registry(), panel),
            ),
        };
        match &model.2 {
            Some(read) => {
                egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                    if big {
                        let style = ui.style_mut();
                        style.override_text_style = Some(egui::TextStyle::Heading);
                        style.spacing.interact_size.y = 40.0;
                        style.spacing.slider_width = 320.0;
                        style.spacing.button_padding = vec2(18.0, 10.0);
                        style.spacing.item_spacing = vec2(18.0, 12.0);
                    }
                    self.panel(ui, engine, read, big);
                });
            }
            None => {
                ui.weak("This node is not a Panel.");
            }
        }
        self.model = Some(model);
    }

    fn panel(&mut self, ui: &mut Ui, engine: &mut Session, panel: &Panel, big: bool) {
        if !panel.title.is_empty() {
            // In perform mode every text is heading-sized: the title more.
            let title = egui::RichText::new(&panel.title).strong();
            ui.label(if big {
                title.size(30.0)
            } else {
                title.heading()
            });
        }
        if panel.items.is_empty() {
            ui.weak("Nothing is wired into this Panel.");
            return;
        }
        // Each thing by its place: a widget wired into two inputs is drawn
        // twice, each with an identity of its own.
        let mut place = |view: &mut Self, ui: &mut Ui, i: usize, item: &Item| {
            ui.push_id((panel.node, i), |ui| view.item(ui, engine, item, big));
        };
        match panel.layout {
            Layout::Column => {
                for (i, item) in panel.items.iter().enumerate() {
                    place(self, ui, i, item);
                }
            }
            Layout::Row => {
                ui.horizontal_top(|ui| {
                    for (i, item) in panel.items.iter().enumerate() {
                        ui.vertical(|ui| place(self, ui, i, item));
                    }
                });
            }
            Layout::Grid(columns) => {
                egui::Grid::new(("panel", panel.node))
                    .num_columns(columns)
                    .show(ui, |ui| {
                        for (i, item) in panel.items.iter().enumerate() {
                            ui.vertical(|ui| place(self, ui, i, item));
                            if (i + 1) % columns == 0 {
                                ui.end_row();
                            }
                        }
                    });
            }
        }
    }

    fn item(&mut self, ui: &mut Ui, engine: &mut Session, item: &Item, big: bool) {
        let scale = if big { 1.5 } else { 1.0 };
        let node = item.node;
        // This place in the Panel (`Self::panel` gives each its own).
        let at = ui.scope_id();
        if item.driven && self.pressed.as_ref().is_some_and(|p| p.at == at) {
            // Held when its Value began to follow a channel: the channel
            // has it from now.
            self.pressed = None;
            engine.panel(PanelCommand::LetGo { widget: node });
        }
        let mut set = None;
        let inner = ui.add_enabled_ui(!item.driven, |ui| match &item.kind {
            Kind::Button { toggle } => {
                let on = number(engine, node, None) > 0.5;
                let r = ui.add(
                    egui::Button::new(&item.label)
                        .selected(on)
                        .min_size(vec2(96.0, 32.0) * scale),
                );
                if *toggle {
                    if r.clicked() {
                        set = Some(json!(!on));
                    }
                    return;
                }
                let down = r.is_pointer_button_down_on();
                match &mut self.pressed {
                    Some(pressed) if pressed.at == at => {
                        pressed.seen = true;
                        // Up again: off, but not before the show has
                        // cooked it on, or a short press would be lost.
                        let cooked = engine.panel_pending(node).is_none() || engine.show_stopped();
                        if !down && cooked {
                            self.pressed = None;
                            set = Some(json!(false));
                        }
                    }
                    // Held by the pointer, or pressed with the keyboard.
                    None if down || r.clicked() => {
                        self.pressed = Some(Pressed {
                            at,
                            widget: node,
                            seen: true,
                        });
                        set = Some(json!(true));
                    }
                    _ => {}
                }
            }
            Kind::Slider { min, max, step } => {
                let label = ui.label(&item.label);
                let (lo, hi) = (min.min(*max), min.max(*max));
                let mut v = slider_value(number(engine, node, None), lo, hi);
                let mut slider =
                    egui::Slider::new(&mut v, lo..=hi).clamping(egui::SliderClamping::Always);
                if *step > 0.0 {
                    slider = slider.step_by(*step);
                }
                if ui.add(slider).labelled_by(label.id).changed() {
                    set = Some(json!(v));
                }
            }
            Kind::Xy => {
                let label = ui.label(&item.label);
                let value = [
                    number(engine, node, Some(0)).clamp(0.0, 1.0),
                    number(engine, node, Some(1)).clamp(0.0, 1.0),
                ];
                if let Some(to) = xy_pad(ui, &item.label, label.id, value, 160.0 * scale) {
                    set = Some(json!(to));
                }
            }
            Kind::Field => {
                let label = ui.label(&item.label);
                let current = text(engine, node);
                let typed = self.draft.as_ref().filter(|d| d.at == at);
                let mine = typed.is_some();
                let mut draft = typed.map_or_else(|| current.clone(), |d| d.text.clone());
                let r = ui
                    .add(egui::TextEdit::singleline(&mut draft).desired_width(240.0 * scale))
                    .labelled_by(label.id);
                if r.has_focus() {
                    self.draft = Some(Draft {
                        at,
                        text: draft,
                        seen: true,
                    });
                } else if mine {
                    // Enter or a click elsewhere sets it; Esc does not.
                    self.draft = None;
                    let cancelled = ui.input(|i| i.key_pressed(Key::Escape));
                    if !cancelled && draft != current {
                        set = Some(json!(draft));
                    }
                }
            }
            Kind::List { items } => {
                ui.label(&item.label);
                let chosen = list_index(number(engine, node, None).round() as i64, items.len());
                ui.group(|ui| {
                    for (i, name) in items.iter().enumerate() {
                        if ui.selectable_label(i == chosen, name).clicked() && i != chosen {
                            set = Some(json!(i));
                        }
                    }
                });
            }
            Kind::Panel(inner) => {
                ui.group(|ui| self.panel(ui, engine, inner, big));
            }
            Kind::Readout => {
                ui.label(&item.label);
                match engine.channels(node).filter(|ch| !ch.is_empty()) {
                    Some(ch) => {
                        for c in 0..ch.len() {
                            ui.monospace(format!("{} {:.3}", ch.name(c), ch.last(c)));
                        }
                    }
                    None => {
                        ui.weak("no channels");
                    }
                }
            }
        });
        if item.driven {
            inner
                .response
                .on_disabled_hover_text("Follows a channel or an expression.");
        }
        if let Some(value) = set {
            engine.panel(PanelCommand::Set {
                widget: node,
                value,
            });
        }
    }
}

/// An XY Pad at `at` (each part 0 to 1, y upwards): where the pointer or
/// the arrow keys moved it to, if they did.
fn xy_pad(
    ui: &mut Ui,
    label: &str,
    labelled_by: egui::Id,
    at: [f64; 2],
    side: f32,
) -> Option<[f64; 2]> {
    let (rect, r) = ui.allocate_exact_size(vec2(side, side), Sense::click_and_drag());
    let r = r.labelled_by(labelled_by);
    let enabled = ui.is_enabled();
    r.widget_info(|| {
        let says = format!("{label}: x {:.2}, y {:.2}", at[0], at[1]);
        egui::WidgetInfo::labeled(egui::Role::Slider, enabled, says)
    });
    let mut to = None;
    if let Some(p) = r.interact_pointer_pos() {
        let x = f64::from(((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0));
        let y = f64::from(1.0 - ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0));
        to = Some([x, y]);
    } else if r.has_focus() {
        // The arrow keys move the pad, not the focus.
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                r.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
        let (dx, dy) = ui.input(|i| {
            let key = |k: Key| f64::from(u8::from(i.key_pressed(k)));
            (
                key(Key::ArrowRight) - key(Key::ArrowLeft),
                key(Key::ArrowUp) - key(Key::ArrowDown),
            )
        });
        if dx != 0.0 || dy != 0.0 {
            to = Some([
                (at[0] + dx * 0.02).clamp(0.0, 1.0),
                (at[1] + dy * 0.02).clamp(0.0, 1.0),
            ]);
        }
    }
    if r.clicked() {
        r.request_focus();
    }
    let shown = to.unwrap_or(at);
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact(&r);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
        painter.rect_stroke(rect, 4.0, visuals.bg_stroke, egui::StrokeKind::Inside);
        let dot = egui::pos2(
            rect.left() + shown[0] as f32 * rect.width(),
            rect.bottom() - shown[1] as f32 * rect.height(),
        );
        let line = egui::Stroke::new(1.0, visuals.fg_stroke.color.gamma_multiply(0.4));
        painter.line_segment(
            [
                egui::pos2(rect.left(), dot.y),
                egui::pos2(rect.right(), dot.y),
            ],
            line,
        );
        painter.line_segment(
            [
                egui::pos2(dot.x, rect.top()),
                egui::pos2(dot.x, rect.bottom()),
            ],
            line,
        );
        painter.circle_filled(dot, side / 26.0, visuals.fg_stroke.color);
    }
    to.filter(|to| *to != at)
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, Rect};
    use lsr_ops_cmp::panel::input_name;
    use lsr_ops_cmp::widgets;

    use super::*;
    use crate::panel_run::{PanelReport, PanelRun};
    use crate::stage::tests::{count, node, wire};

    /// A Panel with a momentary Button, a Slider from 0 to 10, an XY Pad,
    /// a Field and a List, in that order.
    fn panel(e: &mut Session) -> (NodeId, [NodeId; 5]) {
        let panel = node(e, "cmp.panel", "panel1", &[]);
        let widgets = [
            node(e, widgets::BUTTON, "button1", &[]),
            node(e, widgets::SLIDER, "slider1", &[("max", json!(10.0))]),
            node(e, widgets::XY, "xy1", &[]),
            node(e, widgets::FIELD, "field1", &[]),
            node(e, widgets::LIST, "list1", &[("items", json!("a\nb\nc"))]),
        ];
        for (i, w) in widgets.into_iter().enumerate() {
            wire(e, w, panel, &input_name(i));
        }
        (panel, widgets)
    }

    /// One app frame at `time`: the view's part, then the show's, which
    /// carries out what was asked for and cooks the Panel.
    fn step(view: &mut PanelView, e: &mut Session, panel: NodeId, time: f64) {
        view.frame(e);
        e.cook_frame_with(Some(panel), &[], time).unwrap();
    }

    fn set(e: &mut Session, widget: NodeId, value: Value) {
        e.panel(PanelCommand::Set { widget, value });
    }

    fn stored(e: &Session, widget: NodeId) -> Value {
        e.network()
            .param_value(e.registry(), widget, VALUE)
            .unwrap()
            .clone()
    }

    fn channel(e: &Session, node: NodeId, name: &str) -> Option<f32> {
        e.channels(node).and_then(|c| c.value(name))
    }

    /// A99: moving a widget is no undo step and leaves the project saved;
    /// its channel follows; Save stores it (one step, as for mapped
    /// values), undoing that step leaves the widget where it is, and the
    /// project reopens on it.
    #[test]
    fn a_move_is_live_and_a_saved_project_reopens_on_it() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (panel, [_, slider, pad, field, list]) = self::panel(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        let rev = e.revision();
        let undo = e.history().undo_label().map(str::to_owned);
        let stage = crate::stage::StagePanel::default();
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        set(&mut e, slider, json!(7.5));
        assert_eq!(e.panel_pending(slider), Some(&json!(7.5)), "shown at once");
        set(&mut e, pad, json!([0.25, 1.0]));
        set(&mut e, field, json!("a red moon"));
        set(&mut e, list, json!(2));
        // A node that is no widget is not set.
        set(&mut e, panel, json!(1.0));
        step(&mut view, &mut e, panel, 0.1);
        step(&mut view, &mut e, panel, 0.2);
        assert_eq!(e.panel_pending(slider), None, "the show has it");
        assert_eq!(e.live_value(slider, VALUE), Some(&json!(7.5)));
        assert_eq!(e.live_value(panel, VALUE), None);
        assert_eq!(number(&e, slider, None), 7.5);
        assert_eq!(number(&e, pad, Some(1)), 1.0);
        assert_eq!(text(&e, field), "a red moon");
        // The widgets' channels, and the Panel's, which has them all.
        assert_eq!(channel(&e, slider, "slider"), Some(7.5));
        assert_eq!(channel(&e, panel, "x"), Some(0.25));
        assert_eq!(channel(&e, panel, "list"), Some(2.0));
        assert_eq!(e.revision(), rev, "no edit");
        assert_eq!(
            e.history().undo_label().map(str::to_owned),
            undo,
            "no undo step"
        );
        assert!(!state.dirty(&e), "not unsaved");
        assert_eq!(stored(&e, slider), json!(0.0));
        assert_eq!(view.held.len(), 4);

        let dir = std::env::temp_dir().join(format!("lsr-app-panel-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stored_values(&stage, &view, &e);
        assert_eq!(store.len(), 4, "{store:?}");
        state.save_to(&mut e, &dir, store);
        view.saved_in(state.store_step());
        assert_eq!(
            state.message.as_ref().map(|m| m.1),
            Some(false),
            "{:?}",
            state.message
        );
        step(&mut view, &mut e, panel, 0.3);
        assert_eq!(stored(&e, slider), json!(7.5));
        assert_eq!(stored(&e, field), json!("a red moon"));
        assert_eq!(e.live_value(slider, VALUE), Some(&json!(7.5)), "held still");
        assert!(stored_values(&stage, &view, &e).is_empty(), "nothing more");

        // Undoing Save's own step does not move the widget; redoing it
        // neither.
        assert!(e.undo().unwrap());
        step(&mut view, &mut e, panel, 0.4);
        step(&mut view, &mut e, panel, 0.5);
        assert_eq!(stored(&e, slider), json!(0.0));
        assert_eq!(channel(&e, slider, "slider"), Some(7.5));
        assert!(e.redo().unwrap());
        step(&mut view, &mut e, panel, 0.6);
        assert_eq!(channel(&e, slider, "slider"), Some(7.5));

        // Reopened, the widgets are where they were saved.
        crate::project::open(&mut e, &dir).unwrap();
        e.clear_live();
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        step(&mut view, &mut e, panel, 0.1);
        assert!(view.held.is_empty(), "another project: nothing held");
        assert_eq!(channel(&e, slider, "slider"), Some(7.5));
        assert_eq!(channel(&e, panel, "y"), Some(1.0));
        // The List's text output is the chosen item.
        assert_eq!(
            e.dat(list).map(|d| d.as_text().into_owned()),
            Some("c".to_owned())
        );
        assert_eq!(stored(&e, list), json!(2));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A real edit of a widget's stored value takes the widget back: the
    /// edit shows, also one that sets the value it had; and so does its
    /// undo. Moving the widget again holds it again.
    #[test]
    fn an_edit_of_the_value_takes_the_widget_back() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (panel, [_, slider, ..]) = self::panel(&mut e);
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let edit = |e: &mut Session, v: f64| {
            e.edit(
                "set",
                [Edit::SetParam {
                    node: slider,
                    param: VALUE.into(),
                    value: Some(Param::constant(json!(v))),
                }],
            )
            .unwrap();
        };
        let steps = |view: &mut PanelView, e: &mut Session| {
            for f in 1..4 {
                step(view, e, panel, f64::from(f) / 10.0);
            }
        };
        set(&mut e, slider, json!(7.5));
        steps(&mut view, &mut e);
        assert_eq!(channel(&e, slider, "slider"), Some(7.5));
        edit(&mut e, 2.0);
        steps(&mut view, &mut e);
        assert_eq!(e.live_value(slider, VALUE), None, "let go");
        assert_eq!(channel(&e, slider, "slider"), Some(2.0), "the edit shows");
        assert!(view.held.is_empty());

        // Held again, then an edit that sets the stored value once more.
        set(&mut e, slider, json!(9.0));
        steps(&mut view, &mut e);
        assert_eq!(channel(&e, slider, "slider"), Some(9.0));
        edit(&mut e, 2.0);
        steps(&mut view, &mut e);
        assert_eq!(channel(&e, slider, "slider"), Some(2.0), "the same value");

        // And an undo that changes the stored value.
        edit(&mut e, 3.0);
        steps(&mut view, &mut e);
        set(&mut e, slider, json!(9.0));
        steps(&mut view, &mut e);
        assert!(e.undo().unwrap());
        steps(&mut view, &mut e);
        assert_eq!(channel(&e, slider, "slider"), Some(2.0), "undo shows");

        // A widget that is deleted is forgotten on both sides.
        set(&mut e, slider, json!(9.0));
        steps(&mut view, &mut e);
        assert_eq!(view.held.len(), 1);
        e.edit("delete", [Edit::RemoveNode { id: slider }]).unwrap();
        steps(&mut view, &mut e);
        assert!(view.held.is_empty() && e.panel_report().held.is_empty());
    }

    /// The Panel drawn with egui: every widget is there, a press on the
    /// momentary Button reaches the show and its release too, and a
    /// Button still held when its Panel is no longer drawn is let go.
    #[test]
    fn a_press_in_the_drawn_panel_reaches_the_show() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (panel, [button, ..]) = self::panel(&mut e);
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let ctx = egui::Context::default();
        let screen = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 900.0)));
        let mut at = Pos2::ZERO;
        let mut draw = |view: &mut PanelView, e: &mut Session, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: screen,
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                // The Button is the first thing in the Panel.
                at = ui.cursor().min + egui::vec2(12.0, 12.0);
                view.ui(ui, e, panel, false);
            })
            .textures_delta
            .clear();
            at
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let at = draw(&mut view, &mut e, vec![]);
        let model = view.model.as_ref().and_then(|m| m.2.as_ref()).unwrap();
        assert_eq!(model.items.len(), 5, "every widget is in the model drawn");
        draw(&mut view, &mut e, vec![egui::Event::PointerMoved(at)]);
        draw(&mut view, &mut e, vec![pointer(at, true)]);
        assert_eq!(view.pressed.as_ref().map(|p| p.widget), Some(button));
        step(&mut view, &mut e, panel, 0.1);
        assert_eq!(e.live_value(button, VALUE), Some(&json!(true)), "pressed");
        assert_eq!(channel(&e, button, "button"), Some(1.0));
        draw(&mut view, &mut e, vec![pointer(at, false)]);
        assert!(view.pressed.is_none());
        step(&mut view, &mut e, panel, 0.2);
        assert_eq!(e.live_value(button, VALUE), Some(&json!(false)), "let go");

        // A press shorter than a frame of the show is not lost: the
        // Button goes off only when the show has cooked it on.
        draw(&mut view, &mut e, vec![pointer(at, true)]);
        draw(&mut view, &mut e, vec![pointer(at, false)]);
        assert!(view.pressed.is_some(), "waits for the show");
        step(&mut view, &mut e, panel, 0.25);
        assert_eq!(channel(&e, button, "button"), Some(1.0), "cooked on");
        draw(&mut view, &mut e, vec![]);
        assert!(view.pressed.is_none());
        step(&mut view, &mut e, panel, 0.27);
        assert_eq!(channel(&e, button, "button"), Some(0.0));

        // Held, and then the Panel is not drawn any more.
        draw(&mut view, &mut e, vec![pointer(at, true)]);
        step(&mut view, &mut e, panel, 0.3);
        assert_eq!(channel(&e, button, "button"), Some(1.0));
        step(&mut view, &mut e, panel, 0.4);
        step(&mut view, &mut e, panel, 0.5);
        assert!(view.pressed.is_none());
        assert_eq!(channel(&e, button, "button"), Some(0.0), "not left on");
    }

    /// One widget wired into two inputs is drawn twice; a press on one of
    /// the two is one press, and the other does not end it.
    #[test]
    fn a_widget_wired_in_twice_is_two_controls_of_one_value() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let panel = node(&mut e, "cmp.panel", "panel1", &[]);
        let button = node(&mut e, widgets::BUTTON, "button1", &[]);
        wire(&mut e, button, panel, &input_name(0));
        wire(&mut e, button, panel, &input_name(1));
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let ctx = egui::Context::default();
        let screen = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 900.0)));
        let draw = |view: &mut PanelView, e: &mut Session, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: screen,
                events,
                ..Default::default()
            };
            let mut at = Pos2::ZERO;
            ctx.run_ui(input, |ui| {
                at = ui.cursor().min + egui::vec2(12.0, 12.0);
                view.ui(ui, e, panel, false);
            })
            .textures_delta
            .clear();
            at
        };
        let at = draw(&mut view, &mut e, vec![]);
        draw(&mut view, &mut e, vec![egui::Event::PointerMoved(at)]);
        let down = egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        draw(&mut view, &mut e, vec![down]);
        step(&mut view, &mut e, panel, 0.1);
        // Held over several frames: the second copy, which is not under
        // the pointer, leaves it on.
        for f in 0..3 {
            draw(&mut view, &mut e, vec![]);
            step(&mut view, &mut e, panel, 0.2 + f64::from(f) / 10.0);
        }
        assert!(view.pressed.is_some());
        assert_eq!(channel(&e, button, "button"), Some(1.0));
    }

    /// Typing into a Field sets nothing until Enter; Esc leaves the Field
    /// as it was, and the view says that it is being typed into, which is
    /// what keeps Esc from leaving perform mode.
    #[test]
    fn a_field_is_set_on_enter_and_left_alone_on_escape() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let panel = node(&mut e, "cmp.panel", "panel1", &[]);
        let field = node(&mut e, widgets::FIELD, "field1", &[]);
        wire(&mut e, field, panel, &input_name(0));
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let ctx = egui::Context::default();
        let screen = Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 900.0)));
        let draw = |view: &mut PanelView, e: &mut Session, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: screen,
                events,
                ..Default::default()
            };
            let mut at = Pos2::ZERO;
            ctx.run_ui(input, |ui| {
                // Under the Field's label.
                at = ui.cursor().min + egui::vec2(20.0, 30.0);
                view.ui(ui, e, panel, false);
            })
            .textures_delta
            .clear();
            at
        };
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let at = draw(&mut view, &mut e, vec![]);
        let focus = |view: &mut PanelView, e: &mut Session| {
            draw(view, e, vec![egui::Event::PointerMoved(at)]);
            draw(view, e, vec![click(at, true)]);
            draw(view, e, vec![click(at, false)]);
            draw(view, e, vec![]);
        };
        focus(&mut view, &mut e);
        assert!(view.typing(), "the click put the caret in the Field");
        draw(
            &mut view,
            &mut e,
            vec![egui::Event::Text("a red moon".into())],
        );
        step(&mut view, &mut e, panel, 0.1);
        assert!(view.typing());
        assert_eq!(e.live_value(field, VALUE), None, "not set while typing");
        // Esc: the frame's shortcuts see a Field being typed into, and the
        // Field drops what was typed.
        draw(&mut view, &mut e, vec![key(Key::Escape)]);
        assert!(!view.typing());
        step(&mut view, &mut e, panel, 0.2);
        step(&mut view, &mut e, panel, 0.3);
        assert_eq!(e.live_value(field, VALUE), None, "Esc set nothing");

        focus(&mut view, &mut e);
        draw(&mut view, &mut e, vec![egui::Event::Text("12".into())]);
        draw(&mut view, &mut e, vec![key(Key::Enter)]);
        assert!(!view.typing());
        step(&mut view, &mut e, panel, 0.4);
        step(&mut view, &mut e, panel, 0.5);
        assert_eq!(e.live_value(field, VALUE), Some(&json!("12")));
        assert_eq!(channel(&e, field, "field"), Some(12.0));

        // Typed into, and then the Panel is no longer drawn: not set later.
        focus(&mut view, &mut e);
        draw(&mut view, &mut e, vec![egui::Event::Text("7".into())]);
        assert!(view.typing());
        step(&mut view, &mut e, panel, 0.6);
        step(&mut view, &mut e, panel, 0.7);
        assert!(!view.typing(), "the typing ended with the drawing");
        draw(&mut view, &mut e, vec![]);
        step(&mut view, &mut e, panel, 0.8);
        assert_eq!(e.live_value(field, VALUE), Some(&json!("12")));
    }

    /// A key pressed in a frame.
    fn key(key: Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// Frames of the app in perform mode, as it runs them: the keys
    /// first, then the Panel if perform mode is on. Gives back whether it
    /// is on after the last frame.
    fn perform_frames(
        ctx: &egui::Context,
        view: &mut PanelView,
        e: &mut Session,
        panel: NodeId,
        (mut on, kiosk): (bool, bool),
        frames: Vec<Vec<egui::Event>>,
    ) -> bool {
        for events in frames {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900.0, 900.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                if let Some(to) = perform_keys(ui, view, on, kiosk) {
                    on = to;
                }
                if on {
                    view.ui(ui, e, panel, true);
                }
            })
            .textures_delta
            .clear();
        }
        on
    }

    /// Esc in perform mode, with the keys asked as the app asks them:
    /// while a Field is typed into it leaves the Field, sets nothing and
    /// perform mode stays; the next Esc leaves perform mode. The shortcut
    /// switches perform mode both ways.
    #[test]
    fn esc_leaves_the_field_first_and_perform_mode_second() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let panel = node(&mut e, "cmp.panel", "panel1", &[]);
        let field = node(&mut e, widgets::FIELD, "field1", &[]);
        wire(&mut e, field, panel, &input_name(0));
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let ctx = egui::Context::default();
        let none = egui::Modifiers::NONE;
        let run = |view: &mut PanelView, e: &mut Session, on, frames| {
            perform_frames(&ctx, view, e, panel, (on, false), frames)
        };
        // Tab puts the caret in the Field, the only control there.
        let on = run(
            &mut view,
            &mut e,
            true,
            vec![vec![], vec![key(Key::Tab, none)], vec![], vec![]],
        );
        assert!(on && view.typing(), "the Field is being typed into");
        let on = run(
            &mut view,
            &mut e,
            on,
            vec![vec![egui::Event::Text("7".into())]],
        );
        assert!(on && view.typing());
        // Esc: the Field is left, perform mode is not.
        let on = run(&mut view, &mut e, on, vec![vec![key(Key::Escape, none)]]);
        assert!(on, "Esc left the Field, not perform mode");
        assert!(!view.typing());
        step(&mut view, &mut e, panel, 0.1);
        step(&mut view, &mut e, panel, 0.2);
        assert_eq!(e.live_value(field, VALUE), None, "Esc set nothing");
        // Esc again: perform mode is left.
        let on = run(&mut view, &mut e, on, vec![vec![key(Key::Escape, none)]]);
        assert!(!on, "the second Esc leaves perform mode");
        // Esc in the editor asks for nothing.
        let on = run(&mut view, &mut e, on, vec![vec![key(Key::Escape, none)]]);
        assert!(!on);
        // The shortcut enters and leaves.
        let shortcut = || {
            vec![vec![key(
                crate::help::PERFORM.logical_key,
                crate::help::PERFORM.modifiers,
            )]]
        };
        let on = run(&mut view, &mut e, on, shortcut());
        assert!(on, "the shortcut enters perform mode");
        let on = run(&mut view, &mut e, on, shortcut());
        assert!(!on, "and leaves it");
    }

    /// A kiosk has no editor to go back to: neither Esc nor the shortcut
    /// leaves perform mode there, and the shortcut does not enter it.
    #[test]
    fn a_kiosk_stays_in_perform_mode() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (panel, _) = self::panel(&mut e);
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let ctx = egui::Context::default();
        let shortcut = key(
            crate::help::PERFORM.logical_key,
            crate::help::PERFORM.modifiers,
        );
        let frames = || {
            vec![
                vec![],
                vec![key(Key::Escape, egui::Modifiers::NONE)],
                vec![shortcut.clone()],
                vec![],
            ]
        };
        assert!(perform_frames(
            &ctx,
            &mut view,
            &mut e,
            panel,
            (true, true),
            frames()
        ));
        assert!(!perform_frames(
            &ctx,
            &mut view,
            &mut e,
            panel,
            (false, true),
            frames()
        ));
        // The same keys without the kiosk flag do leave it.
        assert!(!perform_frames(
            &ctx,
            &mut view,
            &mut e,
            panel,
            (true, false),
            frames()[..2].to_vec()
        ));
    }

    /// The XY Pad with the keyboard: Tab reaches it, an arrow key moves
    /// it by a step, and the focus stays on the pad although there is a
    /// control below it that the arrow would otherwise go to.
    #[test]
    fn the_arrow_keys_move_a_focused_pad_and_keep_the_focus() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let panel = node(&mut e, "cmp.panel", "panel1", &[]);
        let xy = node(&mut e, widgets::XY, "xy1", &[]);
        let slider = node(&mut e, widgets::SLIDER, "slider1", &[]);
        wire(&mut e, xy, panel, &input_name(0));
        wire(&mut e, slider, panel, &input_name(1));
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let ctx = egui::Context::default();
        let none = egui::Modifiers::NONE;
        let run = |view: &mut PanelView, e: &mut Session, frames| {
            perform_frames(&ctx, view, e, panel, (true, false), frames)
        };
        let before = [number(&e, xy, Some(0)), number(&e, xy, Some(1))];
        run(
            &mut view,
            &mut e,
            vec![vec![], vec![key(Key::Tab, none)], vec![], vec![]],
        );
        let focused = ctx.memory(|m| m.focused());
        assert!(focused.is_some(), "Tab reached the pad");
        run(&mut view, &mut e, vec![vec![key(Key::ArrowDown, none)]]);
        step(&mut view, &mut e, panel, 0.1);
        run(&mut view, &mut e, vec![vec![]]);
        let after = [number(&e, xy, Some(0)), number(&e, xy, Some(1))];
        assert_eq!(after[0], before[0]);
        assert!(
            (after[1] - (before[1] - 0.02)).abs() < 1e-9,
            "down by a step: {before:?} to {after:?}"
        );
        assert_eq!(ctx.memory(|m| m.focused()), focused, "the focus stayed");
        run(
            &mut view,
            &mut e,
            vec![vec![key(Key::ArrowRight, none)], vec![]],
        );
        step(&mut view, &mut e, panel, 0.2);
        let right = number(&e, xy, Some(0));
        assert!((right - (before[0] + 0.02)).abs() < 1e-9, "right by a step");
        assert_eq!(e.param_number(slider, VALUE, true), Some(0.0), "not moved");
        assert_eq!(ctx.memory(|m| m.focused()), focused);
    }

    /// Save after a mapped controller and then the Panel moved a widget
    /// stores what the Panel set, the last to move it; a momentary Button
    /// is stored off although it is held; and an edit made after a save
    /// and undone is a real edit, although Save's step is on top again.
    #[test]
    fn save_stores_the_last_move_and_an_undone_edit_shows() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (panel, [button, slider, ..]) = self::panel(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.mappings.add(
            lsr_format::mappings::Source::Osc {
                address: "/size".into(),
                arg: 0,
            },
            lsr_format::mappings::Target {
                node: slider,
                param: VALUE.into(),
                component: None,
            },
            [0.0, 10.0],
        );
        let maps = state.meta.mappings.clone();
        let stage = crate::stage::StagePanel::default();
        let mut view = PanelView::default();
        let mut control = crate::mappings::Control::new(false);
        step(&mut view, &mut e, panel, 0.0);
        crate::mappings::tests::osc(&mut control, &mut e, &maps, "/size", 0.3);
        assert_eq!(e.live_value(slider, VALUE), Some(&json!(3.0)), "mapped");
        set(&mut e, slider, json!(7.5));
        set(&mut e, button, json!(true));
        for f in 1..4 {
            step(&mut view, &mut e, panel, f64::from(f) / 10.0);
        }
        let store = stored_values(&stage, &view, &e);
        let values: Vec<(NodeId, Value)> = store
            .iter()
            .map(|edit| match edit {
                Edit::SetParam { node, value, .. } => (*node, value.clone().unwrap().value),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(values, [(slider, json!(7.5))], "the Panel's, and no Button");

        let dir =
            std::env::temp_dir().join(format!("lsr-app-panel-undo-{}.lasair", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        state.save_to(&mut e, &dir, store);
        view.saved_in(state.store_step());
        std::fs::remove_dir_all(&dir).ok();
        step(&mut view, &mut e, panel, 0.5);
        assert_eq!(stored(&e, slider), json!(7.5));

        // An edit, a move, and the edit undone: Save's step is on top
        // again, but it is not the step that moved.
        e.edit(
            "set",
            [Edit::SetParam {
                node: slider,
                param: VALUE.into(),
                value: Some(Param::constant(json!(2.0))),
            }],
        )
        .unwrap();
        for f in 6..9 {
            step(&mut view, &mut e, panel, f64::from(f) / 10.0);
        }
        set(&mut e, slider, json!(9.0));
        for f in 9..12 {
            step(&mut view, &mut e, panel, f64::from(f) / 10.0);
        }
        assert_eq!(channel(&e, slider, "slider"), Some(9.0));
        assert!(e.undo().unwrap());
        assert_eq!(e.history().undo_label(), Some("Store mapped values"));
        for f in 12..16 {
            step(&mut view, &mut e, panel, f64::from(f) / 10.0);
        }
        assert_eq!(stored(&e, slider), json!(7.5));
        assert_eq!(channel(&e, slider, "slider"), Some(7.5), "the undo shows");
    }

    /// Rule 2: the show's part of a Panel allocates nothing in a frame,
    /// with a widget moved or without, and neither does the view's. The
    /// widgets' and the Panel's own cooks are counted in `lsr-ops-cmp`
    /// (`tests/widgets_alloc.rs`), where an engine's frame is not in the
    /// count.
    #[test]
    fn a_running_panel_allocates_nothing() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (panel, [button, slider, ..]) = self::panel(&mut e);
        let mut view = PanelView::default();
        step(&mut view, &mut e, panel, 0.0);
        let mut run = PanelRun::default();
        let mut report = PanelReport::default();
        let mut frames = |e: &mut Session, frames: std::ops::Range<u32>| {
            for f in frames {
                // A widget's first live value allocates: in the warm-up.
                if f == 30 || f % 10 == 5 {
                    let value = json!(f64::from(f) / 100.0);
                    let widget = slider;
                    run.run(e.engine_mut(), PanelCommand::Set { widget, value });
                    let value = json!(f % 20 == 5);
                    let widget = button;
                    run.run(e.engine_mut(), PanelCommand::Set { widget, value });
                }
                run.frame(e.engine());
                run.report(e.engine(), &mut report);
            }
        };
        frames(&mut e, 1..60);
        let n = count(|| frames(&mut e, 60..180));
        assert_eq!(n, 0, "allocations in 120 frames of the running Panel");
        assert_eq!(report.held, [slider, button]);

        // The view, with widgets held.
        set(&mut e, slider, json!(1.0));
        for f in 0..3 {
            step(&mut view, &mut e, panel, f64::from(f) / 60.0);
        }
        assert_eq!(view.held.len(), 1);
        let n = count(|| {
            for _ in 0..120 {
                view.frame(&mut e);
            }
        });
        assert_eq!(n, 0, "allocations in 120 frames of the view");
    }
}
