//! Parameter panel generated from the operator schema (FR-P2).
//!
//! Every change goes through the engine's history. Continuous gestures
//! (dragging a value, typing) are coalesced into one undo step, which is
//! sealed as soon as no parameter widget is being dragged or focused.
//!
//! Number, toggle, vector and colour parameters can follow an expression
//! (`=` button, PRD A22) or a channel: the native subset runs every frame
//! on the cook path, anything else in Python a frame late. One number
//! drives every component of a vector (a colour's red, green and blue); a
//! Python tuple, or a binding to a whole SIG node with enough channels,
//! drives them one each (PRD A66). Python ones run only once the
//! project's Python is allowed (docs/python-ops.md); until then the panel
//! says so. Errors show at the top of the panel,
//! with the operator's status line if it has one (e.g. Share Out's
//! published name).
//!
//! A Compute shader names its parameters itself (`#bind param`), which a
//! schema, being per type, cannot say: [`names`] finds them for one node.

use std::sync::Arc;

use crate::session::Session;
use egui::{DragValue, Ui};
use lsr_core::expr::ExprValue;
use lsr_core::graph::{ChannelRef, Edit, NodeId, Param};
use lsr_core::registry::WireType;
use lsr_core::registry::{ParamKind, ParamSchema};
use lsr_ops_img::compute::{self, Names};
use serde_json::{Value, json};

/// What [`names`] read last for a node, kept in egui's memory.
#[derive(Clone, Default)]
struct NamesRead {
    /// The project they were read in: node IDs start again with each.
    generation: u64,
    from_file: bool,
    /// The code, or the status line for a file.
    text: String,
    /// Of the last text that parsed.
    names: Option<Arc<Names>>,
}

/// The names the shader of `cooked` (a node of the cooked network) gives its
/// parameters; `None` for a node whose parameters have no names of their
/// own. Inline code is parsed here, once per version, so a node that does
/// not cook has its names too. A file is not read here, where the disk could
/// hold the window up: its names come with the status of the last program
/// that compiled. While the code has a mistake the last good names stay.
pub fn names(ctx: &egui::Context, engine: &Session, cooked: NodeId) -> Option<Arc<Names>> {
    let net = engine.cooked_network();
    if net.node(cooked)?.type_id != "img.compute" {
        return None;
    }
    let value = |param| {
        net.param_value(engine.registry(), cooked, param)
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let status = engine.status(cooked).unwrap_or_default();
    let generation = engine.generation();
    let from_file = !value("file").is_empty();
    let text = if from_file { status } else { value("code") };
    let id = egui::Id::unique(("lsr-param-names", cooked.0));
    let names = ctx.data_mut(|d| {
        let read = d.get_temp_mut_or_default::<NamesRead>(id);
        let same = read.generation == generation && read.from_file == from_file;
        if !same {
            *read = NamesRead {
                generation,
                from_file,
                ..Default::default()
            };
        }
        if !same || read.text != text {
            text.clone_into(&mut read.text);
            let new = if from_file {
                Some(compute::names_in_status(text))
            } else {
                // How large a buffer may be is for the compiler to say.
                compute::parse(text, u64::MAX).ok().map(|plan| plan.names())
            };
            if let Some(new) = new {
                read.names = Some(Arc::new(new));
            }
        }
        read.names.clone()
    });
    // Code that was wrong when first seen here: what still runs has names.
    Some(names.unwrap_or_else(|| Arc::new(compute::names_in_status(status))))
}

/// The label of `p` on a node with these [`names`]. Only what is shown:
/// projects, expressions and mappings keep the parameter's own name.
pub fn label<'a>(names: &'a Option<Arc<Names>>, p: &'a ParamSchema) -> &'a str {
    let slot = p
        .name
        .strip_prefix('p')
        .and_then(|n| n.parse::<usize>().ok());
    names
        .as_ref()
        .zip(slot)
        .and_then(|(names, n)| names.get(n.checked_sub(1)?)?.as_deref())
        .unwrap_or(&p.label)
}

/// Shows the parameters of `node`; returns an error message if an edit failed.
/// Right-clicking a label learns a MIDI/OSC mapping (`control`).
pub fn ui(
    ui: &mut Ui,
    engine: &mut Session,
    node: NodeId,
    control: &mut crate::mappings::Control,
    generated: &mut crate::generated::Generated,
) -> Option<String> {
    let Some(n) = engine.canvas().node(node) else {
        ui.weak("Select a node to edit its parameters.");
        return None;
    };
    let Some(schema) = engine.registry().get(&n.type_id).cloned() else {
        ui.weak(format!("Unknown operator type `{}`.", n.type_id));
        return None;
    };
    let name = n.name.clone();
    // A Pack node, or a node inside a Pack: its parameters cook in other
    // nodes than this one.
    let in_pack = engine.depth() > 0 || engine.packs().for_type(&n.type_id).is_some();
    // Results are read back under the node's ID in the cooked network.
    let cooked = engine.cooked_id(node);

    ui.horizontal(|ui| {
        ui.heading(&name);
        ui.weak(format!("{} · {}", schema.label, schema.type_id));
    });
    ui.label(&schema.summary);
    link_in(ui, &schema.summary);
    if let Some(e) = engine.error(cooked) {
        ui.colored_label(crate::theme::Theme::of(ui).error_text, e);
        link_in(ui, e);
        if e.contains(lsr_core::expr::PYTHON_NOT_ALLOWED) {
            ui.weak(
                "This Python expression came with the project, a paste, a merge or an agent and \
                 has not been allowed; until you allow it (File > Allow Python…) the parameter \
                 keeps its stored value, also after you edit it. Native \
                 expressions (time, frame, math, op()) always run.",
            );
        }
    }
    if let Some(status) = engine.status(cooked) {
        ui.label(status);
    }
    if let Some(st) = engine.stat(cooked) {
        ui.weak(format!(
            "cook {:.0} µs (avg {:.0} µs, budget {} µs) · {} cooks",
            st.last_us, st.avg_us, schema.cook_budget_us, st.cooks
        ));
    }
    if crate::generated::available(&schema.type_id)
        && ui
            .button("Generated WGSL…")
            .on_hover_text("The whole shader Lasair makes from this node's code")
            .clicked()
    {
        generated.open(engine, cooked);
    }
    ui.separator();

    let mut error = None;
    let mut active = false;
    // Whether this panel has a gesture open in the undo history. Only then
    // does it seal the history: sealing on every idle frame would cut a
    // drag in another view (a Stage crossfader, a warp point) into one
    // undo step per frame.
    let open_id = egui::Id::unique("lsr-params-open-gesture");
    let mut open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let was_open = open;
    let names = names(ui.ctx(), engine, cooked);
    egui::Grid::new(("lsr-params", node.0))
        .num_columns(4)
        .striped(true)
        .show(ui, |ui| {
            for p in &schema.params {
                if !shown(engine, node, p) {
                    continue;
                }
                let current = engine
                    .canvas()
                    .param_value(engine.registry(), node, &p.name)
                    .cloned()
                    .unwrap_or_else(|| p.default.clone());
                let overridden = engine
                    .canvas()
                    .node(node)
                    .is_some_and(|n| n.params.contains_key(&p.name));
                let bindable = p.kind.can_follow();
                let shown_label = label(&names, p);
                let label = ui.label(shown_label);
                let label = if shown_label == p.label {
                    label.on_hover_text(&p.help)
                } else {
                    label.on_hover_text(format!("{} (`{}`). {}", p.label, p.name, p.help))
                };
                // A mapping names a node of the project's own network.
                if engine.depth() == 0 {
                    control.param_label(&label, node, p);
                }
                // Channel export by drag (FR-P2): drop a channel (from the
                // channel viewer, or a wire dragged out of a SIG node) here.
                let dropped = if bindable {
                    if label.dnd_hover_payload::<ChannelRef>().is_some() {
                        ui.painter().rect_stroke(
                            label.rect.expand(2.0),
                            3.0,
                            egui::Stroke::new(1.5, ui.visuals().selection.stroke.color),
                            egui::StrokeKind::Outside,
                        );
                    }
                    label
                        .dnd_release_payload::<ChannelRef>()
                        .filter(|r| r.node != node)
                        .map(|r| (*r).clone())
                } else {
                    None
                };
                let bind = engine
                    .canvas()
                    .node(node)
                    .and_then(|n| n.params.get(&p.name))
                    .and_then(|p| p.bind.clone());
                let expr = engine
                    .canvas()
                    .node(node)
                    .and_then(|n| n.params.get(&p.name))
                    .and_then(|p| p.expr.clone());
                let mut set_expr: Option<Option<String>> = None;
                let new = match &bind {
                    _ if expr.is_some() => {
                        let live = engine.expression_value(cooked, &p.name);
                        let (changed, busy, toggled) =
                            expr_widget(ui, node, p, expr.as_deref().unwrap_or(""), live);
                        active |= busy;
                        if toggled {
                            set_expr = Some(None);
                        } else if let Some(text) = changed {
                            set_expr = Some(Some(text));
                        }
                        None
                    }
                    Some(b) => {
                        let src = engine
                            .canvas()
                            .node(b.node)
                            .map_or("?", |n| n.name.as_str());
                        let chan = if b.channel.is_empty() {
                            "first"
                        } else {
                            b.channel.as_str()
                        };
                        let shown = match &current {
                            // A vector or colour as its node reads it.
                            Value::Array(a) if p.kind.components().is_some() => Some(driven(
                                (0..a.len())
                                    .map(|i| engine.param_component(cooked, &p.name, i, true)),
                            )),
                            _ => engine
                                .channels(engine.cooked_id(b.node))
                                .and_then(|c| c.value(&b.channel))
                                .map(|v| format!("{v:.3}")),
                        };
                        let hover = match p.kind.components() {
                            Some(_) if b.channel.is_empty() => format!(
                                "Follows {src}: one channel per component when it has \
                                 enough, else its first channel for every component"
                            ),
                            _ => format!("Follows {src}:{chan}"),
                        };
                        match shown {
                            Some(v) => ui.label(v),
                            None => ui.weak("—"),
                        }
                        .on_hover_text(hover);
                        None
                    }
                    None => {
                        let (new, busy) = strip(ui, p.multiline, |ui| {
                                let out = widget(ui, p, &current);
                                if bindable
                                    && ui
                                        .small_button("=")
                                        .on_hover_text(
                                            "Follow an expression: time, frame, me.digits, \
                                             iteration (the pass of a loop), \
                                             op('name').par.x, op('name')['channel'], maths, \
                                             or any Python",
                                        )
                                        .clicked()
                                {
                                    set_expr = Some(Some(expr_seed(&current)));
                                }
                                out
                            });
                        active |= busy;
                        new
                    }
                };
                let rebind = bind_widget(ui, engine, node, p, bind.as_ref()).or(dropped.map(Some));
                let reset = ui
                    .add_enabled(overridden, egui::Button::new("reset").small())
                    .on_hover_text("Reset to default (and unbind)")
                    .clicked();
                ui.end_row();

                let edit = if let Some(expr) = set_expr {
                    Some(Edit::SetParam {
                        node,
                        param: p.name.clone(),
                        value: Some(Param {
                            value: current.clone(),
                            expr,
                            bind: None,
                        }),
                    })
                } else if reset {
                    Some(Edit::SetParam {
                        node,
                        param: p.name.clone(),
                        value: None,
                    })
                } else if let Some(rebind) = rebind {
                    let mut param = Param::constant(current.clone());
                    param.bind = rebind;
                    Some(Edit::SetParam {
                        node,
                        param: p.name.clone(),
                        value: Some(param),
                    })
                } else {
                    new.filter(|v| *v != current).map(|v| Edit::SetParam {
                        node,
                        param: p.name.clone(),
                        value: Some(Param::constant(v)),
                    })
                };
                if let Some(edit) = edit {
                    let key = format!("{node}:{}", p.name);
                    let label = format!("{name}.{}", p.name);
                    // Python the user writes here is theirs and runs
                    // (docs/python-ops.md), but only if what they edited was
                    // theirs too: one keystroke in a foreign expression or
                    // script does not allow the rest of it.
                    // A parameter of a Pack node, or of a node inside a
                    // Pack, cooks somewhere else (in every instance): there
                    // the same rule is kept by what the edit did to the
                    // list of Python that may not run.
                    let python = p.name == "code"
                        || matches!(&edit, Edit::SetParam { value: Some(v), .. } if v.expr.is_some());
                    let before =
                        (in_pack && python).then(|| crate::project::blocked_python(engine));
                    let ours = before.is_some()
                        || typed_items(engine, node, &p.name)
                            .iter()
                            .all(lsr_py::allow::allows);
                    let result = engine.edit_here_coalesced(&label, &key, [edit]);
                    open |= result.is_ok();
                    if result.is_ok() {
                        // A hand here wins over a controller (PRD A109).
                        engine.take_here(node, &p.name);
                    }
                    match (result, before) {
                        (Ok(()), Some(before)) => {
                            lsr_py::allow::allow(typed_since(
                                before,
                                crate::project::blocked_python(engine),
                            ));
                        }
                        (Ok(()), None) if ours => {
                            lsr_py::allow::allow(typed_items(engine, node, &p.name));
                        }
                        (Ok(()), None) => {}
                        (Err(e), _) => error = Some(e.to_string()),
                    }
                }
            }
        });
    if !schema.params.iter().any(|p| shown(engine, node, p)) {
        ui.weak("No parameters.");
    }
    if !active && open {
        engine.seal_history();
        open = false;
    }
    if open != was_open {
        ui.data_mut(|d| d.insert_temp(open_id, open));
    }
    error
}

/// Whether the panel has a row for `p`: one that Lasair sets itself
/// (`ParamSchema::internal`) has one only while the project sets it too,
/// so that it can be reset.
fn shown(engine: &Session, node: NodeId, p: &ParamSchema) -> bool {
    !p.internal
        || engine
            .canvas()
            .node(node)
            .is_some_and(|n| n.params.contains_key(&p.name))
}

/// The network Python of `node`'s `param` as it is now. What the user sets
/// in this panel is added to the allow-list (a direct action in the app,
/// unlike Python from a file, a paste, a merge or an agent) when what they
/// changed was already allowed or was not Python.
fn typed_items(engine: &Session, node: NodeId, param: &str) -> Vec<lsr_py::allow::Item> {
    let Some(n) = engine.canvas().node(node) else {
        return Vec::new();
    };
    lsr_py::allow::node_items(n, engine.registry())
        .into_iter()
        .filter(|i| match i {
            lsr_py::allow::Item::Expr { param: p, .. } => p == param,
            lsr_py::allow::Item::Script { .. } => param == "code",
        })
        .collect()
}

/// [`typed_items`] where the Python cooks in other nodes than the one
/// edited (Packs): the Python that may not run `after` the edit and was not
/// in the list `before` it is what the user typed. Nothing if the edit took
/// something off the list: then what they changed was not theirs.
fn typed_since(
    before: Vec<lsr_py::allow::Item>,
    after: Vec<lsr_py::allow::Item>,
) -> Vec<lsr_py::allow::Item> {
    if !before.iter().all(|i| after.contains(i)) {
        return Vec::new();
    }
    after.into_iter().filter(|i| !before.contains(i)).collect()
}

/// The starting text of a new expression: the current value (a vector's
/// first component, which the expression then gives every component).
fn expr_seed(current: &Value) -> String {
    match current {
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => a.first().map_or_else(|| "0".to_owned(), expr_seed),
        _ => "0".to_owned(),
    }
}

/// A driven vector's components for display: `(1.000, 0.500)`.
fn driven(components: impl Iterator<Item = Option<f64>>) -> String {
    let parts: Vec<String> = components
        .map(|c| c.map_or_else(|| "—".to_owned(), |v| format!("{v:.3}")))
        .collect();
    format!("({})", parts.join(", "))
}

/// An expression field. Returns the new text when committed (Enter or
/// leaving the field; Escape reverts), whether it is being edited, and
/// whether the `=` toggle was clicked to drop the expression.
fn expr_widget(
    ui: &mut Ui,
    node: NodeId,
    p: &ParamSchema,
    stored: &str,
    live: Option<ExprValue>,
) -> (Option<String>, bool, bool) {
    let id = egui::Id::unique(("lsr-expr-draft", node.0, &p.name));
    let mut s = ui
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| stored.to_owned());
    let mut toggled = false;
    let r = ui
        .horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut s)
                    .code_editor()
                    .desired_width(150.0),
            );
            match live {
                Some(v) => ui.weak(v.to_string()),
                None => ui.weak("—"),
            }
            .on_hover_text(if p.kind.components().is_some() {
                "The expression's current value: one number drives every component \
                 (a colour's red, green and blue); a Python tuple drives one each"
            } else {
                "The expression's current value"
            });
            toggled = ui
                .add(egui::Button::new("=").small().selected(true))
                .on_hover_text("Stop following the expression")
                .clicked();
            r
        })
        .inner;
    if r.has_focus() {
        ui.data_mut(|d| d.insert_temp(id, s));
        return (None, true, toggled);
    }
    ui.data_mut(|d| d.remove::<String>(id));
    let cancelled = ui.input(|i| i.key_pressed(egui::Key::Escape));
    let commit = r.lost_focus() && !cancelled && s != stored && !s.trim().is_empty();
    (commit.then_some(s), false, toggled)
}

/// Whether a whole-node binding to SIG node `sig` drives a vector of
/// `components` one channel per component: the node has at least as many
/// channels (else its first channel drives every component; see
/// `lsr_gpu::engine::Params::vec4`).
fn per_component(engine: &Session, sig: NodeId, components: Option<usize>) -> bool {
    components.is_some_and(|n| {
        n > 1
            && engine
                .channels(engine.cooked_id(sig))
                .is_some_and(|c| c.len() >= n)
    })
}

/// The channel-binding dropdown (FR-P2 channel export). Returns
/// `Some(new binding)` when the user changes it.
fn bind_widget(
    ui: &mut Ui,
    engine: &Session,
    node: NodeId,
    p: &ParamSchema,
    current: Option<&ChannelRef>,
) -> Option<Option<ChannelRef>> {
    if !p.kind.can_follow() {
        ui.label("");
        return None;
    }
    let components = p.kind.components();
    let vector = components.is_some();
    let net = engine.canvas();
    let label = |r: &ChannelRef| {
        let n = net.node(r.node).map_or("?", |n| n.name.as_str());
        if r.channel.is_empty() && per_component(engine, r.node, components) {
            format!("{n} (per component)")
        } else if r.channel.is_empty() {
            n.to_owned()
        } else {
            format!("{n}:{}", r.channel)
        }
    };
    let mut chosen = current.cloned();
    let text = current.map_or_else(|| "bind…".to_owned(), label);
    egui::ComboBox::from_id_salt(("lsr-bind", node.0, &p.name))
        .selected_text(text)
        .width(110.0)
        // Listed only while the menu is open: every SIG node's channels,
        // for each parameter, would otherwise be gathered every frame.
        .show_ui(ui, |ui| {
            let mut options: Vec<ChannelRef> = Vec::new();
            for n in net.nodes() {
                let is_sig = engine
                    .registry()
                    .get(&n.type_id)
                    .is_some_and(|s| s.outputs.iter().any(|o| o.wire == WireType::Sig));
                if !is_sig || n.id == node {
                    continue;
                }
                let channels = engine
                    .channels(engine.cooked_id(n.id))
                    .filter(|c| !c.is_empty());
                // A vector can follow the whole node: channel i drives component i.
                if vector || channels.is_none() {
                    options.push(ChannelRef {
                        node: n.id,
                        channel: String::new(),
                    });
                }
                if let Some(c) = channels {
                    options.extend(c.names().map(|ch| ChannelRef {
                        node: n.id,
                        channel: ch.to_owned(),
                    }));
                }
            }
            ui.selectable_value(&mut chosen, None, "none");
            for o in &options {
                ui.selectable_value(&mut chosen, Some(o.clone()), label(o));
            }
            if options.is_empty() {
                ui.weak("Add a SIG operator to bind to");
            }
        })
        .response
        .on_hover_text("Drive this parameter from a SIG channel");
    (chosen.as_ref() != current).then_some(chosen)
}

/// Widgets side by side in a grid cell. `ui.horizontal` starts one line high
/// in the middle of its row, so a `tall` widget would hang over the rows
/// below: it gets the row's whole height.
fn strip<R>(ui: &mut Ui, tall: bool, add: impl FnOnce(&mut Ui) -> R) -> R {
    if !tall {
        return ui.horizontal(add).inner;
    }
    let size = ui.available_size().max(ui.spacing().interact_size);
    let layout = egui::Layout::left_to_right(egui::Align::Min);
    ui.allocate_ui_with_layout(size, layout, add).inner
}

/// Draws the widget for one parameter. Returns the new value if the user
/// changed it, and whether the widget is mid-gesture (dragged or focused).
fn widget(ui: &mut Ui, p: &ParamSchema, v: &Value) -> (Option<Value>, bool) {
    let busy = |r: &egui::Response| r.dragged() || r.has_focus();
    match &p.kind {
        ParamKind::Float { min, max } => {
            let mut x = v.as_f64().unwrap_or(0.0);
            let lo = min.unwrap_or(f64::NEG_INFINITY);
            let hi = max.unwrap_or(f64::INFINITY);
            let speed = if lo.is_finite() && hi.is_finite() {
                (hi - lo) / 300.0
            } else {
                0.01
            };
            let r = ui.add(
                DragValue::new(&mut x)
                    .speed(speed)
                    .range(lo..=hi)
                    .max_decimals(4),
            );
            (r.changed().then(|| json!(x)), busy(&r))
        }
        ParamKind::Int { min, max } => {
            let mut x = v.as_i64().unwrap_or(0);
            let r = ui.add(
                DragValue::new(&mut x)
                    .speed(0.1)
                    .range(min.unwrap_or(i64::MIN)..=max.unwrap_or(i64::MAX)),
            );
            (r.changed().then(|| json!(x)), busy(&r))
        }
        ParamKind::Toggle => {
            let mut b = v.as_bool().unwrap_or(false);
            let r = ui.checkbox(&mut b, "");
            (r.changed().then(|| json!(b)), false)
        }
        ParamKind::Pulse => {
            let r = ui.button("Pulse");
            // Pulses become momentary events with the event system (M1);
            // until then a click toggles the stored value.
            (
                r.clicked().then(|| json!(!v.as_bool().unwrap_or(false))),
                false,
            )
        }
        ParamKind::Menu { options } => {
            let mut sel = v.as_str().unwrap_or_default().to_owned();
            let before = sel.clone();
            let r = egui::ComboBox::from_id_salt(&p.name)
                .selected_text(&sel)
                .show_ui(ui, |ui| {
                    for o in options {
                        ui.selectable_value(&mut sel, o.clone(), o);
                    }
                });
            ((sel != before).then(|| json!(sel)), r.response.has_focus())
        }
        ParamKind::Colour => {
            let mut c = [0f32; 4];
            for (o, x) in c.iter_mut().zip(v.as_array().into_iter().flatten()) {
                *o = x.as_f64().unwrap_or(0.0) as f32;
            }
            let r = ui.color_edit_button_rgba_unmultiplied(&mut c);
            let popup_open = egui::Popup::is_any_open(ui.ctx());
            (
                r.changed()
                    .then(|| json!(c.map(|x| (x as f64 * 1e4).round() / 1e4))),
                popup_open,
            )
        }
        ParamKind::Vec { n } => {
            let mut xs: Vec<f64> = (0..usize::from(*n))
                .map(|i| v.get(i).and_then(Value::as_f64).unwrap_or(0.0))
                .collect();
            let mut changed = false;
            let mut active = false;
            ui.horizontal(|ui| {
                for x in &mut xs {
                    let r = ui.add(DragValue::new(x).speed(0.01).max_decimals(4));
                    changed |= r.changed();
                    active |= busy(&r);
                }
            });
            (changed.then(|| json!(xs)), active)
        }
        ParamKind::String | ParamKind::Path => {
            // Text commits on Enter or focus loss, not per keystroke (a file
            // path would otherwise be opened once per character); Escape
            // reverts. The draft lives in egui's memory while editing.
            let id = ui.scope_id().with(("lsr-text-draft", &p.name));
            let stored = v.as_str().unwrap_or_default();
            let mut s = ui
                .data(|d| d.get_temp::<String>(id))
                .unwrap_or_else(|| stored.to_owned());
            let (r, picked) = strip(ui, p.multiline, |ui| {
                let r = if p.multiline {
                    // Enter adds a line; Ctrl/Cmd+Enter or leaving commits.
                    ui.add(
                        egui::TextEdit::multiline(&mut s)
                            .code_editor()
                            .desired_rows(4)
                            .desired_width(260.0),
                    )
                } else {
                    ui.add_sized([180.0, 18.0], egui::TextEdit::singleline(&mut s))
                };
                // Offered values (device names), listed in the background.
                let mut picked = None;
                if let Some(key) = &p.suggest {
                    ui.menu_button("…", |ui| {
                        ui.set_min_width(260.0);
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                        let options = crate::suggest::list(key);
                        if options.is_empty() {
                            ui.weak("Looking…");
                        }
                        for o in options {
                            let r = ui.selectable_label(o == stored, &o);
                            if r.clicked() {
                                picked = Some(o.clone());
                                ui.close();
                            }
                            r.on_hover_text(o);
                        }
                    })
                    .response
                    .on_hover_text("Choose from the available devices");
                }
                (r, picked)
            });
            if let Some(o) = picked {
                ui.data_mut(|d| d.remove::<String>(id));
                return (Some(json!(o)), false);
            }
            let submit = p.multiline
                && r.has_focus()
                && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Enter));
            if submit {
                r.surrender_focus();
                ui.data_mut(|d| d.remove::<String>(id));
                return ((s != stored).then(|| json!(s)), false);
            }
            if r.has_focus() {
                ui.data_mut(|d| d.insert_temp(id, s));
                (None, true)
            } else {
                ui.data_mut(|d| d.remove::<String>(id));
                let cancelled = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let commit = r.lost_focus() && !cancelled && s != stored;
                (commit.then(|| json!(s)), false)
            }
        }
    }
}

/// The first https address in `text`, without the sentence's full stop.
fn address(text: &str) -> Option<&str> {
    let from = &text[text.find("https://")?..];
    let end = from
        .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | ',' | '<' | '>'))
        .unwrap_or(from.len());
    Some(from[..end].trim_end_matches(['.', ':', ';']))
}

/// The address `text` names, as a link to the browser below it.
fn link_in(ui: &mut Ui, text: &str) {
    if let Some(url) = address(text)
        && ui.link(url).clicked()
    {
        crate::models_panel::open_url(url);
    }
}

#[cfg(test)]
mod tests {
    use lsr_core::graph::Node;

    use super::*;

    #[test]
    fn an_address_ends_where_the_sentence_does() {
        assert_eq!(address("No link here"), None);
        assert_eq!(
            address("Made by them, https://ndi.video. More"),
            Some("https://ndi.video")
        );
        assert_eq!(
            address("get it from https://ndi.link/A (docs/ndi.md)"),
            Some("https://ndi.link/A")
        );
        assert_eq!(address("(https://a.b/c)"), Some("https://a.b/c"));
    }

    /// A parameter Lasair sets itself has a row only while the project
    /// sets it too.
    #[test]
    fn an_internal_parameter_shows_only_when_the_project_sets_it() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let movie = e.alloc_id();
        e.edit(
            "add",
            [Edit::AddNode {
                node: Node::new(movie, "img.movie_in", "movie"),
            }],
        )
        .unwrap();
        let schema = e.registry().get("img.movie_in").unwrap().clone();
        let rows = |e: &Session| -> Vec<String> {
            let rows = schema.params.iter().filter(|p| shown(e, movie, p));
            rows.map(|p| p.name.clone()).collect()
        };
        assert_eq!(rows(&e).len(), schema.params.len() - 1);
        assert!(!rows(&e).contains(&"launched".to_owned()));
        let set = Edit::SetParam {
            node: movie,
            param: "launched".into(),
            value: Some(Param::constant(json!(2.0))),
        };
        e.edit("set", [set]).unwrap();
        assert!(rows(&e).contains(&"launched".to_owned()));
    }

    /// Inside a Pack the panel shows the values of the Pack's nodes, not of
    /// project nodes that have the same IDs.
    #[test]
    fn inside_a_pack_the_values_are_the_packs() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        crate::session::tests::with_example(&mut e, "pack-beat-flash.lasair");
        let flash = e.network().node_by_name("flash1").unwrap().id;
        assert!(e.enter(flash));
        // An expression no node of the project has, on a node inside.
        e.unlock_entered().unwrap();
        let clock = e.canvas().node_by_name("clock").unwrap().id;
        let schema = e.registry().get("sig.beat").unwrap().clone();
        let p = schema.params.iter().find(|p| p.kind.can_follow()).unwrap();
        e.edit_here(
            "set",
            [Edit::SetParam {
                node: clock,
                param: p.name.clone(),
                value: Some(Param {
                    value: p.default.clone(),
                    expr: Some("41 + 1".into()),
                    bind: None,
                }),
            }],
        )
        .unwrap();
        e.settle();
        let mut control = crate::mappings::Control::new(false);
        let mut generated = crate::generated::Generated::default();
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 2000.0),
            )),
            ..Default::default()
        };
        let mut texts = Vec::new();
        for _ in 0..2 {
            let mut out = ctx.run_ui(input(), |ui| {
                super::ui(ui, &mut e, clock, &mut control, &mut generated);
            });
            out.textures_delta.clear();
            texts = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
        }
        assert!(texts.iter().any(|t| t == "41 + 1"), "{texts:?}");
    }

    /// A drag in another view (here the Stage's crossfader) stays one undo
    /// step while the Parameters panel shows a node and nothing in it is
    /// being edited.
    #[test]
    fn an_idle_panel_does_not_cut_another_views_gesture() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let mixer = e.alloc_id();
        e.edit(
            "add",
            [Edit::AddNode {
                node: Node::new(mixer, "img.mixer", "deck"),
            }],
        )
        .unwrap();
        let mut control = crate::mappings::Control::new(false);
        let mut generated = crate::generated::Generated::default();
        let ctx = egui::Context::default();
        let key = format!("{mixer}:crossfader");
        for step in 1..=5 {
            let edit = Edit::SetParam {
                node: mixer,
                param: "crossfader".into(),
                value: Some(Param::constant(json!(f64::from(step) / 10.0))),
            };
            e.edit_coalesced("deck.crossfader", &key, [edit]).unwrap();
            ctx.run_ui(egui::RawInput::default(), |ui| {
                assert_eq!(
                    super::ui(ui, &mut e, mixer, &mut control, &mut generated),
                    None
                );
            })
            .textures_delta
            .clear();
        }
        assert_eq!(e.history().undo_label(), Some("deck.crossfader"));
        assert!(e.undo().unwrap());
        assert_eq!(
            e.history().undo_label(),
            Some("add"),
            "the drag was one step"
        );
    }

    /// Every text an egui pass drew.
    fn drawn(ctx: &egui::Context, mut f: impl FnMut(&mut Ui)) -> Vec<String> {
        fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.text().to_owned()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 1500.0),
            )),
            ..Default::default()
        };
        let mut out = Vec::new();
        let mut full = ctx.run_ui(input, &mut f);
        full.textures_delta.clear();
        for s in &full.shapes {
            texts(&s.shape, &mut out);
        }
        out
    }

    fn compute(e: &mut Session) -> NodeId {
        let node = e.alloc_id();
        let add = Edit::AddNode {
            node: Node::new(node, "img.compute", format!("sim{node}")),
        };
        e.edit("add", [add]).unwrap();
        node
    }

    fn set(e: &mut Session, node: NodeId, param: &str, value: &str) {
        let edit = Edit::SetParam {
            node,
            param: param.into(),
            value: Some(Param::constant(json!(value))),
        };
        e.edit("set", [edit]).unwrap();
    }

    /// The panel shows the names a Compute node's code gives its
    /// parameters, at once and without a cook, and keeps them while the
    /// code has a mistake; the parameters without one stay P1 to P8.
    #[test]
    fn a_compute_shaders_names_label_its_parameters() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let (node, other) = (compute(&mut e), compute(&mut e));
        let mut control = crate::mappings::Control::new(false);
        let mut generated = crate::generated::Generated::default();
        let ctx = egui::Context::default();
        let mut rows = |e: &mut Session, node| {
            // The second pass has the grid's sizes.
            let mut show = || {
                drawn(&ctx, |ui| {
                    super::ui(ui, e, node, &mut control, &mut generated);
                })
            };
            show();
            let mut rows = show();
            rows.retain(|t| ["rate", "speed", "P1", "P2", "P8"].contains(&t.as_str()));
            rows
        };
        assert_eq!(rows(&mut e, node), ["P1", "P2", "P8"]);
        let code = "#bind output dst\n#bind param p2 rate f32\nfn kernel(id: vec2u) {}\n";
        set(&mut e, node, "code", code);
        assert_eq!(rows(&mut e, node), ["P1", "rate", "P8"]);
        assert_eq!(
            rows(&mut e, other),
            ["P1", "P2", "P8"],
            "names are per node"
        );
        set(&mut e, node, "code", &code.replace("f32", "f33"));
        assert_eq!(rows(&mut e, node), ["P1", "rate", "P8"], "the last good");
        set(&mut e, node, "code", &code.replace("rate", "speed"));
        assert_eq!(rows(&mut e, node), ["P1", "speed", "P8"]);
    }

    /// The names of a shader in a file come with the program that runs.
    #[test]
    fn a_shader_files_names_come_from_the_running_program() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let file = std::env::temp_dir().join(format!("lsr-names-{}.wgsl", std::process::id()));
        let code = "#bind output dst\n#bind param p1 glow\n\
                    fn kernel(id: vec2u) { textureStore(dst, id, glow()); }\n";
        std::fs::write(&file, code).unwrap();
        let node = compute(&mut e);
        set(&mut e, node, "file", &file.to_string_lossy());
        let ctx = egui::Context::default();
        let p1 = e.registry().get("img.compute").unwrap().params[2].clone();
        assert_eq!(label(&names(&ctx, &e, node), &p1), "P1", "not compiled yet");
        let start = std::time::Instant::now();
        while e.status(node).is_none() && start.elapsed().as_secs() < 20 {
            e.run_frame(Some(node), &[], start.elapsed().as_secs_f64());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::remove_file(&file).unwrap();
        assert_eq!(label(&names(&ctx, &e, node), &p1), "glow");
    }

    /// A long script pushes the rows below it down.
    #[test]
    fn a_tall_editor_does_not_cover_the_next_rows() {
        let Some(mut e) = crate::project::tests::engine() else {
            return;
        };
        let node = compute(&mut e);
        let code = "#bind output dst\nfn kernel(id: vec2u) {}\n".to_owned() + &"// x\n".repeat(30);
        set(&mut e, node, "code", &code);
        let mut control = crate::mappings::Control::new(false);
        let mut generated = crate::generated::Generated::default();
        let ctx = egui::Context::default();
        let (mut code, mut file) = (egui::Rect::NOTHING, egui::Rect::NOTHING);
        // The first pass has no sizes yet.
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 1500.0),
                )),
                ..Default::default()
            };
            let mut full = ctx.run_ui(input, |ui| {
                super::ui(ui, &mut e, node, &mut control, &mut generated);
            });
            full.textures_delta.clear();
            for s in &full.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    match t.galley.text() {
                        "File" => file = t.visual_bounding_rect(),
                        s if s.starts_with("#bind") => code = t.visual_bounding_rect(),
                        _ => {}
                    }
                }
            }
        }
        assert!(code.height() > 300.0, "{code:?}");
        assert!(code.bottom() <= file.top(), "{code:?} {file:?}");
        assert!(file.top() - code.bottom() < 40.0, "{code:?} {file:?}");
    }
}
