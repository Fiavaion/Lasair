//! The Timeline tab (M3 FR-T1–T3, `docs/timeline.md`): ruler, playhead,
//! keyframe tracks, markers, cue list, transport and timecode.
//!
//! The panel owns the project's timeline document while it is open and
//! writes it back to the project after every edit (so Save writes
//! `timeline.toml`, with the chased clock and the Stage mode). Its
//! [`Player`] ticks once per frame before the cook and applies tracks as
//! live values (`Engine::set_live`); stopping clears those it still owns.
//!
//! Each edit is an undo step ([`MetaHistory`]): the panel labels the change
//! where it is made and records it when it writes the project; a drag or
//! typing in one field carries a [`Gesture`], so it is one step. Undo,
//! redo and Merge replace the project's timeline, and the panel then takes
//! it back in.
//!
//! Record Stage (PRD A98, A103): the show keeps what the decks' layers play
//! while the playhead moves, and the take comes back here when it ends, to
//! be written into the document as step keys on the layers' `target`: one
//! undo step.

use crate::session::Session;
use egui::{Align2, FontId, Id, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use lsr_core::graph::NodeId;
use lsr_core::registry::ParamKind;
use lsr_format::timeline::{Cue, CueAction, Interp, Marker, TimecodeClock, TimelineDoc};
use lsr_io::timecode::Timecode;
use lsr_timeline::{ChaseState, ClockSource, PlayState};
use serde_json::Value;

use crate::meta_undo::{Gesture, MetaHistory};
use crate::show::TransportCommand;

const GUTTER: f32 = 170.0;
const RULER: f32 = 22.0;
const LANE: f32 = 18.0;
const ROW: f32 = 22.0;
const KEY_R: f32 = 5.0;

/// An edit waiting to be written to the project: its undo label, and the
/// gesture it belongs to.
type Change = (&'static str, Option<Gesture>);

/// The Timeline tab's state.
#[derive(Debug)]
pub struct TimelinePanel {
    doc: TimelineDoc,
    /// What the transport bar asked for since the last frame: the player
    /// runs in the show, which is told in [`Self::frame`].
    send: Vec<TransportCommand>,
    /// The last edit of `doc` this frame; written to the project (and
    /// recorded as an undo step) when set.
    change: Option<Change>,
    /// `MetaHistory::timeline_restored` last seen.
    restored: u64,
    /// The project (`ProjectState::opened`) the document belongs to.
    opened: Option<u64>,
    /// [`Session::expansion`] when the show was last given the document.
    expansion: Option<u64>,
    /// Pixels per second, and the time at the left edge.
    zoom: f32,
    scroll: f64,
    /// Selected key: (track, key).
    selected: Option<(usize, usize)>,
    /// The cue whose details show.
    cue: Option<usize>,
    /// "Add key" picker: parameter and component of the selected node.
    pick: Option<(String, Option<usize>)>,
    /// Launch action: slot to play.
    slot: i64,
    message: Option<String>,
}

impl Default for TimelinePanel {
    fn default() -> Self {
        Self {
            doc: TimelineDoc::default(),
            send: Vec::new(),
            change: None,
            restored: 0,
            opened: None,
            expansion: None,
            zoom: 40.0,
            scroll: 0.0,
            selected: None,
            cue: None,
            pick: None,
            slot: 0,
            message: None,
        }
    }
}

impl TimelinePanel {
    /// Once per frame, before the show's frame: follows project changes,
    /// writes edits to the project's timeline (each an undo step in
    /// `history`), gives the show the document and what the transport bar
    /// asked for, and commits the edits of cues that fired.
    pub fn frame(
        &mut self,
        engine: &mut Session,
        project: &mut Option<TimelineDoc>,
        opened: u64,
        history: &mut MetaHistory,
    ) {
        // Whether the show was given the document this frame.
        let mut sent = false;
        if self.opened != Some(opened) {
            // Another project: its values go, its timeline comes in.
            *self = Self {
                doc: project.clone().unwrap_or_default(),
                opened: Some(opened),
                restored: history.timeline_restored(),
                zoom: self.zoom,
                ..Self::default()
            };
            engine.set_timeline(self.doc.clone(), true);
            sent = true;
        }
        if self.restored != history.timeline_restored() {
            // Undo, redo or Merge replaced it: take it back in.
            self.restored = history.timeline_restored();
            self.doc = project.clone().unwrap_or_default();
            self.change = None;
            self.selected = None;
            engine.set_timeline(self.doc.clone(), false);
            sent = true;
        }
        // A take is an undo step of its own: an edit made in the tab
        // meanwhile is written first.
        for (take, moves) in engine.take_stage_takes() {
            sent |= self.write_change(engine, project, history);
            let before = self.doc.clone();
            // Of a deck the Stage does not show, a layer that played one
            // clip all through keeps what it has: a track would take it
            // from its cues for no change (PRD A103).
            let stage = lsr_stage::Stage::read(engine.network(), engine.registry());
            let shown = stage.deck();
            lsr_timeline::record::write_except(&take, "target", &mut self.doc, |layer| {
                shown.is_none_or(|d| d.layer(layer).is_none()) && take.steady(layer)
            });
            lsr_timeline::moves::write(&moves, &mut self.doc);
            if self.doc != before {
                // Keys came and went: a selection would name another.
                self.selected = None;
                self.edited("Record Stage", None);
                sent |= self.write_change(engine, project, history);
            }
        }
        sent |= self.write_change(engine, project, history);
        if !sent && self.expansion != Some(engine.expansion()) {
            // What a Pack's promoted parameter drives changed: the show
            // gets the timeline for the network as it cooks now.
            engine.set_timeline(self.doc.clone(), false);
        }
        self.expansion = Some(engine.expansion());
        for command in self.send.drain(..) {
            engine.transport(command);
        }
        for (label, edits) in engine.take_cue_edits() {
            if let Err(e) = engine.edit(&label, edits) {
                self.message = Some(format!("{label}: {e}"));
            }
        }
    }

    /// Writes the edit waiting in `change`, if any, to the project (an
    /// undo step) and gives the show the document. Whether it did.
    fn write_change(
        &mut self,
        engine: &mut Session,
        project: &mut Option<TimelineDoc>,
        history: &mut MetaHistory,
    ) -> bool {
        let Some((label, gesture)) = self.change.take() else {
            return false;
        };
        let before = project.replace(self.doc.clone());
        history.timeline_changed(label, gesture, before, project);
        engine.set_timeline(self.doc.clone(), false);
        true
    }

    /// Whether the playhead moves (the app keeps frames coming).
    pub fn playing(engine: &Session) -> bool {
        engine.timeline_report().transport.state() == PlayState::Playing
    }

    /// `doc` was edited: put it in order, and write it to the project as
    /// the undo step `label` (merging while `gesture` goes on).
    fn edited(&mut self, label: &'static str, gesture: Option<Gesture>) {
        self.doc.canonicalize();
        self.change = Some((label, gesture));
    }

    fn seek(&mut self, t: f64) {
        self.send.push(TransportCommand::Seek(t));
    }

    /// The tab.
    pub fn ui(&mut self, ui: &mut Ui, engine: Option<&mut Session>, selected: Option<NodeId>) {
        let Some(engine) = engine else {
            ui.weak("No GPU device: the engine is unavailable.");
            return;
        };
        self.transport_ui(ui, engine);
        self.add_ui(ui, engine, selected);
        for e in engine.timeline_problems() {
            ui.colored_label(crate::theme::Theme::of(ui).warning_text, &*e);
        }
        if let Some(m) = &self.message {
            ui.colored_label(crate::theme::Theme::of(ui).error_text, m);
        }
        ui.separator();
        self.tracks_ui(ui, engine);
        egui::ScrollArea::vertical()
            .id_salt("lsr-timeline-details")
            .show(ui, |ui| {
                self.key_ui(ui);
                ui.collapsing(format!("Cues ({})", self.doc.cues.len()), |ui| {
                    self.cues_ui(ui, engine, selected);
                });
                ui.collapsing(format!("Markers ({})", self.doc.markers.len()), |ui| {
                    self.markers_ui(ui);
                });
            });
    }

    fn transport_ui(&mut self, ui: &mut Ui, engine: &mut Session) {
        let fps = self.doc.fps;
        // The transport as of the last frame; what is asked for here
        // reaches the player at the next one.
        let transport = engine.timeline_report().transport.clone();
        ui.horizontal_wrapped(|ui| {
            use crate::icons::{Icon, button};
            if button(
                ui,
                Icon::Stop,
                "Stop",
                "Stop: back to the start, clears the timeline's values",
            )
            .clicked()
            {
                self.send.push(TransportCommand::Stop);
            }
            // The shape says what a click does; the label says the state.
            let playing = transport.state() == PlayState::Playing;
            let (icon, label, hover) = if playing {
                (
                    Icon::Pause,
                    "Pause (playing)",
                    "Pause (Space over the timeline)",
                )
            } else {
                (
                    Icon::Play,
                    "Play (stopped or paused)",
                    "Play (Space over the timeline)",
                )
            };
            if button(ui, icon, label, hover).clicked() {
                self.send.push(TransportCommand::Toggle);
            }
            if button(
                ui,
                Icon::Next,
                "Go: next cue",
                "Go: fire the next manual cue",
            )
            .clicked()
            {
                self.send.push(TransportCommand::Go);
            }
            record_button(ui, engine);
            let t = transport.time();
            let tc = Timecode::from_frame_count((t * fps).round() as i64, fps as f32);
            ui.monospace(format!(
                "{:02}:{:02}:{:02}:{:02}  {t:7.2} s",
                tc.hours, tc.minutes, tc.seconds, tc.frames
            ))
            .on_hover_text(format!("Timecode at {fps} fps, and seconds"));
            ui.separator();
            let mut looping = transport.looping;
            if crate::icons::toggle(
                ui,
                crate::icons::Icon::Loop,
                &mut looping,
                "Loop",
                "Loop: play the loop region over and over",
            )
            .changed()
            {
                self.send.push(TransportCommand::Looping(looping));
                if looping && self.doc.loop_region.is_none() {
                    self.doc.loop_region = Some([0.0, self.doc.length.min(8.0)]);
                    self.change = Some(("Loop", None));
                } else if !looping {
                    self.doc.loop_region = None;
                    self.change = Some(("Loop", None));
                }
            }
            if let Some([a, b]) = &mut self.doc.loop_region {
                let ra = ui.add(
                    egui::DragValue::new(a)
                        .speed(0.05)
                        .range(0.0..=*b - 0.01)
                        .suffix(" s"),
                );
                let rb = ui.add(
                    egui::DragValue::new(b)
                        .speed(0.05)
                        .range(*a + 0.01..=self.doc.length)
                        .suffix(" s"),
                );
                if ra.changed() || rb.changed() {
                    self.change = Some(("Loop region", Some(("loop region", 0))));
                }
            }
            ui.label("Length");
            if ui
                .add(
                    egui::DragValue::new(&mut self.doc.length)
                        .speed(0.1)
                        .range(1.0..=86_400.0)
                        .suffix(" s"),
                )
                .changed()
            {
                self.change = Some(("Timeline length", Some(("length", 0))));
            }
            ui.separator();
            // Stage mode and clock are saved in the document; the player
            // takes them when it rebinds (next frame).
            let mut follow = self.doc.follow_stage;
            egui::ComboBox::from_id_salt("lsr-timeline-stage")
                .selected_text(if follow {
                    "Follow Stage"
                } else {
                    "Drive Stage"
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut follow, false, "Drive Stage")
                        .on_hover_text("Cues launch clips and columns");
                    ui.selectable_value(&mut follow, true, "Follow Stage")
                        .on_hover_text("Launches on the Stage advance the cue list");
                });
            if follow != self.doc.follow_stage {
                self.doc.follow_stage = follow;
                self.change = Some(("Stage mode", None));
            }
            ui.separator();
            // Clock: the local clock, or a Timecode In node (MTC or LTC).
            let nodes: Vec<(NodeId, String)> = engine
                .network()
                .nodes()
                .filter(|n| n.type_id == "sig.timecode_in")
                .map(|n| (n.id, n.name.clone()))
                .collect();
            let chased = self.doc.clock.map(|c| c.node);
            let current = match chased {
                None => "Internal clock".to_owned(),
                Some(id) => nodes
                    .iter()
                    .find(|(n, _)| *n == id)
                    .map_or("Timecode (no node)".into(), |(_, name)| {
                        format!("Chase {name}")
                    }),
            };
            let mut choice: Option<Option<NodeId>> = None;
            egui::ComboBox::from_id_salt("lsr-timeline-clock")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(chased.is_none(), "Internal clock")
                        .clicked()
                    {
                        choice = Some(None);
                    }
                    for (id, name) in &nodes {
                        let on = chased == Some(*id);
                        if ui.selectable_label(on, format!("Chase {name}")).clicked() {
                            choice = Some(Some(*id));
                        }
                    }
                    if nodes.is_empty() {
                        ui.weak("Add a Timecode In node to chase MTC or LTC.");
                    }
                });
            if let Some(c) = choice
                && c != chased
            {
                let offset = self.doc.clock.map_or(0.0, |k| k.offset);
                self.doc.clock = c.map(|node| TimecodeClock { node, offset });
                self.change = Some(("Timeline clock", None));
            }
            if transport.clock == ClockSource::Timecode
                && let Some(clock) = &mut self.doc.clock
            {
                let state = match transport.chase.state() {
                    ChaseState::NoCode => "no code",
                    ChaseState::Locking => "locking",
                    ChaseState::Locked => "locked",
                    ChaseState::Freewheel => "freewheel",
                };
                ui.label(state);
                if ui
                    .add(
                        egui::DragValue::new(&mut clock.offset)
                            .speed(0.04)
                            .prefix("offset ")
                            .suffix(" s"),
                    )
                    .on_hover_text("Timeline time = timecode + offset")
                    .changed()
                {
                    self.change = Some(("Clock offset", Some(("clock offset", 0))));
                }
            }
        });
    }

    /// Adding keys, markers and cues at the playhead.
    fn add_ui(&mut self, ui: &mut Ui, engine: &Session, selected: Option<NodeId>) {
        let t = engine.timeline_report().transport.time();
        ui.horizontal_wrapped(|ui| {
            let node = selected.and_then(|id| engine.network().node(id));
            let schema = node.and_then(|n| engine.registry().get(&n.type_id));
            match (node, schema) {
                (Some(node), Some(schema)) => {
                    let options: Vec<(String, Option<usize>)> = schema
                        .params
                        .iter()
                        .flat_map(|p| match &p.kind {
                            ParamKind::Float { .. } | ParamKind::Int { .. } | ParamKind::Toggle => {
                                vec![(p.name.clone(), None)]
                            }
                            ParamKind::Colour | ParamKind::Vec { .. } => {
                                let n = p.default.as_array().map_or(4, Vec::len);
                                (0..n).map(|c| (p.name.clone(), Some(c))).collect()
                            }
                            _ => Vec::new(),
                        })
                        .collect();
                    if self.pick.as_ref().is_none_or(|p| !options.contains(p)) {
                        self.pick = options.first().cloned();
                    }
                    ui.label(format!("{}:", node.name));
                    let label = |(p, c): &(String, Option<usize>)| match c {
                        Some(c) => format!("{p}[{c}]"),
                        None => p.clone(),
                    };
                    egui::ComboBox::from_id_salt("lsr-timeline-param")
                        .selected_text(self.pick.as_ref().map(label).unwrap_or_default())
                        .show_ui(ui, |ui| {
                            for o in &options {
                                ui.selectable_value(&mut self.pick, Some(o.clone()), label(o));
                            }
                        });
                    if ui
                        .add_enabled(self.pick.is_some(), egui::Button::new("Key at playhead"))
                        .on_hover_text("Adds a key with the parameter's current value")
                        .clicked()
                        && let Some((param, comp)) = self.pick.clone()
                    {
                        let v = current_value(engine, node.id, &param, comp);
                        let fps = self.doc.fps;
                        let track = self.doc.track_mut(node.id, &param, comp);
                        let k = track.set_key(snap(t, fps), v);
                        self.edited("Add key", None);
                        let ti = self.doc.tracks.iter().position(|tr| {
                            tr.node == node.id && tr.param == param && tr.component == comp
                        });
                        self.selected = ti.map(|ti| (ti, k));
                    }
                }
                _ => {
                    ui.weak("Select a node to key its parameters.");
                }
            }
            ui.separator();
            if ui
                .button("Marker")
                .on_hover_text("Adds a marker at the playhead")
                .clicked()
            {
                let id = self.doc.next_id();
                self.doc.markers.push(Marker {
                    id,
                    t: snap(t, self.doc.fps),
                    name: format!("Marker {id}"),
                });
                self.edited("Add marker", None);
            }
            for (label, at) in [("Cue", Some(snap(t, self.doc.fps))), ("Manual cue", None)] {
                if ui
                    .button(label)
                    .on_hover_text("Adds a cue (add its actions in Cues)")
                    .clicked()
                {
                    let id = self.doc.next_id();
                    self.doc.cues.push(Cue {
                        id,
                        name: format!("Cue {id}"),
                        t: at,
                        when: None,
                        actions: Vec::new(),
                    });
                    self.edited("Add cue", None);
                    self.cue = self.doc.cues.iter().position(|c| c.id == id);
                }
            }
        });
    }

    /// Ruler, playhead, marker and cue lanes, and one row per track.
    fn tracks_ui(&mut self, ui: &mut Ui, engine: &Session) {
        let rows = self.doc.tracks.len().max(1) as f32;
        let height = RULER + 2.0 * LANE + rows * ROW + 4.0;
        let width = ui.available_width();
        let (rect, bg) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        let visuals = ui.visuals().clone();
        painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);
        let left = rect.left() + GUTTER;
        let area = Rect::from_min_max(Pos2::new(left, rect.top()), rect.max);

        // Pan with the wheel, zoom with Cmd/Ctrl + wheel.
        if bg.hovered() {
            let (scroll, zoom, cmd) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers.command));
            if zoom != 1.0 || (cmd && scroll.y != 0.0) {
                let f = if zoom != 1.0 {
                    zoom
                } else {
                    (scroll.y / 200.0).exp()
                };
                self.zoom = (self.zoom * f).clamp(2.0, 2000.0);
            } else if scroll.x != 0.0 || scroll.y != 0.0 {
                let dx = if scroll.x != 0.0 { scroll.x } else { scroll.y };
                self.scroll = (self.scroll - f64::from(dx / self.zoom)).max(0.0);
            }
            if !ui.ctx().egui_wants_keyboard_input()
                && ui.input(|i| i.key_pressed(egui::Key::Space))
            {
                self.send.push(TransportCommand::Toggle);
            }
        }
        let (scroll, zoom) = (self.scroll, self.zoom);
        let x_of = |t: f64| left + ((t - scroll) as f32) * zoom;
        let t_of = |x: f32| scroll + f64::from((x - left) / zoom);

        // Ruler: a tick every "nice" step about 80 px apart.
        let ruler = Rect::from_min_max(
            Pos2::new(left, rect.top()),
            Pos2::new(rect.right(), rect.top() + RULER),
        );
        painter.rect_filled(ruler, 0.0, visuals.faint_bg_color);
        let step = [
            0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0,
        ]
        .into_iter()
        .find(|s| *s as f32 * zoom >= 80.0)
        .unwrap_or(600.0);
        let mut tick = (scroll / step).floor() * step;
        while x_of(tick) < rect.right() {
            let x = x_of(tick);
            if x >= left {
                painter.vline(
                    x,
                    ruler.y_range(),
                    Stroke::new(1.0, visuals.weak_text_color()),
                );
                painter.vline(
                    x,
                    ruler.bottom()..=rect.bottom(),
                    Stroke::new(1.0, visuals.faint_bg_color),
                );
                painter.text(
                    Pos2::new(x + 3.0, ruler.top() + 2.0),
                    Align2::LEFT_TOP,
                    clock(tick),
                    FontId::monospace(10.0),
                    visuals.weak_text_color(),
                );
            }
            tick += step;
        }
        // The end and the loop region.
        let end = x_of(self.doc.length);
        if end < rect.right() {
            painter.rect_filled(
                Rect::from_min_max(Pos2::new(end.max(left), rect.top()), rect.max),
                0.0,
                crate::theme::Theme::of(ui).views.shadow,
            );
        }
        if let Some([a, b]) = self.doc.loop_region {
            let r = Rect::from_x_y_ranges(
                x_of(a).max(left)..=x_of(b).max(left),
                ruler.top()..=ruler.top() + 4.0,
            );
            painter.rect_filled(r, 0.0, crate::theme::Theme::of(ui).views.meter);
        }
        // The stretch a take has recorded so far.
        if let Some((a, b)) = engine.timeline_report().recording.and_then(|r| r.span) {
            let r = Rect::from_x_y_ranges(
                x_of(a).max(left)..=x_of(b).max(left),
                ruler.bottom() - 4.0..=ruler.bottom(),
            );
            painter.rect_filled(r, 0.0, crate::theme::Theme::of(ui).error_text);
        }
        let ruler_r = ui.interact(
            ruler,
            Id::unique("lsr-timeline-ruler"),
            Sense::click_and_drag(),
        );
        if (ruler_r.dragged() || ruler_r.clicked())
            && let Some(pos) = ruler_r.interact_pointer_pos()
        {
            self.seek(t_of(pos.x).clamp(0.0, self.doc.length));
        }

        // Markers and cues.
        let lane = |i: f32| {
            Rect::from_min_max(
                Pos2::new(rect.left(), ruler.bottom() + i * LANE),
                Pos2::new(rect.right(), ruler.bottom() + (i + 1.0) * LANE),
            )
        };
        let label = |painter: &egui::Painter, r: Rect, text: &str| {
            painter.text(
                Pos2::new(r.left() + 6.0, r.center().y),
                Align2::LEFT_CENTER,
                text,
                FontId::proportional(12.0),
                visuals.text_color(),
            );
        };
        label(&painter, lane(0.0), "Markers");
        label(&painter, lane(1.0), "Cues");
        for m in &self.doc.markers {
            let x = x_of(m.t);
            if x < left {
                continue;
            }
            let r = lane(0.0);
            painter.vline(
                x,
                r.y_range(),
                Stroke::new(2.0, crate::theme::Theme::of(ui).views.marker),
            );
            painter.text(
                Pos2::new(x + 3.0, r.center().y),
                Align2::LEFT_CENTER,
                &m.name,
                FontId::proportional(11.0),
                crate::theme::Theme::of(ui).views.marker,
            );
        }
        let mut cue_clicked = None;
        let cues = &engine.timeline_report().cues;
        for (i, c) in self.doc.cues.iter().enumerate() {
            let Some(t) = c.t else { continue };
            let x = x_of(t);
            if x < left {
                continue;
            }
            let r = lane(1.0);
            let fired = cues.get(i).is_some_and(|c| c.fired);
            let colour = if fired {
                visuals.weak_text_color()
            } else {
                crate::theme::Theme::of(ui).views.cue
            };
            let hit = Rect::from_center_size(Pos2::new(x, r.center().y), Vec2::new(10.0, LANE));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(x, r.top() + 2.0),
                    Pos2::new(x + 6.0, r.center().y),
                    Pos2::new(x, r.bottom() - 2.0),
                    Pos2::new(x - 6.0, r.center().y),
                ],
                colour,
                Stroke::NONE,
            ));
            painter.text(
                Pos2::new(x + 8.0, r.center().y),
                Align2::LEFT_CENTER,
                &c.name,
                FontId::proportional(11.0),
                colour,
            );
            if ui
                .interact(hit, Id::unique(("lsr-timeline-cue", c.id)), Sense::click())
                .on_hover_text(&c.name)
                .clicked()
            {
                cue_clicked = Some(i);
            }
        }
        if cue_clicked.is_some() {
            self.cue = cue_clicked;
        }

        // Tracks.
        let mut select = None;
        let mut moved: Option<(usize, usize, f64)> = None;
        let mut menu: Option<(usize, usize, Option<Interp>)> = None;
        let mut remove_track = None;
        for (ti, track) in self.doc.tracks.iter().enumerate() {
            let top = ruler.bottom() + 2.0 * LANE + ti as f32 * ROW;
            let row = Rect::from_min_max(
                Pos2::new(rect.left(), top),
                Pos2::new(rect.right(), top + ROW),
            );
            if ti % 2 == 1 {
                painter.rect_filled(row, 0.0, visuals.faint_bg_color);
            }
            let name = engine.network().node(track.node).map(|n| n.name.as_str());
            let text = match (name, track.component) {
                (Some(n), Some(c)) => format!("{n}.{}[{c}]", track.param),
                (Some(n), None) => format!("{n}.{}", track.param),
                (None, _) => format!("(node {} gone).{}", track.node.0, track.param),
            };
            let colour = if name.is_some() {
                visuals.text_color()
            } else {
                crate::theme::Theme::of(ui).error_text
            };
            painter.text(
                Pos2::new(rect.left() + 6.0, row.center().y),
                Align2::LEFT_CENTER,
                &text,
                FontId::proportional(12.0),
                colour,
            );
            let name_r = ui.interact(
                Rect::from_min_max(row.min, Pos2::new(left, row.bottom())),
                Id::unique(("lsr-timeline-track", ti)),
                Sense::click(),
            );
            name_r.context_menu(|ui| {
                if ui.button("Delete track").clicked() {
                    remove_track = Some(ti);
                    ui.close();
                }
            });
            // The curve, sampled across the visible part.
            let (lo, hi) = track.keys.iter().fold((f64::MAX, f64::MIN), |(lo, hi), k| {
                (lo.min(k.v), hi.max(k.v))
            });
            let span = if hi > lo { hi - lo } else { 1.0 };
            let y_of = |v: f64| row.bottom() - 4.0 - ((v - lo) / span) as f32 * (ROW - 8.0);
            if track.keys.len() > 1 {
                let x0 = x_of(track.keys[0].t).max(left);
                let x1 = x_of(track.keys[track.keys.len() - 1].t).min(rect.right());
                let n = ((x1 - x0) / 3.0).clamp(2.0, 400.0) as usize;
                let pts: Vec<Pos2> = (0..=n)
                    .map(|i| {
                        let x = x0 + (x1 - x0) * i as f32 / n as f32;
                        let v = lsr_timeline::curve::sample(&track.keys, t_of(x)).unwrap_or(0.0);
                        Pos2::new(x, y_of(v))
                    })
                    .collect();
                painter.add(egui::Shape::line(
                    pts,
                    Stroke::new(1.0, visuals.weak_text_color()),
                ));
            }
            for (ki, k) in track.keys.iter().enumerate() {
                let x = x_of(k.t);
                if x < left - KEY_R || x > rect.right() + KEY_R {
                    continue;
                }
                let c = Pos2::new(x, row.center().y);
                let hit = Rect::from_center_size(c, Vec2::splat(KEY_R * 2.5));
                let r = ui
                    .interact(
                        hit,
                        Id::unique(("lsr-timeline-key", ti, ki)),
                        Sense::click_and_drag(),
                    )
                    .on_hover_text(format!("{:.3} s = {:.4} ({})", k.t, k.v, k.interp.name()));
                let on = self.selected == Some((ti, ki));
                let fill = if on {
                    visuals.selection.bg_fill
                } else {
                    visuals.text_color()
                };
                let shape = match k.interp {
                    Interp::Step => vec![
                        c + Vec2::new(-KEY_R, -KEY_R),
                        c + Vec2::new(KEY_R, -KEY_R),
                        c + Vec2::new(KEY_R, KEY_R),
                        c + Vec2::new(-KEY_R, KEY_R),
                    ],
                    _ => vec![
                        c + Vec2::new(0.0, -KEY_R),
                        c + Vec2::new(KEY_R, 0.0),
                        c + Vec2::new(0.0, KEY_R),
                        c + Vec2::new(-KEY_R, 0.0),
                    ],
                };
                painter.add(egui::Shape::convex_polygon(
                    shape,
                    fill,
                    Stroke::new(1.0, crate::theme::Theme::of(ui).views.keyframe_outline),
                ));
                if k.interp == Interp::Bezier {
                    painter.circle_stroke(c, KEY_R + 2.0, Stroke::new(1.0, fill));
                }
                if r.clicked() || r.drag_started() {
                    select = Some((ti, ki));
                }
                if r.dragged()
                    && let Some(pos) = r.interact_pointer_pos()
                {
                    moved = Some((
                        ti,
                        ki,
                        snap(t_of(pos.x).clamp(0.0, self.doc.length), self.doc.fps),
                    ));
                }
                r.context_menu(|ui| {
                    for i in Interp::ALL {
                        if ui.selectable_label(k.interp == i, i.name()).clicked() {
                            menu = Some((ti, ki, Some(i)));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button("Delete key").clicked() {
                        menu = Some((ti, ki, None));
                        ui.close();
                    }
                });
            }
        }
        if self.doc.tracks.is_empty() {
            painter.text(
                Pos2::new(left + 8.0, ruler.bottom() + 2.0 * LANE + ROW / 2.0),
                Align2::LEFT_CENTER,
                "No tracks: select a node, pick a parameter and add a key at the playhead.",
                FontId::proportional(12.0),
                visuals.weak_text_color(),
            );
        }
        if select.is_some() {
            self.selected = select;
        }
        if let Some((ti, ki, t)) = moved {
            let keys = &mut self.doc.tracks[ti].keys;
            if keys[ki].t != t && !keys.iter().any(|k| k.t == t) {
                let mut k = keys.remove(ki);
                k.t = t;
                let at = keys.partition_point(|o| o.t < t);
                keys.insert(at, k);
                self.selected = Some((ti, at));
                self.edited("Move key", Some(("move key", ti as u64)));
            }
        }
        if let Some((ti, ki, what)) = menu {
            let label = match what {
                Some(i) => {
                    self.doc.tracks[ti].keys[ki].interp = i;
                    "Key curve"
                }
                None => {
                    self.delete_key(ti, ki);
                    "Delete key"
                }
            };
            self.edited(label, None);
        }
        if let Some(ti) = remove_track {
            self.doc.tracks.remove(ti);
            self.selected = None;
            self.edited("Delete track", None);
        }
        let delete = bg.hovered()
            && !ui.ctx().egui_wants_keyboard_input()
            && ui
                .input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace));
        if delete && let Some((ti, ki)) = self.selected {
            self.delete_key(ti, ki);
            self.edited("Delete key", None);
        }
        // Clicking empty space in the track area scrubs there.
        if bg.clicked()
            && let Some(pos) = bg.interact_pointer_pos()
            && area.contains(pos)
        {
            self.selected = None;
            self.seek(t_of(pos.x).clamp(0.0, self.doc.length));
        }
        // Playhead.
        let x = x_of(engine.timeline_report().transport.time());
        if x >= left {
            painter.vline(
                x,
                rect.y_range(),
                Stroke::new(1.5, crate::theme::Theme::of(ui).views.playhead),
            );
        }
        if Self::playing(engine) {
            ui.ctx().request_repaint();
        }
    }

    fn delete_key(&mut self, ti: usize, ki: usize) {
        let Some(track) = self.doc.tracks.get_mut(ti) else {
            return;
        };
        if ki < track.keys.len() {
            track.keys.remove(ki);
        }
        if track.keys.is_empty() {
            self.doc.tracks.remove(ti);
        }
        self.selected = None;
    }

    /// The selected key's time, value, curve and handles.
    fn key_ui(&mut self, ui: &mut Ui) {
        let Some((ti, ki)) = self.selected else {
            return;
        };
        let Some(k) = self
            .doc
            .tracks
            .get(ti)
            .and_then(|t| t.keys.get(ki))
            .copied()
        else {
            self.selected = None;
            return;
        };
        let mut edit = k;
        ui.horizontal_wrapped(|ui| {
            ui.label("Key");
            ui.add(egui::DragValue::new(&mut edit.t).speed(1.0 / self.doc.fps).range(0.0..=self.doc.length).suffix(" s"));
            ui.add(egui::DragValue::new(&mut edit.v).speed(0.01).prefix("value "));
            egui::ComboBox::from_id_salt("lsr-timeline-interp")
                .selected_text(edit.interp.name())
                .show_ui(ui, |ui| {
                    for i in Interp::ALL {
                        ui.selectable_value(&mut edit.interp, i, i.name());
                    }
                });
            if edit.interp == Interp::Bezier || ki > 0 && self.doc.tracks[ti].keys[ki - 1].interp == Interp::Bezier {
                for (label, h) in [("in", &mut edit.tan_in), ("out", &mut edit.tan_out)] {
                    let mut on = h.is_some();
                    ui.checkbox(&mut on, label).on_hover_text("A Bezier handle: [seconds, value] from the key (off: a flat third of the segment)");
                    match (on, h.as_mut()) {
                        (true, Some(v)) => {
                            ui.add(egui::DragValue::new(&mut v[0]).speed(0.01));
                            ui.add(egui::DragValue::new(&mut v[1]).speed(0.01));
                        }
                        (true, None) => *h = Some(if label == "in" { [-0.25, 0.0] } else { [0.25, 0.0] }),
                        (false, _) => *h = None,
                    }
                }
            }
        });
        if edit != k {
            let keys = &mut self.doc.tracks[ti].keys;
            if edit.t != k.t && keys.iter().any(|o| o.t == edit.t) {
                edit.t = k.t;
            }
            keys[ki] = edit;
            keys.sort_by(|a, b| a.t.total_cmp(&b.t));
            self.selected = keys.iter().position(|o| *o == edit).map(|i| (ti, i));
            self.edited("Edit key", Some(("edit key", ti as u64)));
        }
    }

    fn cues_ui(&mut self, ui: &mut Ui, engine: &Session, selected: Option<NodeId>) {
        let mut remove = None;
        let mut change: Option<Change> = None;
        // Cue states as of the last frame, by index: a cue added since
        // has none yet.
        let report = engine.timeline_report();
        for (i, c) in self.doc.cues.iter_mut().enumerate() {
            ui.horizontal_wrapped(|ui| {
                let status = report.cues.get(i).map_or("", |state| {
                    if report.current == Some(i) {
                        ">"
                    } else if state.fired {
                        "done"
                    } else if state.armed {
                        "armed"
                    } else {
                        ""
                    }
                });
                ui.monospace(status)
                    .on_hover_text("> current · done: fired · armed: waiting for its condition");
                if ui
                    .selectable_label(self.cue == Some(i), "Edit")
                    .on_hover_text("Edit actions")
                    .clicked()
                {
                    self.cue = if self.cue == Some(i) { None } else { Some(i) };
                }
                if ui
                    .add(egui::TextEdit::singleline(&mut c.name).desired_width(110.0))
                    .changed()
                {
                    change = Some(("Rename cue", Some(("cue name", c.id))));
                }
                let mut timed = c.t.is_some();
                if ui
                    .checkbox(&mut timed, "at")
                    .on_hover_text("Off: a manual cue, fired with Go")
                    .changed()
                {
                    c.t = timed.then_some(0.0);
                    change = Some(("Cue time", None));
                }
                if let Some(t) = &mut c.t
                    && ui
                        .add(
                            egui::DragValue::new(t)
                                .speed(0.05)
                                .range(0.0..=f64::MAX)
                                .suffix(" s"),
                        )
                        .changed()
                {
                    change = Some(("Cue time", Some(("cue time", c.id))));
                }
                let mut when = c.when.clone().unwrap_or_default();
                let r = ui
                    .add(
                        egui::TextEdit::singleline(&mut when)
                            .hint_text("when… e.g. op('beat1')['beat'] > 0")
                            .desired_width(200.0),
                    )
                    .on_hover_text("A condition in the native expression subset; empty: none");
                if r.changed() {
                    c.when = (!when.trim().is_empty()).then_some(when);
                    change = Some(("Cue condition", Some(("cue when", c.id))));
                }
                if let Some(e) = report.cues.get(i).filter(|c| !c.error.is_empty()) {
                    ui.colored_label(crate::theme::Theme::of(ui).error_text, &e.error);
                }
                ui.weak(format!("{} action(s)", c.actions.len()));
                if ui
                    .small_button("Delete")
                    .on_hover_text("Delete cue")
                    .clicked()
                {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.doc.cues.remove(i);
            self.cue = None;
            change = Some(("Delete cue", None));
        }
        if let Some((label, gesture)) = change {
            self.edited(label, gesture);
        }
        let Some(ci) = self.cue.filter(|c| *c < self.doc.cues.len()) else {
            if self.doc.cues.is_empty() {
                ui.weak("No cues: add one at the playhead, or a manual cue for Go.");
            }
            return;
        };
        ui.separator();
        let name = |id: NodeId| {
            engine
                .network()
                .node(id)
                .map_or(format!("node {}", id.0), |n| n.name.clone())
        };
        let mut remove_action = None;
        ui.label(format!("Actions of {}", self.doc.cues[ci].name));
        for (ai, a) in self.doc.cues[ci].actions.iter().enumerate() {
            ui.horizontal(|ui| {
                let text = match a {
                    CueAction::Set { node, param, value } => {
                        format!("set {}.{param} = {value}", name(*node))
                    }
                    CueAction::Live { node, param, value } => {
                        format!("live {}.{param} = {value}", name(*node))
                    }
                    CueAction::Launch { layers, slot } => format!(
                        "launch slot {slot} on {}",
                        layers
                            .iter()
                            .map(|l| name(*l))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                };
                ui.monospace(text);
                if ui.small_button("Delete").clicked() {
                    remove_action = Some(ai);
                }
            });
        }
        if let Some(ai) = remove_action {
            self.doc.cues[ci].actions.remove(ai);
            self.edited("Delete cue action", None);
        }
        ui.horizontal_wrapped(|ui| {
            let pick = self.pick.clone().filter(|(_, c)| c.is_none());
            let target = selected.zip(pick);
            let enabled = target.is_some();
            let value = target.clone().and_then(|(n, (p, _))| engine.network().param_value(engine.registry(), n, &p).cloned());
            for (label, live) in [("+ set", false), ("+ live", true)] {
                if ui
                    .add_enabled(enabled, egui::Button::new(label))
                    .on_hover_text("The selected node's picked parameter, at its current value (edit the value in timeline.toml)")
                    .clicked()
                    && let (Some((node, (param, _))), Some(value)) = (target.clone(), value.clone())
                {
                    self.doc.cues[ci].actions.push(if live {
                        CueAction::Live { node, param, value }
                    } else {
                        CueAction::Set { node, param, value }
                    });
                    self.edited("Add cue action", None);
                }
            }
            ui.separator();
            ui.add(egui::DragValue::new(&mut self.slot).range(-1..=15).prefix("slot "));
            let layer = selected.filter(|id| {
                engine
                    .network()
                    .node(*id)
                    .and_then(|n| engine.registry().get(&n.type_id))
                    .is_some_and(|s| s.params.iter().any(|p| p.name == "target"))
            });
            if ui
                .add_enabled(layer.is_some(), egui::Button::new("+ launch"))
                .on_hover_text("Play this slot on the selected layer (a node with `target`); add more layers to launch a column")
                .clicked()
                && let Some(layer) = layer
            {
                let actions = &mut self.doc.cues[ci].actions;
                let slot = self.slot;
                match actions.iter_mut().find_map(|a| match a {
                    CueAction::Launch { layers, slot: s } if *s == slot => Some(layers),
                    _ => None,
                }) {
                    Some(layers) if !layers.contains(&layer) => layers.push(layer),
                    Some(_) => {}
                    None => actions.push(CueAction::Launch { layers: vec![layer], slot }),
                }
                self.edited("Add cue action", None);
            }
        });
    }

    fn markers_ui(&mut self, ui: &mut Ui) {
        let mut remove = None;
        let mut change: Option<Change> = None;
        let mut jump = None;
        for (i, m) in self.doc.markers.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                if ui
                    .small_button("Go to")
                    .on_hover_text("Move the playhead here")
                    .clicked()
                {
                    jump = Some(m.t);
                }
                if ui
                    .add(egui::TextEdit::singleline(&mut m.name).desired_width(140.0))
                    .changed()
                {
                    change = Some(("Rename marker", Some(("marker name", m.id))));
                }
                if ui
                    .add(
                        egui::DragValue::new(&mut m.t)
                            .speed(0.05)
                            .range(0.0..=f64::MAX)
                            .suffix(" s"),
                    )
                    .changed()
                {
                    change = Some(("Move marker", Some(("marker time", m.id))));
                }
                if ui
                    .small_button("Delete")
                    .on_hover_text("Delete marker")
                    .clicked()
                {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.doc.markers.remove(i);
            change = Some(("Delete marker", None));
        }
        if let Some((label, gesture)) = change {
            self.edited(label, gesture);
        }
        if let Some(t) = jump {
            self.seek(t);
        }
    }
}

/// The Record Stage toggle, with the take's count while one runs. In the
/// Timeline tab's transport and in the Stage tab.
pub fn record_button(ui: &mut Ui, engine: &mut Session) {
    let recording = engine.timeline_report().recording;
    let mut on = recording.is_some();
    if crate::icons::toggle(
        ui,
        crate::icons::Icon::Record,
        &mut on,
        "Record Stage",
        "Record Stage: starts the timeline and keeps what each layer of every deck plays as \
         keys on its Target, from the playhead on (also a layer whose Target follows a \
         channel), and every move of a deck's fader (crossfader, master, levels) from the \
         moment you move it. Click again, or Stop, to end the take (one undo step). Keys \
         already in a recorded stretch are replaced",
    )
    .changed()
    {
        engine.transport(TransportCommand::RecordStage(on));
    }
    if let Some(r) = recording {
        let launches = match r.launches {
            1 => "1 clip change".to_owned(),
            n => format!("{n} clip changes"),
        };
        let faders = match r.faders {
            0 => String::new(),
            1 => ", 1 fader".to_owned(),
            n => format!(", {n} faders"),
        };
        ui.colored_label(
            crate::theme::Theme::of(ui).error_text,
            format!("recording · {launches}{faders}"),
        );
    }
}

/// The value a new key takes: what the parameter shows now (a live value
/// if one is set, else the stored one).
fn current_value(engine: &Session, node: NodeId, param: &str, comp: Option<usize>) -> f64 {
    let v = engine
        .live_value(node, param)
        .or_else(|| engine.network().param_value(engine.registry(), node, param));
    let v = match (v, comp) {
        (Some(v), Some(c)) => v.get(c),
        (v, None) => v,
        _ => None,
    };
    v.and_then(|v| match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        v => v.as_f64(),
    })
    .unwrap_or(0.0)
}

/// `t` on the nearest frame.
fn snap(t: f64, fps: f64) -> f64 {
    (t * fps).round() / fps
}

/// `m:ss` or `m:ss.s` for ruler labels.
fn clock(t: f64) -> String {
    let m = (t / 60.0).floor();
    let s = t - m * 60.0;
    if (s - s.round()).abs() < 1e-6 {
        format!("{m}:{:02}", s.round() as i64)
    } else {
        format!("{m}:{s:04.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruler_labels_and_snapping() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(75.0), "1:15");
        assert_eq!(clock(2.5), "0:02.5");
        assert_eq!(snap(1.0 / 60.0 + 0.003, 60.0), 1.0 / 60.0);
    }

    /// PRD A98: a set played on the Stage while Record Stage is on becomes
    /// step keys on the layer's Target, as one undo step, and the timeline
    /// then plays the same clips in the same frames with nobody launching.
    /// The take runs on past the timeline's end.
    #[test]
    fn a_recorded_set_plays_back_as_it_was_played() {
        use crate::stage::tests::{deck, press};
        use crate::stage_run::StageCommand;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        // One layer playing clip 0; clip 1 is a two-beat one-shot, and
        // without a clock a beat is half a second.
        let (_, layer) = deck(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.timeline = Some(TimelineDoc {
            length: 2.0,
            ..TimelineDoc::default()
        });
        let mut h = MetaHistory::default();
        h.follow(state.opened, &state.meta.mappings);
        let mut panel = TimelinePanel::default();
        // One app frame, 64 to the second (so that times add up exactly):
        // the tab's part, then the show's. Gives the playhead and what
        // the layer plays.
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory,
                     f: u32| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
            e.cook_frame_with(None, &[], f64::from(f) / 64.0).unwrap();
            let plays = e.engine().param_number(layer, "target", true).unwrap();
            (e.timeline_report().transport.time(), plays)
        };
        frame(&mut panel, &mut e, &mut state, &mut h, 0);
        assert_eq!(e.timeline_report().recording, None);
        assert!(!e.taking());

        // The set: clip 3 at 0.5 s, the one-shot at 1 s (back to 3 at
        // 2 s), stop at 2.5 s; the take ends at 3 s.
        e.transport(TransportCommand::RecordStage(true));
        assert!(e.taking(), "asked for, before the show says so");
        let mut performed = Vec::new();
        for f in 0..=192 {
            match f {
                32 => press(&mut e, layer, 3),
                64 => press(&mut e, layer, 1),
                160 => e.stage(StageCommand::Stop { layer }),
                _ => {}
            }
            performed.push(frame(&mut panel, &mut e, &mut state, &mut h, 64 + f));
        }
        let recording = e.timeline_report().recording.expect("a take runs");
        assert_eq!(recording.span, Some((0.0, 3.0)), "past the timeline's end");
        assert_eq!(recording.launches, 4);
        assert_eq!(state.meta.timeline.as_ref().unwrap().tracks.len(), 0);
        e.transport(TransportCommand::RecordStage(false));
        assert!(e.taking(), "until the show has ended it");
        // The take ends in the show's frame; the tab writes it at its next.
        frame(&mut panel, &mut e, &mut state, &mut h, 257);
        assert!(!e.taking());
        frame(&mut panel, &mut e, &mut state, &mut h, 258);
        assert_eq!(e.timeline_report().recording, None);
        let doc = state.meta.timeline.clone().expect("the take was written");
        let keys: Vec<(f64, f64)> = doc
            .track(layer, "target", None)
            .expect("the layer's track")
            .keys
            .iter()
            .map(|k| (k.t, k.v))
            .collect();
        assert_eq!(
            keys,
            [(0.0, 0.0), (0.5, 3.0), (1.0, 1.0), (2.0, 3.0), (2.5, -1.0)]
        );
        assert_eq!(doc.tracks.len(), 1);
        assert_eq!(doc.length, 3.0, "the timeline grew to hold the take");
        assert_eq!(h.labels(Some(&e)).0, Some("Record Stage"));
        assert!(state.dirty(&e));

        // Stop gives the layer back; then the timeline plays the set.
        e.transport(TransportCommand::Stop);
        frame(&mut panel, &mut e, &mut state, &mut h, 259);
        e.transport(TransportCommand::Toggle);
        for (f, was) in performed.iter().enumerate() {
            let now = frame(&mut panel, &mut e, &mut state, &mut h, 320 + f as u32);
            assert_eq!(now, *was, "frame {f} of the playback");
        }

        // One undo step, there and back.
        assert!(h.undo(&mut e, &mut state));
        frame(&mut panel, &mut e, &mut state, &mut h, 600);
        assert!(panel.doc.tracks.is_empty());
        assert_eq!(panel.doc.length, 2.0);
        assert!(h.redo(&mut e, &mut state));
        frame(&mut panel, &mut e, &mut state, &mut h, 601);
        assert_eq!(Some(&panel.doc), Some(&doc));
    }

    /// PRD A103: a layer whose Target follows a channel is recorded as the
    /// slot it played, at the frame the channel chose it. Played back, the
    /// track holds the layer whatever the channel says by then, and Stop
    /// gives the layer back to its channel.
    #[test]
    fn a_channel_s_choice_is_recorded_and_played_back() {
        use crate::stage::tests::{deck, node};
        use lsr_core::graph::{Edit, Param};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        // A Slider from 0 to 3 picks the layer's clip.
        let (_, layer) = deck(&mut e);
        let pick = node(
            &mut e,
            "cmp.slider",
            "pick",
            &[("max", serde_json::json!(3.0))],
        );
        let bound = Edit::SetParam {
            node: layer,
            param: "target".into(),
            value: Some(Param::bound(serde_json::json!(0), pick, "slider")),
        };
        e.edit("bind", [bound]).unwrap();
        let set = |e: &mut Session, v: f64| {
            let edit = Edit::SetParam {
                node: pick,
                param: "value".into(),
                value: Some(Param::constant(serde_json::json!(v))),
            };
            e.edit("pick", [edit]).unwrap();
        };
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.timeline = Some(TimelineDoc {
            length: 2.0,
            ..TimelineDoc::default()
        });
        let mut h = MetaHistory::default();
        h.follow(state.opened, &state.meta.mappings);
        let mut panel = TimelinePanel::default();
        // One app frame, 64 to the second: gives the playhead and the
        // slot the layer plays.
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory,
                     f: u32| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
            e.cook_frame_with(None, &[], f64::from(f) / 64.0).unwrap();
            let target = e.engine().param_number(layer, "target", true).unwrap();
            (
                e.timeline_report().transport.time(),
                lsr_stage::played(target),
            )
        };
        frame(&mut panel, &mut e, &mut state, &mut h, 0);

        // The take: the Slider goes to 2.4 at 0.5 s (clip 2), to 1.6 at
        // 0.75 s (still clip 2) and to 0.6 at 1.5 s (clip 1); 2 s long.
        e.transport(TransportCommand::RecordStage(true));
        let mut performed = Vec::new();
        for f in 0..=128 {
            match f {
                32 => set(&mut e, 2.4),
                48 => set(&mut e, 1.6),
                96 => set(&mut e, 0.6),
                _ => {}
            }
            performed.push(frame(&mut panel, &mut e, &mut state, &mut h, 64 + f));
        }
        assert_eq!(performed[31], (31.0 / 64.0, 0.0));
        assert_eq!(performed[32], (0.5, 2.0), "the layer follows in the frame");
        assert_eq!(performed[128], (2.0, 1.0));
        let recording = e.timeline_report().recording.expect("a take runs");
        assert_eq!(recording.launches, 2, "a move within a slot is none");
        e.transport(TransportCommand::RecordStage(false));
        frame(&mut panel, &mut e, &mut state, &mut h, 193);
        frame(&mut panel, &mut e, &mut state, &mut h, 194);
        let doc = state.meta.timeline.clone().expect("the take was written");
        let keys: Vec<(f64, f64)> = doc
            .track(layer, "target", None)
            .expect("the layer's track")
            .keys
            .iter()
            .map(|k| (k.t, k.v))
            .collect();
        assert_eq!(
            keys,
            [(0.0, 0.0), (0.5, 2.0), (1.5, 1.0)],
            "slots, at the frames the channel chose them"
        );

        // Stopped, the layer is its channel's; playing, the track's.
        e.transport(TransportCommand::Stop);
        set(&mut e, 3.0);
        let stopped = frame(&mut panel, &mut e, &mut state, &mut h, 195);
        assert_eq!(stopped.1, 3.0, "the channel has the layer");
        e.transport(TransportCommand::Toggle);
        for (f, was) in performed.iter().enumerate() {
            let now = frame(&mut panel, &mut e, &mut state, &mut h, 256 + f as u32);
            assert_eq!(now, *was, "frame {f} of the playback");
        }
        e.transport(TransportCommand::Stop);
        let stopped = frame(&mut panel, &mut e, &mut state, &mut h, 400);
        assert_eq!(stopped.1, 3.0, "and has it back after Stop");
    }

    /// PRD A103: a take reads every deck of the project, not only the one
    /// the Stage shows: what a layer of another deck plays, once it
    /// changes, and a fader of that deck once it is moved.
    #[test]
    fn a_take_reads_every_deck() {
        use crate::stage::tests::{deck, node, press, wire};
        use lsr_core::graph::{Edit, Param};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, layer) = deck(&mut e);
        let other = node(&mut e, "img.mixer", "other", &[]);
        let second = node(
            &mut e,
            "img.layer",
            "second",
            &[("target", serde_json::json!(0))],
        );
        wire(&mut e, second, other, "layer0");
        let idle = node(
            &mut e,
            "img.layer",
            "idle",
            &[("target", serde_json::json!(1))],
        );
        wire(&mut e, idle, other, "layer1");
        let shown = lsr_stage::Stage::read(e.network(), e.registry())
            .deck()
            .map(|d| d.mixer);
        assert_eq!(shown, Some(mixer), "the Stage shows the first deck");
        let set = |e: &mut Session, node: NodeId, param: &str, v: serde_json::Value| {
            let edit = Edit::SetParam {
                node,
                param: param.into(),
                value: Some(Param::constant(v)),
            };
            e.edit("set", [edit]).unwrap();
        };
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.timeline = Some(TimelineDoc {
            length: 2.0,
            fps: 64.0,
            ..TimelineDoc::default()
        });
        let mut h = MetaHistory::default();
        h.follow(state.opened, &state.meta.mappings);
        let mut panel = TimelinePanel::default();
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory,
                     f: u32| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
            e.cook_frame_with(None, &[], f64::from(f) / 64.0).unwrap();
        };
        frame(&mut panel, &mut e, &mut state, &mut h, 0);

        // At 0.5 s a clip is launched on the Stage's deck and the other
        // deck's layer is set to clip 2 (as the agent or the Parameters
        // panel sets it); at 1 s the other deck's crossfader is moved.
        e.transport(TransportCommand::RecordStage(true));
        for f in 0..=96 {
            match f {
                32 => {
                    press(&mut e, layer, 3);
                    set(&mut e, second, "target", serde_json::json!(2));
                }
                64 => set(&mut e, other, "crossfader", serde_json::json!(0.75)),
                _ => {}
            }
            frame(&mut panel, &mut e, &mut state, &mut h, 64 + f);
        }
        let recording = e.timeline_report().recording.expect("a take runs");
        assert_eq!((recording.launches, recording.faders), (2, 1));
        e.transport(TransportCommand::RecordStage(false));
        frame(&mut panel, &mut e, &mut state, &mut h, 161);
        frame(&mut panel, &mut e, &mut state, &mut h, 162);
        let doc = state.meta.timeline.clone().expect("the take was written");
        let keys = |node: NodeId, param: &str| -> Option<Vec<(f64, f64)>> {
            let track = doc.track(node, param, None)?;
            Some(track.keys.iter().map(|k| (k.t, k.v)).collect())
        };
        assert_eq!(
            keys(layer, "target").unwrap(),
            [(0.0, 0.0), (0.5, 3.0)],
            "the Stage's deck"
        );
        assert_eq!(
            keys(second, "target").unwrap(),
            [(0.0, 0.0), (0.5, 2.0)],
            "the other deck's layer"
        );
        assert_eq!(
            keys(other, "crossfader").unwrap(),
            [(63.0 / 64.0, 0.5), (1.0, 0.75), (1.5, 0.75)],
            "the other deck's crossfader, from the frame before the move"
        );
        assert_eq!(
            keys(idle, "target"),
            None,
            "a layer of another deck that played one clip all through"
        );
        assert_eq!(keys(mixer, "crossfader"), None, "a fader nobody moved");
        assert_eq!(keys(other, "master"), None);
    }

    /// PRD A100: in a take, a fader is recorded from the moment a hand
    /// moves it (an edit of its value, as the Stage tab makes one, or a
    /// mapped controller), and from then on the timeline keeps off it. A
    /// fader nobody moves plays its track on and keeps it. The timeline
    /// then plays the faders as they were moved.
    #[test]
    fn a_recorded_fade_plays_back_as_it_was_played() {
        use crate::stage::tests::deck;
        use lsr_core::graph::{Edit, Param};
        use lsr_format::mappings::{Source, Target};
        use lsr_format::timeline::Key;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, _) = deck(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        // The timeline fades the master out over 4 s and crosses the
        // crossfader over in 2 s. 64 frames a second, so times add up.
        let mut doc = TimelineDoc {
            length: 4.0,
            fps: 64.0,
            ..TimelineDoc::default()
        };
        let master = doc.track_mut(mixer, "master", None);
        master.keys.extend([Key::new(0.0, 1.0), Key::new(4.0, 0.0)]);
        let crossfader = doc.track_mut(mixer, "crossfader", None);
        crossfader
            .keys
            .extend([Key::new(0.0, 0.0), Key::new(2.0, 1.0)]);
        state.meta.timeline = Some(doc.clone());
        // A controller on the layer's level.
        state.meta.mappings.add(
            Source::Osc {
                address: "/level".into(),
                arg: 0,
            },
            Target {
                node: mixer,
                param: "opacity0".into(),
                component: None,
            },
            [0.0, 1.0],
        );
        // And one on the crossfader, moved before the take and not in it.
        state.meta.mappings.add(
            Source::Osc {
                address: "/x".into(),
                arg: 0,
            },
            Target {
                node: mixer,
                param: "crossfader".into(),
                component: None,
            },
            [0.0, 1.0],
        );
        let maps = state.meta.mappings.clone();
        let mut control = crate::mappings::Control::new(false);
        crate::mappings::tests::sync(&mut control, &mut e, &maps);
        let mut h = MetaHistory::default();
        h.follow(state.opened, &state.meta.mappings);
        let mut panel = TimelinePanel::default();
        // One app frame; gives the playhead and what the master, the
        // crossfader and the layer's level are.
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory,
                     f: u32| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
            e.cook_frame_with(None, &[], f64::from(f) / 64.0).unwrap();
            let is = |p: &str| e.engine().param_number(mixer, p, true).unwrap();
            (
                e.timeline_report().transport.time(),
                [is("master"), is("crossfader"), is("opacity0")],
            )
        };
        let set_master = |e: &mut Session, v: f64| {
            let edit = Edit::SetParam {
                node: mixer,
                param: "master".into(),
                value: Some(Param::constant(serde_json::json!(v))),
            };
            e.edit("master", [edit]).unwrap();
        };
        frame(&mut panel, &mut e, &mut state, &mut h, 0);
        crate::mappings::tests::push(&control, "/x", 0.25);
        let before = frame(&mut panel, &mut e, &mut state, &mut h, 1);
        assert_eq!(before.1[1], 0.25, "the controller has the crossfader");

        // The take: the controller halves the level at 0.5 s; the master
        // is set to 0.2 at 1 s and to 0.6 at 1.5 s; it ends at 2 s.
        e.transport(TransportCommand::RecordStage(true));
        let mut performed = Vec::new();
        for f in 0..=128 {
            match f {
                32 => crate::mappings::tests::push(&control, "/level", 0.5),
                64 => set_master(&mut e, 0.2),
                96 => set_master(&mut e, 0.6),
                _ => {}
            }
            performed.push(frame(&mut panel, &mut e, &mut state, &mut h, 64 + f));
        }
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        let at = |f: usize| performed[f].1;
        assert_eq!(performed[128].0, 2.0);
        assert!(
            close(at(63)[0], 1.0 - 63.0 / 256.0),
            "its track, until the hand comes"
        );
        assert_eq!(at(64)[0], 0.2, "the hand's value shows at once");
        assert_eq!(at(95)[0], 0.2, "and the track does not take it back");
        assert_eq!(at(128)[0], 0.6);
        // A controller that stands still is no hand, although its value
        // is under the track's.
        assert!(
            close(at(100)[1], 100.0 / 128.0),
            "nobody's: its track plays on"
        );
        assert_eq!((at(31)[2], at(32)[2], at(128)[2]), (1.0, 0.5, 0.5));
        let recording = e.timeline_report().recording.expect("a take runs");
        assert_eq!((recording.launches, recording.faders), (0, 2));

        e.transport(TransportCommand::RecordStage(false));
        frame(&mut panel, &mut e, &mut state, &mut h, 193);
        frame(&mut panel, &mut e, &mut state, &mut h, 194);
        let new = state.meta.timeline.clone().expect("the take was written");
        assert_eq!(h.labels(Some(&e)).0, Some("Record Stage"));
        let keys = |param: &str| -> Vec<(f64, f64)> {
            let track = new.track(mixer, param, None).expect("a track");
            track.keys.iter().map(|k| (k.t, k.v)).collect()
        };
        assert_eq!(keys("crossfader"), [(0.0, 0.0), (2.0, 1.0)], "as it was");
        let back = 2.0 + 1.0 / 64.0;
        let want = [
            (0.0, 1.0),
            // The fade as it was up to the frame before the hand.
            (63.0 / 64.0, 1.0 - 63.0 / 256.0),
            (1.0, 0.2),
            (95.0 / 64.0, 0.2),
            (1.5, 0.6),
            (2.0, 0.6),
            // And again from one frame after the take.
            (back, 1.0 - back / 4.0),
            (4.0, 0.0),
        ];
        let got = keys("master");
        assert_eq!(got.len(), want.len(), "{got:?}");
        for (g, w) in got.iter().zip(&want) {
            assert!(close(g.0, w.0) && close(g.1, w.1), "{g:?} for {w:?}");
        }
        assert_eq!(
            keys("opacity0"),
            [(31.0 / 64.0, 1.0), (0.5, 0.5), (2.0, 0.5)],
            "the controller's move; a track with no keys keeps the last value"
        );

        // The timeline plays the faders as they were moved.
        e.transport(TransportCommand::Stop);
        frame(&mut panel, &mut e, &mut state, &mut h, 195);
        e.transport(TransportCommand::Toggle);
        for (f, was) in performed.iter().enumerate() {
            let now = frame(&mut panel, &mut e, &mut state, &mut h, 256 + f as u32);
            assert_eq!(now.0, was.0, "frame {f} of the playback");
            for i in 0..3 {
                assert!(close(now.1[i], was.1[i]), "frame {f}: {now:?} for {was:?}");
            }
        }
        // After the take's stretch the master is its old fade again.
        let after = frame(&mut panel, &mut e, &mut state, &mut h, 256 + 129 + 63);
        assert!(close(after.1[0], 1.0 - after.0 / 4.0), "{after:?}");

        // One undo step.
        assert!(h.undo(&mut e, &mut state));
        frame(&mut panel, &mut e, &mut state, &mut h, 600);
        assert_eq!(Some(&panel.doc), Some(&doc));
    }

    /// What the timeline does itself in a take is no hand on a fader: its
    /// document replaced under the take (an edit in the tab, an undo: the
    /// player lets go of every value for a moment), and a cue that sets a
    /// fader. Nothing is recorded, and the faders' tracks stay.
    #[test]
    fn the_timeline_s_own_doing_is_not_recorded_as_a_hand() {
        use crate::stage::tests::deck;
        use lsr_format::timeline::{Cue, CueAction, Key};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (mixer, _) = deck(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        let mut doc = TimelineDoc {
            length: 4.0,
            fps: 64.0,
            ..TimelineDoc::default()
        };
        let crossfader = doc.track_mut(mixer, "crossfader", None);
        crossfader
            .keys
            .extend([Key::new(0.0, 0.0), Key::new(2.0, 1.0)]);
        doc.cues.push(Cue {
            id: 1,
            name: "dim".into(),
            t: Some(0.5),
            when: None,
            actions: vec![CueAction::Set {
                node: mixer,
                param: "master".into(),
                value: serde_json::json!(0.3),
            }],
        });
        state.meta.timeline = Some(doc.clone());
        let mut h = MetaHistory::default();
        h.follow(state.opened, &state.meta.mappings);
        let mut panel = TimelinePanel::default();
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory,
                     f: u32| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
            e.cook_frame_with(None, &[], f64::from(f) / 64.0).unwrap();
            let is = |p: &str| e.engine().param_number(mixer, p, true).unwrap();
            [is("master"), is("crossfader")]
        };
        frame(&mut panel, &mut e, &mut state, &mut h, 0);
        e.transport(TransportCommand::RecordStage(true));
        let mut played = Vec::new();
        for f in 0..=128 {
            if f == 80 {
                // The same document again, as an edit in the tab sends it.
                e.set_timeline(doc.clone(), false);
            }
            played.push(frame(&mut panel, &mut e, &mut state, &mut h, 64 + f));
        }
        assert_eq!(played[30][0], 1.0);
        assert_eq!(played[40][0], 0.3, "the cue set the master");
        for f in [79, 80, 81, 100] {
            let want = f64::from(f) / 128.0;
            assert!(
                (played[f as usize][1] - want).abs() < 1e-6,
                "frame {f}: the crossfader's track plays on"
            );
        }
        let recording = e.timeline_report().recording.expect("a take runs");
        assert_eq!(recording.faders, 0, "nobody moved a fader");
        e.transport(TransportCommand::RecordStage(false));
        frame(&mut panel, &mut e, &mut state, &mut h, 193);
        frame(&mut panel, &mut e, &mut state, &mut h, 194);
        let now = state.meta.timeline.as_ref().unwrap();
        // The take wrote what the layer played, and no fader.
        assert!(now.track(mixer, "master", None).is_none());
        assert_eq!(
            now.track(mixer, "crossfader", None),
            doc.track(mixer, "crossfader", None),
            "its track is as it was"
        );
    }

    /// Stop ends a take. A take that leaves the timeline as it was is no
    /// undo step, and a take is a step of its own beside an edit made in
    /// the tab in the same frame.
    #[test]
    fn stop_ends_a_take_and_a_take_is_a_step_of_its_own() {
        use crate::stage::tests::{deck, press};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (_, layer) = deck(&mut e);
        let mut state = crate::project::ProjectState::untitled(e.network());
        let mut h = MetaHistory::default();
        h.follow(state.opened, &state.meta.mappings);
        let mut panel = TimelinePanel::default();
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory,
                     f: u32| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
            e.cook_frame_with(None, &[], f64::from(f) / 64.0).unwrap();
        };
        let keys = |state: &crate::project::ProjectState| -> Vec<(f64, f64)> {
            let doc = state.meta.timeline.as_ref().unwrap();
            let track = doc.track(layer, "target", None).unwrap();
            track.keys.iter().map(|k| (k.t, k.v)).collect()
        };
        frame(&mut panel, &mut e, &mut state, &mut h, 0);

        // A take with no launch, ended by Stop: the state at its start.
        e.transport(TransportCommand::RecordStage(true));
        for f in 1..=32 {
            frame(&mut panel, &mut e, &mut state, &mut h, f);
        }
        e.transport(TransportCommand::Stop);
        frame(&mut panel, &mut e, &mut state, &mut h, 33);
        frame(&mut panel, &mut e, &mut state, &mut h, 34);
        let report = e.timeline_report();
        assert_eq!(report.recording, None, "Stop ended the take");
        assert_eq!(report.transport.state(), PlayState::Stopped);
        assert_eq!(keys(&state), [(0.0, 0.0)]);
        assert_eq!(h.labels(Some(&e)).0, Some("Record Stage"));

        // An edit in the tab, then the same take again: nothing changes,
        // so the edit is still the last step.
        panel.doc.length = 30.0;
        panel.change = Some(("Timeline length", None));
        frame(&mut panel, &mut e, &mut state, &mut h, 35);
        let before = state.meta.timeline.clone();
        e.transport(TransportCommand::RecordStage(true));
        for f in 36..=68 {
            frame(&mut panel, &mut e, &mut state, &mut h, f);
        }
        e.transport(TransportCommand::RecordStage(false));
        frame(&mut panel, &mut e, &mut state, &mut h, 69);
        frame(&mut panel, &mut e, &mut state, &mut h, 70);
        assert_eq!(state.meta.timeline, before);
        assert_eq!(h.labels(Some(&e)).0, Some("Timeline length"));

        // A take arrives in the frame of an edit: two steps, the edit first.
        e.transport(TransportCommand::RecordStage(true));
        press(&mut e, layer, 3);
        for f in 71..=80 {
            frame(&mut panel, &mut e, &mut state, &mut h, f);
        }
        e.transport(TransportCommand::RecordStage(false));
        frame(&mut panel, &mut e, &mut state, &mut h, 81);
        panel.doc.length = 40.0;
        panel.change = Some(("Timeline length", None));
        frame(&mut panel, &mut e, &mut state, &mut h, 82);
        assert_eq!(h.labels(Some(&e)).0, Some("Record Stage"));
        // The launch, and after the stretch what the track played before.
        let recorded: Vec<f64> = keys(&state).iter().map(|k| k.1).collect();
        assert_eq!(recorded, [0.0, 3.0, 0.0]);
        assert!(h.undo(&mut e, &mut state));
        frame(&mut panel, &mut e, &mut state, &mut h, 83);
        assert_eq!(keys(&state), [(0.0, 0.0)], "the take alone is undone");
        assert_eq!(panel.doc.length, 40.0, "the edit stays");
        assert_eq!(h.labels(Some(&e)).0, Some("Timeline length"));
    }

    /// A cue that sets a parameter is one undo step in the document, and
    /// the engine's network follows it there and back (PRD A78).
    #[test]
    fn a_fired_cue_is_an_undo_step_in_the_document() {
        use lsr_core::graph::{Edit, Node};
        use lsr_format::timeline::{Cue, CueAction};
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let level = e.alloc_id();
        let node = Node::new(level, "img.level", "level1");
        e.edit("add", [Edit::AddNode { node }]).unwrap();
        let mut state = crate::project::ProjectState::untitled(e.network());
        state.meta.timeline = Some(TimelineDoc {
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
        });
        let mut h = MetaHistory::default();
        let mut panel = TimelinePanel::default();
        panel.frame(&mut e, &mut state.meta.timeline, state.opened, &mut h);
        let stored = |net: &lsr_core::graph::Network, e: &Session| {
            net.param_value(e.registry(), level, "brightness").cloned()
        };
        let before = stored(e.network(), &e);
        // Play is asked for here, the cue fires in the show's frame, and
        // the panel commits its edit at its next frame.
        panel.send.push(TransportCommand::Toggle);
        panel.frame(&mut e, &mut state.meta.timeline, state.opened, &mut h);
        e.cook_frame_with(None, &[], 0.0).unwrap();
        assert!(TimelinePanel::playing(&e));
        assert!(e.timeline_report().cues[0].fired);
        assert_eq!(stored(e.network(), &e), before, "not committed yet");
        panel.frame(&mut e, &mut state.meta.timeline, state.opened, &mut h);
        let dimmed = Some(serde_json::json!(0.25));
        assert_eq!(stored(e.network(), &e), dimmed, "the document");
        e.settle();
        assert_eq!(stored(e.engine().network(), &e), dimmed, "the engine");
        assert_eq!(e.history().undo_label(), Some("Cue Dim"));
        assert!(e.undo().unwrap());
        assert_eq!(stored(e.network(), &e), before);
        e.settle();
        assert_eq!(stored(e.engine().network(), &e), before);
    }

    /// A track and a cue on a Pack's promoted parameters play on the
    /// parameters inside that take them; the cue's edit is committed on
    /// the instance, as one step; a track on a parameter the Pack does not
    /// promote is said; and the track plays again once the instance,
    /// deleted, is brought back.
    #[test]
    fn tracks_and_cues_drive_promoted_parameters() {
        use lsr_core::graph::Edit;
        use lsr_format::timeline::{Cue, CueAction, Key};
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        crate::session::tests::with_example(&mut e, "pack-vignette.lasair");
        let v = e.network().node_by_name("vignette1").unwrap().id;
        let inside = |local: u64| lsr_core::pack::cooked_id(&[v], NodeId(local));
        let (curve, darken) = (inside(1), inside(2));
        let mut state = crate::project::ProjectState::untitled(e.network());
        let mut doc = TimelineDoc {
            length: 10.0,
            ..TimelineDoc::default()
        };
        doc.track_mut(v, "amount", None).keys = vec![Key::new(0.0, 0.25), Key::new(10.0, 0.25)];
        doc.track_mut(v, "nope", None).keys = vec![Key::new(0.0, 0.0)];
        doc.cues.push(Cue {
            id: 1,
            name: "Soft".into(),
            t: Some(0.0),
            when: None,
            actions: vec![CueAction::Set {
                node: v,
                param: "softness".into(),
                value: json!(2.0),
            }],
        });
        state.meta.timeline = Some(doc);
        let mut h = MetaHistory::default();
        let mut panel = TimelinePanel::default();
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory,
                     time: f64| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
            e.cook_frame_with(None, &[], time).unwrap();
        };
        frame(&mut panel, &mut e, &mut state, &mut h, 0.0);
        panel.send.push(TransportCommand::Toggle);
        frame(&mut panel, &mut e, &mut state, &mut h, 0.0);
        assert!(TimelinePanel::playing(&e));
        assert_eq!(e.live_values().get(darken, "opacity"), Some(&json!(0.25)));
        assert_eq!(e.live_value(v, "amount"), Some(&json!(0.25)));
        assert_eq!(
            e.timeline_problems(),
            ["track node 1 `nope`: vignette1 (a Pack) has no promoted parameter `nope`"]
        );
        // The cue fired in the show, on the parameter inside; the document
        // sets the promoted one.
        assert!(e.timeline_report().cues[0].fired);
        frame(&mut panel, &mut e, &mut state, &mut h, 0.1);
        let stored = |e: &Session| {
            e.network()
                .param_value(e.registry(), v, "softness")
                .cloned()
        };
        assert_eq!(stored(&e), Some(json!(2.0)));
        assert_eq!(e.history().undo_label(), Some("Cue Soft"));
        e.settle();
        let engine = e.engine();
        assert_eq!(
            engine
                .network()
                .param_value(engine.registry(), curve, "gamma"),
            Some(&json!(2.0)),
            "and the show follows the document"
        );

        // The show is given the timeline again when what it drives
        // changes: edited while the instance is gone it plays on nothing,
        // and once the instance is back it plays on it.
        e.edit("Delete", [Edit::RemoveNode { id: v }]).unwrap();
        panel.doc.length = 12.0;
        panel.edited("Timeline length", None);
        frame(&mut panel, &mut e, &mut state, &mut h, 0.2);
        assert_eq!(e.live_values().get(darken, "opacity"), None);
        assert!(e.undo().unwrap());
        frame(&mut panel, &mut e, &mut state, &mut h, 0.3);
        assert_eq!(e.live_values().get(darken, "opacity"), Some(&json!(0.25)));
    }

    /// A fired cue's edit is read by the timeline the show had when it
    /// fired: it names the instance's promoted parameter although the
    /// document changed before the edit was collected.
    #[test]
    fn a_fired_cue_names_the_parameter_it_was_written_for() {
        use lsr_core::graph::{Edit, Param};
        use lsr_format::timeline::{Cue, CueAction};
        use serde_json::json;
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        crate::session::tests::with_example(&mut e, "pack-vignette.lasair");
        let v = e.network().node_by_name("vignette1").unwrap().id;
        let doc = TimelineDoc {
            cues: vec![Cue {
                id: 1,
                name: "Soft".into(),
                t: Some(0.0),
                when: None,
                actions: vec![CueAction::Set {
                    node: v,
                    param: "softness".into(),
                    value: json!(2.0),
                }],
            }],
            ..TimelineDoc::default()
        };
        e.set_timeline(doc, true);
        e.transport(TransportCommand::Toggle);
        e.cook_frame_with(None, &[], 0.0).unwrap();
        e.edit("Delete", [Edit::RemoveNode { id: v }]).unwrap();
        assert_eq!(
            e.take_cue_edits(),
            [(
                "Cue Soft".to_owned(),
                vec![Edit::SetParam {
                    node: v,
                    param: "softness".into(),
                    value: Some(Param::constant(json!(2.0))),
                }]
            )]
        );
    }

    /// Panel edits reach the project as undo steps (a drag as one); undo
    /// and redo reach the panel, and undoing back to the saved state is
    /// clean again.
    #[test]
    fn undo_reaches_the_panel() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let mut state = crate::project::ProjectState::untitled(e.network());
        let mut h = MetaHistory::default();
        h.follow(state.opened, &state.meta.mappings);
        let mut panel = TimelinePanel::default();
        let frame = |panel: &mut TimelinePanel,
                     e: &mut Session,
                     state: &mut crate::project::ProjectState,
                     h: &mut MetaHistory| {
            panel.frame(e, &mut state.meta.timeline, state.opened, h);
        };
        frame(&mut panel, &mut e, &mut state, &mut h);
        assert_eq!(state.meta.timeline, None, "nothing written unedited");

        panel
            .doc
            .track_mut(NodeId(7), "gain", None)
            .set_key(1.0, 0.5);
        panel.edited("Add key", None);
        frame(&mut panel, &mut e, &mut state, &mut h);
        assert!(state.dirty(&e));
        let keyed = state.meta.timeline.clone();
        for len in [20.0, 30.0, 40.0] {
            panel.doc.length = len;
            panel.change = Some(("Timeline length", Some(("length", 0))));
            frame(&mut panel, &mut e, &mut state, &mut h);
        }
        h.seal();
        assert_eq!(h.labels(Some(&e)).0, Some("Timeline length"));

        assert!(h.undo(&mut e, &mut state));
        frame(&mut panel, &mut e, &mut state, &mut h);
        assert_eq!(state.meta.timeline, keyed, "the drag in one step");
        assert_eq!(Some(&panel.doc), keyed.as_ref(), "the panel follows");
        assert!(h.undo(&mut e, &mut state));
        frame(&mut panel, &mut e, &mut state, &mut h);
        assert!(panel.doc.tracks.is_empty());
        assert!(!state.dirty(&e), "back to the saved state");

        assert!(h.redo(&mut e, &mut state));
        assert!(h.redo(&mut e, &mut state));
        frame(&mut panel, &mut e, &mut state, &mut h);
        assert_eq!(panel.doc.length, 40.0);
        assert_eq!(panel.doc.tracks.len(), 1);
        // An edit after the restore builds on it.
        panel.doc.tracks.clear();
        panel.edited("Delete track", None);
        frame(&mut panel, &mut e, &mut state, &mut h);
        assert_eq!(state.meta.timeline.as_ref().unwrap().length, 40.0);
        assert!(state.meta.timeline.as_ref().unwrap().tracks.is_empty());
    }
}
