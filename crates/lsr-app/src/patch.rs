//! The Patch editor (FR-P1): nodes, sockets and wires drawn over the canvas
//! and edited through the engine's undoable history.
//!
//! - Click a node to select it; Shift/Ctrl/Cmd-click adds or removes it
//!   from the selection; Shift-drag the background to box-select; Ctrl+A
//!   selects all. Drag a node to move the selection.
//! - Drag from an output socket (right side) to an input socket to wire.
//!   Right-click an input socket to disconnect it.
//! - Tab or double-click the background to search for an operator to add.
//! - C wraps the selection in a comment box (or adds one at the pointer).
//!   Drag a comment's title bar to move it with the nodes inside, drag its
//!   corner to resize, double-click the title bar to edit the text.
//! - Delete/Backspace removes the selection; Ctrl+C/X/V copy, cut and paste
//!   it through the system clipboard (as a JSON fragment); Ctrl+D
//!   duplicates it. Each of these is one undo step.
//!
//! Without a mouse (docs/accessibility.md): Tab moves keyboard focus to the
//! canvas (a ring shows it). Then the arrows select the nearest node or
//! comment in that direction; Shift+arrows move the selection
//! (Shift+Ctrl/Cmd+arrows further); W starts a wire from the selected
//! node's output (W again picks the next output), the arrows choose the
//! node to wire to, I its input, Enter connects and Esc cancels; D steps
//! through the selected node's wires and Delete disconnects the one shown;
//! Enter edits the selected comment's text; N adds an operator at the
//! centre; Delete removes the selection; F frames the patch. Nodes and
//! sockets are not tab stops, so Tab leaves the canvas in one press.
//!
//! Screen readers: the canvas is a list box and each visible node and
//! comment an option in it (name, operator, wires in and out, any error),
//! built only while AccessKit is active; the selected item is the active
//! descendant, so moving with the arrows is announced.
//!
//! Wire colours are colour-blind safe and each wire type has its own socket
//! shape (`crate::wires`); the View > Accessibility window can also label
//! every wire with its type. A node in error has a "!" mark as well as its
//! red outline. Colours come from `crate::theme` (dark or light).
//!
//! Drawing reads the engine immutably and queues edits, which are applied
//! after the frame's layout as undo steps.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::session::Session;
use egui::epaint::CubicBezierShape;
use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    UiBuilder, Vec2, accesskit,
};
use lsr_core::PlatformInfo;
use lsr_core::fragment::Fragment;
use lsr_core::graph::{Comment, CommentId, Edit, Endpoint, Network, Node, NodeId, Wire};
use lsr_core::registry::{OpFamily, OperatorSchema, Registry, WireType};

use crate::canvas::{View, paint_grid};
use crate::theme::Theme;
use crate::wires;

pub const NODE_W: f32 = 150.0;
pub const HEADER: f32 = 26.0;
pub const ROW: f32 = 18.0;
const SOCKET_R: f32 = 5.0;
/// Screen distance within which a wire drop snaps to an input socket.
const SNAP: f32 = 14.0;
const STATUS_FOR: Duration = Duration::from_secs(5);
/// Below this zoom, nodes and wires draw in a cheap, text-free form.
const LOD_ZOOM: f32 = 0.35;
/// Minimap size in screen points.
const MINIMAP: Vec2 = Vec2::new(180.0, 120.0);

/// The inputs node `id` shows, as indices into `schema.inputs`, in order
/// (PRD A108): every input, or for an operator whose inputs grow (a Panel),
/// the wired ones and the first free one.
pub fn shown_inputs(net: &Network, schema: &OperatorSchema, id: NodeId) -> Vec<usize> {
    let all = 0..schema.inputs.len();
    if !schema.grows {
        return all.collect();
    }
    let wired: BTreeSet<&str> = net.inputs_of(id).map(|(name, _)| name).collect();
    let mut free = true;
    all.filter(|&i| wired.contains(schema.inputs[i].name.as_str()) || std::mem::take(&mut free))
        .collect()
}

/// The row input `i` of node `id` is drawn in; `None`: it is not shown.
pub fn input_row(net: &Network, schema: &OperatorSchema, id: NodeId, i: usize) -> Option<usize> {
    if !schema.grows {
        return (i < schema.inputs.len()).then_some(i);
    }
    shown_inputs(net, schema, id).iter().position(|&s| s == i)
}

/// Size of node `id` in canvas units.
pub fn node_size(net: &Network, schema: &OperatorSchema, id: NodeId) -> Vec2 {
    let inputs = if schema.grows {
        shown_inputs(net, schema, id).len()
    } else {
        schema.inputs.len()
    };
    let rows = inputs.max(schema.outputs.len()).max(1) as f32;
    Vec2::new(NODE_W, HEADER + rows * ROW + 6.0)
}

/// Canvas position of input socket `i` of a node at `pos`.
pub fn input_pos(pos: Pos2, i: usize) -> Pos2 {
    pos + Vec2::new(0.0, HEADER + ROW * (i as f32 + 0.5))
}

/// Canvas position of output socket `i` of a node at `pos`.
pub fn output_pos(pos: Pos2, i: usize) -> Pos2 {
    pos + Vec2::new(NODE_W, HEADER + ROW * (i as f32 + 0.5))
}

/// Canvas units Shift+arrow moves the selection (Shift+Ctrl/Cmd: the big
/// step).
const KEY_STEP: f32 = 20.0;
const KEY_STEP_BIG: f32 = 100.0;

/// Centre of a node in canvas units.
fn node_centre(net: &Network, reg: &Registry, id: NodeId) -> Option<Pos2> {
    let n = net.node(id)?;
    let size = reg
        .get(&n.type_id)
        .map_or(Vec2::ZERO, |s| node_size(net, s, id));
    Some(Pos2::new(n.pos[0], n.pos[1]) + size * 0.5)
}

/// Something the arrows select: a node, or a comment by its title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Node(NodeId),
    Comment(CommentId),
}

/// Where the arrows measure a comment from: the middle of its title bar.
fn comment_anchor(c: &Comment) -> Pos2 {
    Pos2::new(c.pos[0] + c.size[0] * 0.5, c.pos[1] + COMMENT_HEADER * 0.5)
}

/// Every node and comment with the point the arrows measure it from.
fn items<'a>(net: &'a Network, reg: &'a Registry) -> impl Iterator<Item = (Item, Pos2)> + 'a {
    net.nodes()
        .filter_map(|n| Some((Item::Node(n.id), node_centre(net, reg, n.id)?)))
        .chain(
            net.comments()
                .map(|c| (Item::Comment(c.id), comment_anchor(c))),
        )
}

/// The wires at `node`, in the order D steps through them: its inputs in
/// the operator's input order, then its outputs in output order (each by
/// the node and input it feeds).
pub fn connections(net: &Network, reg: &Registry, node: NodeId) -> Vec<Wire> {
    let Some(schema) = net.node(node).and_then(|n| reg.get(&n.type_id)) else {
        return Vec::new();
    };
    let mut out: Vec<Wire> = schema
        .inputs
        .iter()
        .filter_map(|s| {
            net.inputs_of(node)
                .find(|(name, _)| *name == s.name)
                .map(|(_, src)| Wire::new(src.clone(), Endpoint::new(node, s.name.clone())))
        })
        .collect();
    let mut from: Vec<(usize, Wire)> = net
        .wires()
        .filter(|w| w.from.node == node)
        .map(|w| {
            let i = schema
                .outputs
                .iter()
                .position(|s| s.name == w.from.socket)
                .unwrap_or(usize::MAX);
            (i, w)
        })
        .collect();
    from.sort();
    out.extend(from.into_iter().map(|(_, w)| w));
    out
}

/// The wire after `current` in `list` (the first when `current` is not in
/// it), wrapping round; `None` for no wires.
pub fn next_connection(list: &[Wire], current: Option<&Wire>) -> Option<Wire> {
    let next = match current.and_then(|c| list.iter().position(|w| w == c)) {
        Some(i) => (i + 1) % list.len(),
        None => 0,
    };
    list.get(next).cloned()
}

/// What a screen reader says for a node: its name, operator, how many
/// wires come in and go out, then its error, warning and status line, if
/// any.
pub fn node_label(
    name: &str,
    operator: &str,
    wires_in: usize,
    wires_out: usize,
    error: Option<&str>,
    warning: Option<&str>,
    status: Option<&str>,
) -> String {
    let wires = |n: usize| if n == 1 { "wire" } else { "wires" };
    let mut s = format!(
        "{name}, {operator}, {wires_in} {} in, {wires_out} {} out",
        wires(wires_in),
        wires(wires_out)
    );
    if let Some(e) = error {
        s.push_str(". Error: ");
        s.push_str(e);
    }
    if let Some(w) = warning {
        s.push_str(". Warning: ");
        s.push_str(w);
    }
    if let Some(st) = status.filter(|st| !st.is_empty()) {
        s.push_str(". ");
        s.push_str(st);
    }
    s
}

/// The Unlock button and its tooltip, for the Packs it copies
/// ([`Session::unlocks`]).
fn unlock_text(packs: &[&lsr_core::pack::PackDef]) -> (String, String) {
    let around = &packs[..packs.len().saturating_sub(1)];
    let count = match around.len() {
        0 => {
            return (
                "Unlock".into(),
                "Give this instance its own editable copy of the Pack".into(),
            );
        }
        1 => "the Pack".into(),
        n => format!("{n} Packs"),
    };
    let names: Vec<&str> = around.iter().map(|def| def.display_label()).collect();
    (
        format!("Unlock this and {count} around it"),
        format!(
            "A locked Pack cannot change, so what is around this one gets its own editable copy \
             too: {}. Other instances of the locked Packs stay as they are.",
            names.join(", ")
        ),
    )
}

/// Nodes wholly inside `area` (canvas units): they move with a comment.
fn contained(net: &Network, reg: &Registry, area: Rect) -> BTreeSet<NodeId> {
    net.nodes()
        .filter(|n| {
            reg.get(&n.type_id).is_some_and(|s| {
                area.contains_rect(Rect::from_min_size(
                    Pos2::new(n.pos[0], n.pos[1]),
                    node_size(net, s, n.id),
                ))
            })
        })
        .map(|n| n.id)
        .collect()
}

/// The edits that move comment `c` and the `inside` nodes by `offset`.
fn comment_move(net: &Network, c: &Comment, offset: Vec2, inside: &BTreeSet<NodeId>) -> Vec<Edit> {
    let mut edits: Vec<Edit> = inside
        .iter()
        .filter_map(|id| net.node(*id))
        .map(|n| Edit::Move {
            node: n.id,
            pos: [(n.pos[0] + offset.x).round(), (n.pos[1] + offset.y).round()],
        })
        .collect();
    let mut comment = c.clone();
    comment.pos = [(c.pos[0] + offset.x).round(), (c.pos[1] + offset.y).round()];
    edits.push(Edit::UpdateComment { comment });
    edits
}

/// Whether `wire` is still in the network.
fn wire_exists(net: &Network, wire: &Wire) -> bool {
    net.inputs_of(wire.to.node)
        .any(|(name, src)| name == wire.to.socket && *src == wire.from)
}

/// What a screen reader says for a comment: "Comment: " and its title.
fn comment_label(text: &str) -> String {
    format!("Comment: {}", text.lines().next().unwrap_or(""))
}

/// The item whose centre is nearest `from` in direction `dir` (a unit
/// vector), favouring items near the line: the distance along it plus
/// twice the distance across. Items within 45° of the direction come
/// first; when there are none, any item ahead.
pub fn nearest_in_direction<T: Copy>(
    from: Pos2,
    dir: Vec2,
    nodes: impl IntoIterator<Item = (T, Pos2)>,
) -> Option<T> {
    // (in the cone, score): the cone sorts first.
    nodes
        .into_iter()
        .filter_map(|(id, c)| {
            let d = c - from;
            let along = d.dot(dir);
            let across = (d - dir * along).length();
            (along > 1.0).then_some(((across > along), along + 2.0 * across, id))
        })
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(_, _, id)| id)
}

/// Inputs of `to` that take output `output` of `from`: unconnected ones
/// first, then connected ones (connecting replaces their wire). Every
/// input when none has the type, so the engine can say why.
fn wire_inputs(
    net: &Network,
    reg: &Registry,
    from: NodeId,
    output: usize,
    to: NodeId,
) -> Vec<usize> {
    let (Some(f), Some(t)) = (net.node(from), net.node(to)) else {
        return Vec::new();
    };
    let (Some(fs), Some(ts)) = (reg.get(&f.type_id), reg.get(&t.type_id)) else {
        return Vec::new();
    };
    let Some(out) = fs.outputs.get(output) else {
        return Vec::new();
    };
    let connected: BTreeSet<&str> = net.inputs_of(to).map(|(n, _)| n).collect();
    let shown = shown_inputs(net, ts, to);
    let mut fit: Vec<usize> = shown
        .iter()
        .copied()
        .filter(|i| ts.inputs[*i].wire == out.wire)
        .collect();
    if fit.is_empty() {
        fit = shown;
    }
    fit.sort_by_key(|i| connected.contains(ts.inputs[*i].name.as_str()));
    fit
}

/// A wire being made with the keyboard (W): from output `output` of `from`
/// to input `input` of `target`, which the arrows choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyWire {
    from: NodeId,
    output: usize,
    target: Option<NodeId>,
    input: usize,
}

/// A wire chosen with D to disconnect: one of `node`'s [`connections`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyUnplug {
    node: NodeId,
    wire: Wire,
}

/// Matches operators against a search query: every word must appear in the
/// label, type ID or summary; label prefix matches rank first.
pub fn search<'a>(registry: &'a Registry, query: &str) -> Vec<&'a OperatorSchema> {
    let q = query.to_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut hits: Vec<(u8, &OperatorSchema)> = registry
        .iter()
        .filter_map(|op| {
            let label = op.label.to_lowercase();
            let hay = format!("{label} {} {}", op.type_id, op.summary.to_lowercase());
            if !words.iter().all(|w| hay.contains(w)) {
                return None;
            }
            // Exact label, then the whole query as typed at the start of the
            // label, inside it, then word matches.
            let q = q.trim();
            let rank = match words.first() {
                None => 2,
                _ if label == q => 0,
                _ if label.starts_with(q) => 1,
                _ if label.contains(q) => 2,
                Some(w) if label.starts_with(w) => 3,
                Some(w) if label.contains(w) => 4,
                _ => 5,
            };
            Some((rank, op))
        })
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
    hits.into_iter().map(|(_, op)| op).collect()
}

/// The add-operator popup's matches, in [`search`] order. Matching
/// lower-cases every operator, so it runs when the query or the operator
/// list changes, not every frame the popup is open.
#[derive(Debug)]
struct SearchHits {
    query: String,
    /// The registry's address and size and the engine revision when matched.
    key: (usize, usize, u64),
    type_ids: Vec<String>,
}

/// The type IDs matching `query`, from `cache` while it is still current.
fn cached_search<'c>(
    cache: &'c mut Option<SearchHits>,
    reg: &Registry,
    revision: u64,
    query: &str,
) -> &'c [String] {
    let key = (std::ptr::from_ref(reg) as usize, reg.len(), revision);
    if !cache
        .as_ref()
        .is_some_and(|c| c.key == key && c.query == query)
    {
        *cache = None;
    }
    &cache
        .get_or_insert_with(|| SearchHits {
            query: query.to_owned(),
            key,
            type_ids: search(reg, query)
                .into_iter()
                .map(|op| op.type_id.clone())
                .collect(),
        })
        .type_ids
}

#[derive(Debug)]
enum Drag {
    Node {
        id: NodeId,
        offset: Vec2,
    },
    Wire {
        from: NodeId,
        output: String,
        start: Pos2,
    },
    /// Box selection from `start` (screen).
    Select {
        start: Pos2,
    },
    /// Moving (with the nodes inside it) or resizing a comment box.
    Comment {
        id: CommentId,
        offset: Vec2,
        resize: bool,
        contained: BTreeSet<NodeId>,
    },
}

/// Text being edited in a comment box.
#[derive(Debug)]
struct CommentEdit {
    id: CommentId,
    text: String,
    /// Screen position of the editor.
    at: Pos2,
    focus: bool,
    /// Opened with Enter on the focused canvas: focus returns there after.
    from_keyboard: bool,
}

/// Height of a comment's title bar, in canvas units.
const COMMENT_HEADER: f32 = 26.0;
const MIN_COMMENT: Vec2 = Vec2::new(80.0, 40.0);

/// The allow-list items for the pasted copies (`new`, in the fragment's
/// order) of fragment nodes whose Python, exactly as copied, is already
/// allowed: the same content keeps running; nothing else is allowed.
fn copies_of_allowed(
    engine: &Session,
    fragment: &Fragment,
    new: &[NodeId],
) -> Vec<lsr_py::allow::Item> {
    use lsr_py::allow::Item;
    let mut out = Vec::new();
    let registry = engine.registry();
    for (n, id) in fragment.nodes.iter().zip(new.iter().copied()) {
        for item in lsr_py::allow::node_items(n, registry) {
            if !lsr_py::allow::allows(&item) {
                continue;
            }
            out.push(match item {
                Item::Expr { param, source, .. } => Item::Expr {
                    node: id,
                    param,
                    source,
                },
                Item::Script { code, .. } => Item::Script { node: id, code },
            });
        }
    }
    out
}

/// Canvas offset of pasted and duplicated nodes.
const PASTE_OFFSET: [f32; 2] = [30.0, 30.0];

#[derive(Debug)]
struct Search {
    query: String,
    /// Canvas position where the node will be placed.
    at: Pos2,
    /// Screen position of the popup.
    screen: Pos2,
    focus: bool,
    /// Opened with N on the focused canvas: focus returns there after.
    from_keyboard: bool,
    hits: Option<SearchHits>,
}

#[derive(Debug, Default)]
pub struct PatchEditor {
    pub view: View,
    /// The active node: shown in the viewer and parameter panel.
    pub selected: Option<NodeId>,
    /// Every selected node (contains `selected`).
    pub selection: BTreeSet<NodeId>,
    drag: Option<Drag>,
    search: Option<Search>,
    status: Option<(String, Instant)>,
    /// [`Session::scope_serial`] when the selection was last looked at
    /// ([`Self::follow_scope`]).
    scope: u64,
    /// Pack types the library has a newer version of, with that version
    /// (set by the app from the Palette): their nodes are marked.
    pub updates: BTreeMap<String, lsr_core::pack::Version>,
    selected_comment: Option<CommentId>,
    editing: Option<CommentEdit>,
    /// Frame the whole patch on the next draw (after opening a project).
    fit: bool,
    /// The canvas size it was last framed for.
    fitted: Vec2,
    /// Badge text, reused between nodes and frames (`crate::ai_badges`).
    badge: String,
    /// Draw each wire's type at its middle (a per-user setting).
    pub wire_labels: bool,
    key_wire: Option<KeyWire>,
    key_unplug: Option<KeyUnplug>,
}

impl PatchEditor {
    /// Frames the whole patch the next time the canvas is drawn.
    pub fn frame_all(mut self) -> Self {
        self.fit = true;
        self
    }

    /// Canvas bounds of every node and comment.
    fn bounds(engine: &Session) -> Option<Rect> {
        let net = engine.canvas();
        let nodes = net.nodes().filter_map(|n| {
            let schema = engine.registry().get(&n.type_id)?;
            Some(Rect::from_min_size(
                Pos2::new(n.pos[0], n.pos[1]),
                node_size(net, schema, n.id),
            ))
        });
        let comments = net.comments().map(|c| {
            Rect::from_min_size(
                Pos2::new(c.pos[0], c.pos[1]),
                Vec2::new(c.size[0], c.size[1]),
            )
        });
        nodes.chain(comments).reduce(|a, b| a.union(b))
    }

    pub fn with_selection(selected: Option<NodeId>) -> Self {
        Self {
            selected,
            selection: selected.into_iter().collect(),
            ..Default::default()
        }
    }

    /// Selects only `id` (or nothing).
    pub fn select_only(&mut self, id: Option<NodeId>) {
        self.selected = id;
        self.selection = id.into_iter().collect();
        self.selected_comment = None;
    }

    /// Adds `id` to the selection or removes it.
    fn toggle(&mut self, id: NodeId) {
        if self.selection.remove(&id) {
            if self.selected == Some(id) {
                self.selected = self.selection.iter().next_back().copied();
            }
        } else {
            self.selection.insert(id);
            self.selected = Some(id);
        }
    }

    /// Edits that paste `fragment` moved by `offset`; selects the copies.
    fn paste_edits(
        &mut self,
        engine: &mut Session,
        fragment: &Fragment,
        offset: [f32; 2],
    ) -> (Vec<Edit>, Vec<NodeId>) {
        let mut ids = Vec::with_capacity(fragment.nodes.len());
        for _ in &fragment.nodes {
            ids.push(engine.alloc_here());
        }
        let mut next = ids.iter().copied();
        let (edits, new_ids) = fragment.paste(
            engine.canvas(),
            || next.next().expect("one ID per node"),
            offset,
        );
        self.selection = new_ids.iter().copied().collect();
        self.selected = new_ids.last().copied();
        (edits, new_ids)
    }

    /// Inside a Pack: where the canvas is, with the way back, and Unlock
    /// for a locked Pack. Drawn over the canvas, last, so it takes clicks.
    fn scope_bar(&mut self, ui: &mut Ui, rect: Rect, engine: &mut Session) {
        if engine.depth() == 0 {
            return;
        }
        let bar = Rect::from_min_size(
            rect.min + Vec2::splat(6.0),
            Vec2::new(rect.width() - 12.0, 26.0),
        );
        let mut leave = None;
        let mut unlock = false;
        let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar));
        egui::Frame::popup(ui.style()).show(&mut bar_ui, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .link("Project")
                    .on_hover_text("Leave to the project's network")
                    .clicked()
                {
                    leave = Some(0);
                }
                let entered = engine.entered();
                let last = entered.len().saturating_sub(1);
                for (i, (name, def)) in entered.iter().enumerate() {
                    ui.weak("›");
                    let text = format!("{name} ({})", def.display_label());
                    if i == last {
                        ui.strong(text);
                    } else if ui.link(text).clicked() {
                        leave = Some(i + 1);
                    }
                }
                if !entered.is_empty() {
                    ui.separator();
                    let unlocks = engine.unlocks();
                    if !unlocks.is_empty() {
                        ui.label("Locked: look, do not edit.").on_hover_text(
                            "A locked Pack is the same in every project that uses it. Unlock \
                             gives this instance its own copy to edit.",
                        );
                        let (text, hover) = unlock_text(&unlocks);
                        unlock = ui.small_button(text).on_hover_text(hover).clicked();
                    } else {
                        ui.weak("Edits here change every instance of this Pack.");
                    }
                }
                if ui.small_button("Leave").clicked() {
                    leave = Some(engine.depth() - 1);
                }
            });
        });
        if unlock && let Err(e) = engine.unlock_entered() {
            self.status(e);
        }
        if let Some(depth) = leave {
            engine.leave_to(depth);
        }
    }

    /// Forgets the selection when the canvas is in another network than
    /// when it was made (a Pack was entered or left, here or by an undo):
    /// its IDs mean other nodes there. Called before anything reads the
    /// selection, by every panel that does.
    pub fn follow_scope(&mut self, engine: &Session) {
        let scope = engine.scope_serial();
        if self.scope != scope {
            self.scope = scope;
            self.selection.clear();
            self.selected = None;
            self.selected_comment = None;
            self.drag = None;
            self.key_wire = None;
            self.key_unplug = None;
            self.fit = true;
        }
    }

    /// Shows a transient message at the bottom of the canvas.
    pub fn status(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
    }

    /// Adds a node of `type_id` at canvas position `at` and selects it.
    pub fn add_node(&mut self, engine: &mut Session, type_id: &str, at: Pos2) {
        let short = type_id.split_once('.').map_or(type_id, |(_, n)| n);
        // An instance of a Pack is named after the Pack.
        let short = lsr_core::pack::pack_name(type_id).unwrap_or(short);
        let id = engine.alloc_here();
        let mut node = Node::new(id, type_id, engine.canvas().unique_name(short));
        node.pos = [at.x.round(), at.y.round()];
        match engine.edit_here(&format!("add {short}"), [Edit::AddNode { node }]) {
            Ok(()) => self.select_only(Some(id)),
            Err(e) => self.status(e.to_string()),
        }
    }

    /// Canvas position at the centre of the last drawn canvas.
    pub fn centre(&self, rect: Rect) -> Pos2 {
        self.view.to_canvas(rect.min, rect.center())
    }

    /// Draws and edits the patch. `platform` decides which capability
    /// badges show (PRD A19).
    pub fn ui(&mut self, ui: &mut Ui, engine: &mut Session, platform: &PlatformInfo) {
        let (rect, bg) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let origin = rect.min;
        // The canvas is one tab stop; while it has focus the arrows act on
        // the patch instead of moving focus, and Esc cancels a keyboard wire.
        let focused = bg.has_focus();
        if focused {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    bg.id,
                    egui::EventFilter {
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: self.key_wire.is_some() || self.key_unplug.is_some(),
                        tab: false,
                    },
                );
            });
        } else {
            self.key_wire = None;
            self.key_unplug = None;
        }
        let typing = ui.ctx().text_edit_focused();
        let frame_key = (bg.hovered() || focused)
            && !typing
            && ui.input(|i| i.key_pressed(egui::Key::F) && i.modifiers.is_none());
        if (self.fit || frame_key)
            && rect.width() > 0.0
            && let Some(bounds) = Self::bounds(engine)
        {
            self.view.fit(rect.size(), bounds);
            // At the start the panels around the canvas find their sizes
            // over the first frames: fit until it stays as it is.
            self.fit = self.fit && self.fitted != rect.size();
            self.fitted = rect.size();
            if self.fit {
                ui.ctx().request_repaint();
            }
        }
        let shift = ui.input(|i| i.modifiers.shift);
        let boxing = matches!(self.drag, Some(Drag::Select { .. }));
        if !boxing && !(shift && bg.drag_started()) {
            self.view.handle_input(ui, &bg, origin);
        }
        self.follow_scope(engine);
        let mut enter = None;
        let mut leave = false;
        // Forget nodes removed since the last frame (undo, deletes).
        {
            let net = engine.canvas();
            self.selection.retain(|id| net.node(*id).is_some());
            if self.selected.is_some_and(|id| net.node(id).is_none()) {
                self.selected = self.selection.iter().next_back().copied();
            }
        }
        let theme = Theme::of(ui);
        let painter = ui.painter_at(rect);
        paint_grid(ui, &painter, rect, origin, self.view);
        // Screen readers: the canvas is a list box of its nodes and
        // comments. Nothing is built unless AccessKit is active (`ak`).
        let count = engine.canvas().len();
        let ak = ui
            .ctx()
            .accesskit_node_builder(bg.id, |n| {
                n.set_role(accesskit::Role::ListBox);
                n.set_label(format!("Patch, {count} nodes"));
            })
            .is_some();
        // With AccessKit on, nodes, comments and sockets are hit-tested in
        // a child whose accessibility parent is the canvas, so they are its
        // options. Without it, in `ui` itself (no child Ui each frame).
        let child;
        let items_ui: &Ui = if ak {
            child = ui.new_child(UiBuilder::new().max_rect(rect).accessibility_parent(bg.id));
            &child
        } else {
            ui
        };
        let view = self.view;
        let zoom = view.zoom;
        let to_screen = |p: Pos2| view.to_screen(origin, p);
        let pointer = ui.ctx().pointer_latest_pos();

        let mut pending: Vec<(String, Vec<Edit>)> = Vec::new();
        let net = engine.canvas();
        let reg = engine.registry();
        // Wires out of each node, for the accessible labels.
        let mut wires_out: std::collections::BTreeMap<NodeId, usize> = Default::default();
        if ak {
            for w in net.wires() {
                *wires_out.entry(w.from.node).or_default() += 1;
            }
        }

        // Snapshot of the nodes being dragged (the closure must not borrow
        // self): the whole selection when dragging a selected node.
        let (moving, drag_offset): (BTreeSet<NodeId>, Vec2) = match &self.drag {
            Some(Drag::Node { id, offset }) if self.selection.contains(id) => {
                (self.selection.clone(), *offset)
            }
            Some(Drag::Node { id, offset }) => (BTreeSet::from([*id]), *offset),
            Some(Drag::Comment {
                offset,
                resize: false,
                contained,
                ..
            }) => (contained.clone(), *offset),
            _ => (BTreeSet::new(), Vec2::ZERO),
        };
        let node_pos = |id: NodeId| -> Option<Pos2> {
            let n = net.node(id)?;
            let p = Pos2::new(n.pos[0], n.pos[1]);
            Some(if moving.contains(&id) {
                p + drag_offset
            } else {
                p
            })
        };
        let modifier = ui.input(|i| i.modifiers.shift || i.modifiers.command);

        // Comment boxes, under everything else.
        let comment_drag = match &self.drag {
            Some(Drag::Comment {
                id, offset, resize, ..
            }) => Some((*id, *offset, *resize)),
            _ => None,
        };
        for c in net.comments() {
            let mut pos = Pos2::new(c.pos[0], c.pos[1]);
            let mut size = Vec2::new(c.size[0], c.size[1]);
            if let Some((id, off, resize)) = comment_drag
                && id == c.id
            {
                if resize {
                    size = (size + off).max(MIN_COMMENT);
                } else {
                    pos += off;
                }
            }
            let screen = Rect::from_min_size(to_screen(pos), size * zoom);
            // The comment being dragged is never culled (as for nodes, D8).
            let held = comment_drag.is_some_and(|(id, ..)| id == c.id);
            if !held && !rect.intersects(screen) {
                continue;
            }
            let selected = self.selected_comment == Some(c.id);
            let stroke = if selected {
                Stroke::new(2.0, theme.selection)
            } else {
                Stroke::new(1.0, theme.comment_border)
            };
            let r = (6.0 * zoom).clamp(1.0, 10.0);
            painter.rect(screen, r, theme.comment_body, stroke, StrokeKind::Inside);
            let header = Rect::from_min_size(
                screen.min,
                Vec2::new(screen.width(), (COMMENT_HEADER * zoom).min(screen.height())),
            );
            painter.rect_filled(
                header,
                CornerRadius {
                    nw: r as u8,
                    ne: r as u8,
                    sw: 0,
                    se: 0,
                },
                theme.comment_header,
            );
            if zoom > 0.2 {
                let clip = painter.with_clip_rect(screen.shrink(2.0));
                let mut lines = c.text.lines();
                clip.text(
                    header.left_center() + Vec2::new(8.0 * zoom, 0.0),
                    Align2::LEFT_CENTER,
                    lines.next().unwrap_or(""),
                    FontId::proportional(14.0 * zoom),
                    theme.comment_text,
                );
                let body: Vec<&str> = lines.collect();
                if !body.is_empty() && zoom > LOD_ZOOM {
                    clip.text(
                        header.left_bottom() + Vec2::new(8.0 * zoom, 6.0 * zoom),
                        Align2::LEFT_TOP,
                        body.join("\n"),
                        FontId::proportional(11.0 * zoom),
                        theme.comment_weak_text,
                    );
                }
            }
            let hr = items_ui.interact(
                header,
                Id::unique(("lsr-comment", c.id.0)),
                Sense::CLICK | Sense::DRAG,
            );
            if ak {
                expose(ui, hr.id, screen, selected, || comment_label(&c.text));
            }
            let grip = Rect::from_min_size(screen.max - Vec2::splat(14.0), Vec2::splat(14.0));
            let gr = items_ui.interact(grip, Id::unique(("lsr-comment-size", c.id.0)), Sense::DRAG);
            for k in [4.0, 8.0] {
                painter.line_segment(
                    [
                        Pos2::new(screen.max.x - k, screen.max.y - 2.0),
                        Pos2::new(screen.max.x - 2.0, screen.max.y - k),
                    ],
                    Stroke::new(1.0, theme.comment_grip),
                );
            }
            if hr.clicked() || hr.drag_started() {
                self.selected_comment = Some(c.id);
                if !modifier {
                    self.selected = None;
                    self.selection.clear();
                }
            }
            if hr.double_clicked() {
                self.editing = Some(CommentEdit {
                    id: c.id,
                    text: c.text.clone(),
                    at: header.left_bottom(),
                    focus: true,
                    from_keyboard: false,
                });
            }
            if hr.drag_started() {
                let contained = contained(net, reg, Rect::from_min_size(pos, size));
                self.drag = Some(Drag::Comment {
                    id: c.id,
                    offset: Vec2::ZERO,
                    resize: false,
                    contained,
                });
            }
            if gr.drag_started() {
                self.drag = Some(Drag::Comment {
                    id: c.id,
                    offset: Vec2::ZERO,
                    resize: true,
                    contained: BTreeSet::new(),
                });
            }
            if (hr.dragged() || gr.dragged())
                && let Some(Drag::Comment { id, offset, .. }) = &mut self.drag
                && *id == c.id
            {
                *offset += (hr.drag_delta() + gr.drag_delta()) / zoom;
            }
            if (hr.drag_stopped() || gr.drag_stopped())
                && let Some(Drag::Comment {
                    id,
                    offset,
                    resize,
                    contained,
                }) = self.drag.take()
                && id == c.id
                && offset != Vec2::ZERO
            {
                let edits = if resize {
                    let mut comment = c.clone();
                    let s = (Vec2::new(c.size[0], c.size[1]) + offset).max(MIN_COMMENT);
                    comment.size = [s.x.round(), s.y.round()];
                    vec![Edit::UpdateComment { comment }]
                } else {
                    comment_move(net, c, offset, &contained)
                };
                let label = if resize {
                    "resize comment"
                } else {
                    "move comment"
                };
                pending.push((label.into(), edits));
            }
        }

        // Wires, under the nodes.
        for wire in net.wires() {
            let (Some(from), Some(to)) = (net.node(wire.from.node), net.node(wire.to.node)) else {
                continue;
            };
            let (Some(fs), Some(ts)) = (reg.get(&from.type_id), reg.get(&to.type_id)) else {
                continue;
            };
            let oi = fs
                .outputs
                .iter()
                .position(|s| s.name == wire.from.socket)
                .unwrap_or(0);
            let ii = ts
                .inputs
                .iter()
                .position(|s| s.name == wire.to.socket)
                .unwrap_or(0);
            let a = to_screen(output_pos(node_pos(from.id).unwrap_or_default(), oi));
            let row = input_row(net, ts, to.id, ii).unwrap_or(0);
            let b = to_screen(input_pos(node_pos(to.id).unwrap_or_default(), row));
            let feedback = ts.inputs.get(ii).is_some_and(|s| s.feedback);
            let kind = fs.outputs.get(oi).map_or(WireType::Img, |s| s.wire);
            draw_wire(&painter, a, b, theme.wire(kind), theme, zoom, feedback);
            if self.wire_labels && zoom > 0.6 {
                wire_label(&painter, a, b, zoom, kind, theme);
            }
        }

        // Channel bindings: dashed lines from the SIG source to the bound
        // node's header (exports, FR-P2).
        for node in net.nodes() {
            for b in net.bindings_of(node.id) {
                let Some(src) = net.node(b.node) else {
                    continue;
                };
                let a = to_screen(output_pos(node_pos(src.id).unwrap_or_default(), 0));
                let t =
                    to_screen(node_pos(node.id).unwrap_or_default() + Vec2::new(0.0, HEADER * 0.5));
                let c = theme.wire(WireType::Sig).gamma_multiply(0.7);
                draw_wire(&painter, a, t, c, theme, zoom, true);
            }
        }

        // Nodes and sockets.
        let mut input_targets: Vec<(Pos2, NodeId, &str, WireType)> = Vec::new();
        for node in net.nodes() {
            let Some(schema) = reg.get(&node.type_id) else {
                continue;
            };
            let pos = node_pos(node.id).unwrap_or_default();
            let size = node_size(net, schema, node.id) * zoom;
            let screen = Rect::from_min_size(to_screen(pos), size);
            // Culling: off-screen nodes are neither drawn nor hit-tested
            // (sockets reach SNAP beyond the node's edge). The node being
            // dragged is never culled, or its drop would be lost (D8).
            let held = matches!(&self.drag, Some(Drag::Node { id, .. }) if *id == node.id);
            if !held && !rect.intersects(screen.expand(SNAP)) {
                continue;
            }
            let resp = items_ui.interact(
                screen,
                Id::unique(("lsr-node", node.id.0)),
                Sense::CLICK | Sense::DRAG,
            );
            if resp.clicked() || resp.drag_started() {
                self.selected_comment = None;
            }
            if resp.double_clicked() && engine.packs().for_type(&node.type_id).is_some() {
                enter = Some(node.id);
            }
            if resp.clicked() {
                if modifier {
                    self.toggle(node.id);
                } else {
                    self.select_only(Some(node.id));
                }
            } else if resp.drag_started() {
                if !self.selection.contains(&node.id) {
                    if modifier {
                        self.selection.insert(node.id);
                    } else {
                        self.selection.clear();
                        self.selection.insert(node.id);
                    }
                }
                self.selected = Some(node.id);
            }
            if resp.drag_started() {
                self.drag = Some(Drag::Node {
                    id: node.id,
                    offset: Vec2::ZERO,
                });
            }
            if resp.dragged()
                && let Some(Drag::Node { id, offset }) = &mut self.drag
                && *id == node.id
            {
                *offset += resp.drag_delta() / zoom;
            }
            if resp.drag_stopped()
                && let Some(Drag::Node { id, offset }) = self.drag.take()
                && id == node.id
                && offset != Vec2::ZERO
            {
                let moves: Vec<Edit> = moving
                    .iter()
                    .filter_map(|m| net.node(*m))
                    .map(|n| {
                        let p = Pos2::new(n.pos[0], n.pos[1]) + offset;
                        Edit::Move {
                            node: n.id,
                            pos: [p.x.round(), p.y.round()],
                        }
                    })
                    .collect();
                let label = if moves.len() == 1 {
                    format!("move {}", node.name)
                } else {
                    format!("move {} nodes", moves.len())
                };
                pending.push((label, moves));
            }

            let error = engine.error(engine.cooked_id(node.id));
            let selected = self.selection.contains(&node.id);
            let active = self.selected == Some(node.id);
            if ak {
                let capability = crate::ai_badges::capability_badge(schema, platform);
                expose(ui, resp.id, screen, selected, || {
                    let warning =
                        capability.map(|(flag, _)| format!("needs {flag} for full quality"));
                    // What the "update" mark on the node says.
                    let update = self.updates.get(&node.type_id).map(|v| {
                        format!("Pack, version {v} is in the library: update it from the Palette")
                    });
                    let status = engine
                        .status(engine.cooked_id(node.id))
                        .filter(|s| !s.is_empty());
                    let status = match (status, update) {
                        (Some(s), Some(u)) => Some(format!("{s}. {u}")),
                        (Some(s), None) => Some(s.to_owned()),
                        (None, u) => u,
                    };
                    node_label(
                        &node.name,
                        &schema.label,
                        net.inputs_of(node.id).count(),
                        wires_out.get(&node.id).copied().unwrap_or(0),
                        error,
                        warning.as_deref(),
                        status.as_deref(),
                    )
                });
            }
            if zoom < LOD_ZOOM {
                // Far out: one rect per node, no sockets to hit or draw
                // (zoom in to wire). Wire drops still find inputs.
                painter.rect_filled(screen, 1.0, theme.header(schema.family));
                if selected || error.is_some() {
                    let colour = if error.is_some() {
                        theme.error
                    } else {
                        theme.selection
                    };
                    painter.rect_stroke(screen, 1.0, Stroke::new(1.5, colour), StrokeKind::Outside);
                }
                if let Some(e) = error {
                    error_mark(&painter, screen.right_top(), 5.0, theme);
                    if resp.hovered() {
                        resp.clone().on_hover_text(format!("Error: {e}"));
                    }
                }
                for (row, &i) in shown_inputs(net, schema, node.id).iter().enumerate() {
                    let s = &schema.inputs[i];
                    input_targets.push((
                        to_screen(input_pos(pos, row)),
                        node.id,
                        s.name.as_str(),
                        s.wire,
                    ));
                }
                continue;
            }
            let r = CornerRadius::same((6.0 * zoom).clamp(1.0, 12.0) as u8);
            painter.rect_filled(screen, r, theme.node_body);
            let header = Rect::from_min_size(screen.min, Vec2::new(size.x, HEADER * zoom));
            painter.rect_filled(
                header,
                CornerRadius {
                    nw: r.nw,
                    ne: r.ne,
                    sw: 0,
                    se: 0,
                },
                theme.header(schema.family),
            );
            let stroke = match (error.is_some(), selected) {
                (true, _) => Stroke::new(2.0, theme.error),
                (false, true) if active => Stroke::new(2.5, theme.active),
                (false, true) => Stroke::new(2.0, theme.selection),
                _ => Stroke::new(1.0, theme.node_border),
            };
            painter.rect_stroke(screen, r, stroke, StrokeKind::Outside);
            {
                painter.text(
                    header.left_center() + Vec2::new(8.0 * zoom, 0.0),
                    Align2::LEFT_CENTER,
                    &node.name,
                    FontId::proportional(13.0 * zoom),
                    theme.header_text,
                );
                painter.text(
                    screen.center_bottom() - Vec2::new(0.0, 5.0 * zoom),
                    Align2::CENTER_BOTTOM,
                    &schema.label,
                    FontId::proportional(10.0 * zoom),
                    theme.node_weak_text,
                );
            }
            if let Some(e) = error {
                // Not colour alone: a "!" mark on the header too.
                let at = header.right_center() - Vec2::new(12.0 * zoom, 0.0);
                error_mark(&painter, at, 7.0 * zoom, theme);
                if resp.hovered() {
                    resp.on_hover_text(format!("Error: {e}"));
                }
            } else if let Some(version) = self.updates.get(&node.type_id) {
                // Words, not a colour alone.
                painter.text(
                    header.right_center() - Vec2::new(6.0 * zoom, 0.0),
                    Align2::RIGHT_CENTER,
                    "update",
                    FontId::proportional(9.0 * zoom),
                    theme.warning_text,
                );
                if resp.hovered() {
                    resp.on_hover_text(format!(
                        "Version {version} of this Pack is in the library. Update it from \
                         the Palette."
                    ));
                }
            }
            if let Some(cap) = crate::ai_badges::capability_badge(schema, platform) {
                let id = node.id.0;
                crate::ai_badges::paint_capability(
                    ui,
                    &painter,
                    screen,
                    id,
                    cap,
                    zoom,
                    &mut self.badge,
                );
            }
            if schema.family == OpFamily::Ai
                && let Some(status) = engine.status(engine.cooked_id(node.id))
            {
                let id = node.id.0;
                crate::ai_badges::paint_route(
                    ui,
                    &painter,
                    screen,
                    id,
                    status,
                    zoom,
                    &mut self.badge,
                );
            }

            for (row, &i) in shown_inputs(net, schema, node.id).iter().enumerate() {
                let s = &schema.inputs[i];
                let c = to_screen(input_pos(pos, row));
                input_targets.push((c, node.id, s.name.as_str(), s.wire));
                let hit = Rect::from_center_size(c, Vec2::splat(SNAP));
                let sr = items_ui.interact(hit, Id::unique(("lsr-in", node.id.0, i)), Sense::CLICK);
                if sr.secondary_clicked()
                    && let Some((_, src)) = net.inputs_of(node.id).find(|(n, _)| *n == s.name)
                {
                    let wire = Wire::new(src.clone(), Endpoint::new(node.id, s.name.clone()));
                    pending.push((
                        format!("disconnect {}.{}", node.name, s.name),
                        vec![Edit::Disconnect { wire }],
                    ));
                }
                let r = SOCKET_R * zoom.max(0.5);
                painter.add(wires::socket(c, r, s.wire, theme));
                if s.feedback {
                    painter.circle_stroke(c, r + 2.0, Stroke::new(1.0, theme.wire(s.wire)));
                }
                if zoom > 0.6 {
                    painter.text(
                        c + Vec2::new(8.0 * zoom, 0.0),
                        Align2::LEFT_CENTER,
                        &s.name,
                        FontId::proportional(10.0 * zoom),
                        theme.node_text,
                    );
                }
                if sr.hovered() {
                    sr.on_hover_text(format!(
                        "{} ({}, {} socket){}",
                        s.name,
                        wires::tag(s.wire),
                        wires::shape_name(s.wire),
                        if s.feedback { ", feedback" } else { "" }
                    ));
                }
            }
            for (i, s) in schema.outputs.iter().enumerate() {
                let c = to_screen(output_pos(pos, i));
                let hit = Rect::from_center_size(c, Vec2::splat(SNAP));
                let sr = items_ui.interact(hit, Id::unique(("lsr-out", node.id.0, i)), Sense::DRAG);
                if sr.drag_started() {
                    self.drag = Some(Drag::Wire {
                        from: node.id,
                        output: s.name.clone(),
                        start: c,
                    });
                    // A SIG wire can also be dropped on a parameter to bind
                    // it to the node's first channel (FR-P2).
                    if s.wire == WireType::Sig {
                        egui::DragAndDrop::set_payload(
                            ui.ctx(),
                            lsr_core::graph::ChannelRef {
                                node: node.id,
                                channel: String::new(),
                            },
                        );
                    }
                }
                painter.add(wires::socket(c, SOCKET_R * zoom.max(0.5), s.wire, theme));
                if sr.hovered() {
                    sr.on_hover_text(format!(
                        "{} ({}, {} socket) — drag to an input",
                        s.name,
                        wires::tag(s.wire),
                        wires::shape_name(s.wire)
                    ));
                }
            }
        }

        // Wire being dragged.
        if let Some(Drag::Wire {
            from,
            output,
            start,
        }) = &self.drag
        {
            let released = ui.input(|i| i.pointer.any_released());
            if let Some(p) = pointer {
                let target = input_targets
                    .iter()
                    .filter(|t| t.0.distance(p) < SNAP)
                    .min_by(|a, b| a.0.distance(p).total_cmp(&b.0.distance(p)));
                let end = target.map_or(p, |t| t.0);
                draw_wire(&painter, *start, end, theme.selection, theme, zoom, false);
                if released {
                    if let Some((_, to, input, _)) = target {
                        let wire = Wire::new(
                            Endpoint::new(*from, output.clone()),
                            Endpoint::new(*to, (*input).to_owned()),
                        );
                        pending.push(("connect".into(), vec![Edit::Connect { wire }]));
                    }
                    self.drag = None;
                }
            } else if released {
                self.drag = None;
            }
        }

        if net.is_empty() {
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                "Tab or double-click to add an operator",
                FontId::proportional(14.0),
                theme.weak_text,
            );
        }
        self.minimap(ui, &painter, rect, origin, engine, theme);
        painter.text(
            rect.left_bottom() + Vec2::new(8.0, -8.0),
            Align2::LEFT_BOTTOM,
            format!("{:.0}%", zoom * 100.0),
            FontId::proportional(11.0),
            theme.weak_text,
        );
        if let Some((msg, at)) = &self.status {
            if at.elapsed() < STATUS_FOR {
                painter.text(
                    rect.center_bottom() - Vec2::new(0.0, 10.0),
                    Align2::CENTER_BOTTOM,
                    msg,
                    FontId::proportional(13.0),
                    theme.error_text,
                );
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            } else {
                self.status = None;
            }
        }

        // Box selection (Shift-drag on the background) adds to the selection.
        if bg.drag_started_by(egui::PointerButton::Primary)
            && shift
            && let Some(p) = pointer
        {
            self.drag = Some(Drag::Select { start: p });
        }
        if let Some(Drag::Select { start }) = &self.drag {
            let start = *start;
            if let Some(p) = pointer {
                let r = Rect::from_two_pos(start, p);
                painter.rect(
                    r,
                    2.0,
                    theme.selection_fill,
                    Stroke::new(1.0, theme.selection),
                    StrokeKind::Inside,
                );
                if ui.input(|i| i.pointer.any_released()) {
                    for node in net.nodes() {
                        let Some(schema) = reg.get(&node.type_id) else {
                            continue;
                        };
                        let pos = Pos2::new(node.pos[0], node.pos[1]);
                        let screen = Rect::from_min_size(
                            to_screen(pos),
                            node_size(net, schema, node.id) * zoom,
                        );
                        if r.intersects(screen) {
                            self.selection.insert(node.id);
                            self.selected = Some(node.id);
                        }
                    }
                    self.drag = None;
                }
            } else {
                self.drag = None;
            }
        }

        // A pointer click only: Enter/Space on the focused canvas is not one.
        if bg.clicked_by(egui::PointerButton::Primary) && !modifier {
            self.select_only(None);
        }
        let tab = bg.hovered() && ui.input(|i| i.key_pressed(Key::Tab));
        if (bg.double_clicked() || tab)
            && let Some(p) = pointer
        {
            self.search = Some(Search {
                query: String::new(),
                at: view.to_canvas(origin, p),
                screen: p,
                focus: true,
                from_keyboard: false,
                hits: None,
            });
        }
        // Delete on a wire chosen with D disconnects it, not the node.
        let mut unplugged = false;
        if focused && self.search.is_none() && !typing {
            // Enter goes inside the selected Pack node and U comes back up
            // (as double-clicking it and Leave do), unless Enter is ending
            // a wire or a disconnect chosen with the keys.
            let idle = self.key_wire.is_none() && self.key_unplug.is_none();
            unplugged = self.keyboard(ui, net, reg, rect, origin, &mut pending);
            let (go_in, go_up) = ui.input(|i| {
                let plain = |k| i.key_pressed(k) && i.modifiers.is_none();
                (plain(Key::Enter), plain(Key::U))
            });
            if idle && go_in && self.selected_comment.is_none() {
                enter = self.selected.filter(|id| {
                    net.node(*id)
                        .is_some_and(|n| engine.packs().for_type(&n.type_id).is_some())
                });
            }
            leave = idle && go_up && engine.depth() > 0;
        }
        if focused {
            self.paint_keyboard(&painter, net, reg, rect, origin, theme);
        }
        if ak && focused {
            let id = match (self.selected_comment, self.selected) {
                (Some(c), _) => Id::unique(("lsr-comment", c.0)),
                (None, Some(n)) => Id::unique(("lsr-node", n.0)),
                (None, None) => bg.id,
            };
            if id != bg.id && ui.ctx().has_accesskit_node(id) {
                ui.ctx().accesskit_node_builder(bg.id, |n| {
                    n.set_active_descendant(id.accesskit_id());
                });
            }
        }
        let keys = !typing && self.search.is_none() && (focused || ui.rect_contains_pointer(rect));
        let mut clipboard: Option<Fragment> = None;
        let mut paste: Option<(Fragment, [f32; 2])> = None;
        let mut delete = false;
        let mut new_comment: Option<Rect> = None;
        if keys {
            let (select_all, duplicate, del, events, comment) = ui.input(|i| {
                (
                    i.modifiers.command && i.key_pressed(Key::A),
                    i.modifiers.command && i.key_pressed(Key::D),
                    i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                    i.events.clone(),
                    !i.modifiers.command && i.key_pressed(Key::C),
                )
            });
            if comment {
                new_comment =
                    Some(self.comment_area(net, reg, pointer.map(|p| view.to_canvas(origin, p))));
            }
            if select_all {
                self.selection = net.nodes().map(|n| n.id).collect();
                self.selected = self.selection.iter().next_back().copied();
            }
            delete = del && !unplugged;
            for event in events {
                match event {
                    egui::Event::Copy if !self.selection.is_empty() => {
                        clipboard = Some(Fragment::copy(net, &self.selection));
                    }
                    egui::Event::Cut if !self.selection.is_empty() => {
                        clipboard = Some(Fragment::copy(net, &self.selection));
                        delete = true;
                    }
                    egui::Event::Paste(text) => match Fragment::from_json(&text) {
                        Some(f) if !f.is_empty() => {
                            // Paste at the pointer, else next to the original.
                            let o = f.origin();
                            let offset = match pointer {
                                Some(p) => {
                                    let c = view.to_canvas(origin, p);
                                    [c.x.round() - o[0], c.y.round() - o[1]]
                                }
                                None => PASTE_OFFSET,
                            };
                            paste = Some((f, offset));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            if duplicate && !self.selection.is_empty() {
                paste = Some((Fragment::copy(net, &self.selection), PASTE_OFFSET));
            }
        }
        if delete && let Some(id) = self.selected_comment.take() {
            pending.push(("delete comment".into(), vec![Edit::RemoveComment { id }]));
        }
        if delete && !self.selection.is_empty() {
            let removes: Vec<Edit> = self
                .selection
                .iter()
                .map(|id| Edit::RemoveNode { id: *id })
                .collect();
            let label = match removes.len() {
                1 => format!(
                    "delete {}",
                    self.selection
                        .first()
                        .and_then(|id| net.node(*id))
                        .map_or("", |n| n.name.as_str())
                ),
                n => format!("delete {n} nodes"),
            };
            pending.push((label, removes));
            self.select_only(None);
        }
        if let Some(f) = &clipboard {
            ui.ctx().copy_text(f.to_json());
        }

        let from_keyboard = self.search.as_ref().is_some_and(|s| s.from_keyboard);
        let chosen = self.search_ui(ui, reg, engine.revision());
        if from_keyboard && self.search.is_none() {
            ui.memory_mut(|m| m.request_focus(bg.id));
        }
        for (label, edits) in pending {
            if let Err(e) = engine.edit_here(&label, edits) {
                self.status(e.to_string());
            }
        }
        self.scope_bar(ui, rect, engine);
        if let Some(id) = enter {
            engine.enter(id);
        } else if leave {
            engine.leave_to(engine.depth() - 1);
        }
        // The panels drawn after this one see no node of the other network.
        self.follow_scope(engine);
        if let Some((type_id, at)) = chosen {
            self.add_node(engine, &type_id, at);
        }
        if let Some(area) = new_comment {
            let id = engine.alloc_comment_here();
            let comment = Comment {
                id,
                text: "Comment".into(),
                pos: [area.min.x.round(), area.min.y.round()],
                size: [area.width().round(), area.height().round()],
            };
            match engine.edit_here("add comment", [Edit::AddComment { comment }]) {
                Ok(()) => {
                    self.selected_comment = Some(id);
                    self.editing = Some(CommentEdit {
                        id,
                        text: "Comment".into(),
                        at: to_screen(area.min) + Vec2::new(0.0, COMMENT_HEADER * zoom),
                        focus: true,
                        from_keyboard: focused,
                    });
                }
                Err(e) => self.status(e.to_string()),
            }
        }
        let editing_from_keyboard = self.editing.as_ref().is_some_and(|e| e.from_keyboard);
        self.comment_editor(ui, engine);
        if editing_from_keyboard && self.editing.is_none() {
            ui.memory_mut(|m| m.request_focus(bg.id));
        }
        if let Some((fragment, offset)) = paste {
            self.paste(engine, &fragment, offset);
        }
    }

    /// Pastes `fragment` moved by `offset` (one undo step) and selects the
    /// copies. A copy of Python that is already allowed runs too; anything
    /// else pasted (the clipboard may hold anyone's code) stays blocked until
    /// allowed.
    fn paste(&mut self, engine: &mut Session, fragment: &Fragment, offset: [f32; 2]) {
        let n = fragment.nodes.len();
        let (edits, new_ids) = self.paste_edits(engine, fragment, offset);
        let copies = copies_of_allowed(engine, fragment, &new_ids);
        match engine.edit_here(&format!("paste {n} nodes"), edits) {
            Ok(()) => lsr_py::allow::allow(copies),
            Err(e) => {
                self.select_only(None);
                self.status(e.to_string());
            }
        }
    }

    /// Keys on the focused canvas: select, move, wire, disconnect, edit
    /// comments and add without a mouse. Edits go to `pending` like the
    /// pointer's. True when Delete disconnected a wire, so it deletes
    /// nothing else.
    fn keyboard(
        &mut self,
        ui: &Ui,
        net: &Network,
        reg: &Registry,
        rect: Rect,
        origin: Pos2,
        pending: &mut Vec<(String, Vec<Edit>)>,
    ) -> bool {
        let (arrow, shift, command, wire, input, enter, escape, add, unplug, delete) =
            ui.input(|i| {
                let arrow = [
                    (Key::ArrowLeft, Vec2::LEFT),
                    (Key::ArrowRight, Vec2::RIGHT),
                    (Key::ArrowUp, Vec2::UP),
                    (Key::ArrowDown, Vec2::DOWN),
                ]
                .into_iter()
                .find(|(k, _)| i.key_pressed(*k))
                .map(|(_, d)| d);
                let plain = |k| i.key_pressed(k) && i.modifiers.is_none();
                (
                    arrow,
                    i.modifiers.shift,
                    i.modifiers.command,
                    plain(Key::W),
                    plain(Key::I),
                    plain(Key::Enter),
                    plain(Key::Escape),
                    plain(Key::N),
                    plain(Key::D),
                    plain(Key::Delete) || plain(Key::Backspace),
                )
            });
        if self.key_wire.is_some_and(|k| {
            net.node(k.from).is_none() || k.target.is_some_and(|t| net.node(t).is_none())
        }) {
            self.key_wire = None;
        }
        if self
            .key_unplug
            .as_ref()
            .is_some_and(|u| self.selected != Some(u.node) || !wire_exists(net, &u.wire))
        {
            self.key_unplug = None;
        }

        // D: step through the selected node's wires; Delete disconnects.
        if unplug {
            let Some(node) = self.selected else {
                self.status("Select a node (arrows), then D to choose one of its wires");
                return false;
            };
            self.key_wire = None;
            let list = connections(net, reg, node);
            let current = self.key_unplug.as_ref().map(|u| &u.wire);
            match next_connection(&list, current) {
                Some(wire) => self.key_unplug = Some(KeyUnplug { node, wire }),
                None => {
                    self.key_unplug = None;
                    self.status("This node has no wires");
                }
            }
            return false;
        }
        if let Some(u) = &self.key_unplug {
            if escape {
                self.key_unplug = None;
                return false;
            }
            if delete || enter {
                // As right-clicking the input does.
                let to = net.node(u.wire.to.node).map_or("?", |n| n.name.as_str());
                pending.push((
                    format!("disconnect {to}.{}", u.wire.to.socket),
                    vec![Edit::Disconnect {
                        wire: u.wire.clone(),
                    }],
                ));
                self.key_unplug = None;
                return true;
            }
            if arrow.is_some() {
                self.key_unplug = None;
            }
        }

        if wire {
            let Some(from) = self.selected else {
                self.status("Select a node to wire from (arrows), then W");
                return false;
            };
            let outputs = net
                .node(from)
                .and_then(|n| reg.get(&n.type_id))
                .map_or(0, |s| s.outputs.len());
            if outputs == 0 {
                self.status("This node has no outputs to wire from");
                return false;
            }
            self.key_wire = Some(match self.key_wire {
                // W again: the next output.
                Some(k) if k.from == from => KeyWire {
                    output: (k.output + 1) % outputs,
                    ..k
                },
                _ => KeyWire {
                    from,
                    output: 0,
                    target: None,
                    input: 0,
                },
            });
            return false;
        }

        if let Some(mut k) = self.key_wire {
            if escape {
                self.key_wire = None;
                return false;
            }
            if let Some(dir) = arrow.filter(|_| !shift) {
                let at = k
                    .target
                    .or(Some(k.from))
                    .and_then(|id| node_centre(net, reg, id))
                    .unwrap_or_default();
                let others = net
                    .nodes()
                    .filter(|n| n.id != k.from)
                    .filter_map(|n| Some((n.id, node_centre(net, reg, n.id)?)));
                if let Some(t) = nearest_in_direction(at, dir, others) {
                    k.target = Some(t);
                    k.input = wire_inputs(net, reg, k.from, k.output, t)
                        .first()
                        .copied()
                        .unwrap_or(0);
                    if let Some(c) = node_centre(net, reg, t) {
                        self.reveal(rect, origin, c);
                    }
                }
            }
            if input && let Some(t) = k.target {
                let choices = wire_inputs(net, reg, k.from, k.output, t);
                if let Some(i) = choices.iter().position(|i| *i == k.input) {
                    k.input = choices[(i + 1) % choices.len()];
                } else if let Some(first) = choices.first() {
                    k.input = *first;
                }
            }
            self.key_wire = Some(k);
            if enter && let Some(t) = k.target {
                let from = net.node(k.from).and_then(|n| reg.get(&n.type_id));
                let to = net.node(t).and_then(|n| reg.get(&n.type_id));
                if let (Some(out), Some(inp)) = (
                    from.and_then(|s| s.outputs.get(k.output)),
                    to.and_then(|s| s.inputs.get(k.input)),
                ) {
                    let wire = Wire::new(
                        Endpoint::new(k.from, out.name.clone()),
                        Endpoint::new(t, inp.name.clone()),
                    );
                    pending.push(("connect".into(), vec![Edit::Connect { wire }]));
                    self.select_only(Some(t));
                } else {
                    self.status("That node has no inputs");
                }
                self.key_wire = None;
            }
            return false;
        }

        let moving_comment = if shift && self.selection.is_empty() {
            self.selected_comment.and_then(|id| net.comment(id))
        } else {
            None
        };
        let step = if command { KEY_STEP_BIG } else { KEY_STEP };
        match arrow {
            Some(dir) if shift && !self.selection.is_empty() => {
                let moves: Vec<Edit> = self
                    .selection
                    .iter()
                    .filter_map(|id| net.node(*id))
                    .map(|n| Edit::Move {
                        node: n.id,
                        pos: [n.pos[0] + dir.x * step, n.pos[1] + dir.y * step],
                    })
                    .collect();
                let label = match moves.len() {
                    1 => "move with keys".to_owned(),
                    n => format!("move {n} nodes with keys"),
                };
                pending.push((label, moves));
                if let Some(c) = self.selected.and_then(|id| node_centre(net, reg, id)) {
                    self.reveal(rect, origin, c + dir * step);
                }
            }
            Some(dir) if moving_comment.is_some() => {
                // As dragging its title bar: the nodes inside move with it.
                let c = moving_comment.expect("checked");
                let offset = dir * step;
                let area = Rect::from_min_size(
                    Pos2::new(c.pos[0], c.pos[1]),
                    Vec2::new(c.size[0], c.size[1]),
                );
                pending.push((
                    "move comment".into(),
                    comment_move(net, c, offset, &contained(net, reg, area)),
                ));
                self.reveal(rect, origin, comment_anchor(c) + offset);
            }
            Some(dir) if !shift => {
                let current = match (self.selected_comment, self.selected) {
                    (Some(c), _) => Some(Item::Comment(c)),
                    (None, Some(n)) => Some(Item::Node(n)),
                    (None, None) => None,
                };
                let anchor = |it: Item| match it {
                    Item::Node(id) => node_centre(net, reg, id),
                    Item::Comment(id) => net.comment(id).map(comment_anchor),
                };
                let at = current
                    .and_then(anchor)
                    .unwrap_or_else(|| self.view.to_canvas(origin, rect.center()));
                let candidates = items(net, reg).filter(|(it, _)| Some(*it) != current);
                let next = nearest_in_direction(at, dir, candidates).or_else(|| {
                    // Nothing selected and nothing that way: the nearest.
                    current.is_none().then(|| {
                        items(net, reg)
                            .min_by(|a, b| a.1.distance(at).total_cmp(&b.1.distance(at)))
                            .map(|(it, _)| it)
                    })?
                });
                if let Some(it) = next {
                    match it {
                        Item::Node(id) => self.select_only(Some(id)),
                        Item::Comment(id) => {
                            self.select_only(None);
                            self.selected_comment = Some(id);
                        }
                    }
                    if let Some(c) = anchor(it) {
                        self.reveal(rect, origin, c);
                    }
                }
            }
            _ => {}
        }
        // Enter on a comment edits its text, as double-clicking it does.
        if enter && let Some(c) = self.selected_comment.and_then(|id| net.comment(id)) {
            self.editing = Some(CommentEdit {
                id: c.id,
                text: c.text.clone(),
                at: self
                    .view
                    .to_screen(origin, Pos2::new(c.pos[0], c.pos[1] + COMMENT_HEADER)),
                focus: true,
                from_keyboard: true,
            });
        }
        if add {
            let centre = rect.center();
            self.search = Some(Search {
                query: String::new(),
                at: self.view.to_canvas(origin, centre),
                screen: centre,
                focus: true,
                from_keyboard: true,
                hits: None,
            });
        }
        false
    }

    /// Pans so the canvas point `at` is on screen, if it is not.
    fn reveal(&mut self, rect: Rect, origin: Pos2, at: Pos2) {
        let screen = self.view.to_screen(origin, at);
        if !rect.shrink(40.0).contains(screen) {
            self.view.offset = rect.center() - origin - at.to_vec2() * self.view.zoom;
        }
    }

    /// The focus ring, the keyboard wire being made or chosen to
    /// disconnect, and what the keys do.
    fn paint_keyboard(
        &self,
        painter: &egui::Painter,
        net: &Network,
        reg: &Registry,
        rect: Rect,
        origin: Pos2,
        theme: &Theme,
    ) {
        let accent = theme.selection;
        painter.rect_stroke(
            rect.shrink(1.0),
            0.0,
            Stroke::new(2.0, accent),
            StrokeKind::Inside,
        );
        let view = self.view;
        let hint = match self.key_wire {
            Some(k) => {
                let from = net.node(k.from);
                let fs = from.and_then(|n| reg.get(&n.type_id));
                let out = fs.and_then(|s| s.outputs.get(k.output));
                let to = k.target.and_then(|t| net.node(t));
                let inp = to
                    .and_then(|n| reg.get(&n.type_id))
                    .and_then(|s| s.inputs.get(k.input));
                if let (Some(f), Some(o)) = (from, out) {
                    let a = view.to_screen(origin, output_pos(Pos2::new(f.pos[0], f.pos[1]), k.output));
                    if let (Some(t), Some(_)) = (to, inp)
                        && let Some(s) = reg.get(&t.type_id)
                    {
                        let row = input_row(net, s, t.id, k.input).unwrap_or(0);
                        let b = view.to_screen(origin, input_pos(Pos2::new(t.pos[0], t.pos[1]), row));
                        draw_wire(painter, a, b, accent, theme, view.zoom, true);
                        let r = Rect::from_min_size(
                            view.to_screen(origin, Pos2::new(t.pos[0], t.pos[1])),
                            node_size(net, s, t.id) * view.zoom,
                        );
                        painter.rect_stroke(r.expand(3.0), 4.0, Stroke::new(2.0, accent), StrokeKind::Outside);
                    } else {
                        painter.circle_stroke(a, 8.0, Stroke::new(2.0, accent));
                    }
                    format!(
                        "Wire {}.{} ({}) → {}: arrows pick a node · I input · W output · Enter connects · Esc cancels",
                        f.name,
                        o.name,
                        wires::tag(o.wire),
                        match (to, inp) {
                            (Some(t), Some(i)) => format!("{}.{}", t.name, i.name),
                            _ => "?".into(),
                        }
                    )
                } else {
                    String::new()
                }
            }
            None => match &self.key_unplug {
                Some(u) => {
                    let ends = (net.node(u.wire.from.node), net.node(u.wire.to.node));
                    if let (Some(f), Some(t)) = ends {
                        let socket = |n: &Node, input: bool, name: &str| {
                            let s = reg.get(&n.type_id)?;
                            let list = if input { &s.inputs } else { &s.outputs };
                            let i = list.iter().position(|x| x.name == name)?;
                            let p = Pos2::new(n.pos[0], n.pos[1]);
                            Some(if input {
                                input_pos(p, input_row(net, s, n.id, i)?)
                            } else {
                                output_pos(p, i)
                            })
                        };
                        if let (Some(a), Some(b)) = (
                            socket(f, false, &u.wire.from.socket),
                            socket(t, true, &u.wire.to.socket),
                        ) {
                            let (a, b) = (view.to_screen(origin, a), view.to_screen(origin, b));
                            draw_wire(painter, a, b, accent, theme, view.zoom, false);
                            for p in [a, b] {
                                painter.circle_stroke(p, 8.0, Stroke::new(2.0, accent));
                            }
                        }
                        format!(
                            "Wire {}.{} → {}.{}: D next wire · Delete disconnects · Esc cancels",
                            f.name, u.wire.from.socket, t.name, u.wire.to.socket
                        )
                    } else {
                        String::new()
                    }
                }
                None if self.selected_comment.is_some() => {
                    "Comment: Enter edits the text · Shift+arrows move it · Delete removes · arrows select".into()
                }
                None => "Arrows select · Shift+arrows move · W wire · D disconnect · N add · Delete remove · F frame · Tab leaves".into(),
            },
        };
        let galley = painter.layout_no_wrap(hint, FontId::proportional(12.0), theme.hint_text);
        let at = rect.left_top() + Vec2::new(8.0, 8.0);
        painter.rect_filled(
            Rect::from_min_size(at, galley.size()).expand(4.0),
            3.0,
            theme.hint_bg,
        );
        painter.galley(at, galley, theme.hint_text);
    }

    /// Canvas area for a new comment: around the selection, or at `at`.
    fn comment_area(
        &self,
        net: &lsr_core::graph::Network,
        reg: &Registry,
        at: Option<Pos2>,
    ) -> Rect {
        let around = self
            .selection
            .iter()
            .filter_map(|id| net.node(*id))
            .filter_map(|n| {
                let s = reg.get(&n.type_id)?;
                Some(Rect::from_min_size(
                    Pos2::new(n.pos[0], n.pos[1]),
                    node_size(net, s, n.id),
                ))
            })
            .reduce(|a, b| a.union(b));
        match around {
            Some(r) => Rect::from_min_max(
                r.min - Vec2::new(24.0, 24.0 + COMMENT_HEADER),
                r.max + Vec2::splat(24.0),
            ),
            None => Rect::from_min_size(at.unwrap_or_default(), Vec2::new(320.0, 200.0)),
        }
    }

    /// The comment text editor popup; commits on Ctrl/Cmd+Enter or OK.
    fn comment_editor(&mut self, ui: &mut Ui, engine: &mut Session) {
        let Some(edit) = &mut self.editing else {
            return;
        };
        let mut done: Option<bool> = None;
        egui::Area::new(Id::unique("lsr-comment-editor"))
            .fixed_pos(edit.at)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(280.0);
                    let r = ui.add(
                        egui::TextEdit::multiline(&mut edit.text)
                            .desired_rows(4)
                            .hint_text("First line is the title"),
                    );
                    if edit.focus {
                        r.request_focus();
                        edit.focus = false;
                    }
                    ui.horizontal(|ui| {
                        let commit =
                            egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::Enter);
                        if ui.button("OK").clicked()
                            || ui.input(|i| i.modifiers.command && i.key_pressed(Key::Enter))
                        {
                            done = Some(true);
                        }
                        if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(Key::Escape))
                        {
                            done = Some(false);
                        }
                        ui.weak(format!(
                            "{} OK · Esc cancels",
                            ui.ctx().format_shortcut(&commit)
                        ));
                    });
                });
            });
        match done {
            Some(true) => {
                let edit = self.editing.take().expect("editing");
                if let Some(old) = engine.canvas().comment(edit.id)
                    && old.text != edit.text
                {
                    let comment = Comment {
                        text: edit.text,
                        ..old.clone()
                    };
                    if let Err(e) =
                        engine.edit_here("edit comment", [Edit::UpdateComment { comment }])
                    {
                        self.status(e.to_string());
                    }
                }
            }
            Some(false) => self.editing = None,
            None => {}
        }
    }

    /// Overview of the whole network in the bottom-right corner, with the
    /// visible area outlined; click or drag on it to move the view there.
    fn minimap(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        rect: Rect,
        origin: Pos2,
        engine: &Session,
        theme: &Theme,
    ) {
        let net = engine.canvas();
        let reg = engine.registry();
        if net.is_empty() || rect.width() < 300.0 || rect.height() < 200.0 {
            return;
        }
        let visible = Rect::from_two_pos(
            self.view.to_canvas(origin, rect.min),
            self.view.to_canvas(origin, rect.max),
        );
        let mut bounds = visible;
        for node in net.nodes() {
            let size = reg
                .get(&node.type_id)
                .map_or(Vec2::splat(40.0), |s| node_size(net, s, node.id));
            let p = Pos2::new(node.pos[0], node.pos[1]);
            bounds = bounds.union(Rect::from_min_size(p, size));
        }
        for c in net.comments() {
            let r = Rect::from_min_size(
                Pos2::new(c.pos[0], c.pos[1]),
                Vec2::new(c.size[0], c.size[1]),
            );
            bounds = bounds.union(r);
        }
        let bounds = bounds.expand(40.0);
        let map = Rect::from_min_size(
            rect.right_bottom() - Vec2::new(MINIMAP.x + 10.0, MINIMAP.y + 10.0),
            MINIMAP,
        );
        let scale = (map.width() / bounds.width()).min(map.height() / bounds.height());
        let inner = Rect::from_center_size(map.center(), bounds.size() * scale);
        let to_map = |p: Pos2| inner.min + (p - bounds.min) * scale;

        painter.rect_filled(map, 4.0, theme.minimap_bg);
        painter.rect_stroke(
            map,
            4.0,
            Stroke::new(1.0, theme.node_border),
            StrokeKind::Inside,
        );
        for c in net.comments() {
            let r = Rect::from_two_pos(
                to_map(Pos2::new(c.pos[0], c.pos[1])),
                to_map(Pos2::new(c.pos[0] + c.size[0], c.pos[1] + c.size[1])),
            );
            painter.rect(
                r,
                1.0,
                theme.comment_body,
                Stroke::new(1.0, theme.comment_border),
                StrokeKind::Inside,
            );
        }
        for node in net.nodes() {
            let Some(schema) = reg.get(&node.type_id) else {
                continue;
            };
            let p = to_map(Pos2::new(node.pos[0], node.pos[1]));
            let r = Rect::from_min_size(
                p,
                (node_size(net, schema, node.id) * scale).max(Vec2::splat(2.0)),
            );
            let colour = if self.selection.contains(&node.id) {
                theme.selection
            } else {
                theme.header(schema.family)
            };
            painter.rect_filled(r, 0.0, colour);
        }
        painter.rect_stroke(
            Rect::from_two_pos(to_map(visible.min), to_map(visible.max)).intersect(map),
            0.0,
            Stroke::new(1.0, theme.minimap_view),
            StrokeKind::Inside,
        );
        let resp = ui.interact(map, Id::unique("lsr-minimap"), Sense::CLICK | Sense::DRAG);
        if (resp.clicked() || resp.dragged())
            && let Some(p) = resp.interact_pointer_pos()
        {
            let target = bounds.min + (p - inner.min) / scale;
            self.view.offset = rect.center() - origin - target.to_vec2() * self.view.zoom;
        }
        resp.on_hover_text("Overview: click or drag to move the view");
    }

    /// The add-operator popup. Returns the chosen type and canvas position.
    fn search_ui(&mut self, ui: &mut Ui, reg: &Registry, revision: u64) -> Option<(String, Pos2)> {
        let state = self.search.as_mut()?;
        let mut chosen = None;
        let mut close = false;
        let area = egui::Area::new(Id::unique("lsr-add-op"))
            .order(egui::Order::Foreground)
            .fixed_pos(state.screen)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_min_width(240.0);
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut state.query).hint_text("Add operator…"),
                    );
                    if state.focus {
                        edit.request_focus();
                        state.focus = false;
                    }
                    let hits = cached_search(&mut state.hits, reg, revision, &state.query);
                    if hits.is_empty() {
                        ui.weak("No matching operators");
                    }
                    for op in hits.iter().filter_map(|t| reg.get(t)).take(12) {
                        let r = ui
                            .selectable_label(false, format!("{}  ·  {}", op.label, op.type_id))
                            .on_hover_text(&op.summary);
                        if r.clicked() {
                            chosen = Some(op.type_id.clone());
                        }
                    }
                    if ui.input(|i| i.key_pressed(Key::Enter))
                        && let Some(t) = hits.first()
                    {
                        chosen = Some(t.clone());
                    }
                    if ui.input(|i| i.key_pressed(Key::Escape)) {
                        close = true;
                    }
                });
            });
        let clicked_elsewhere = ui.input(|i| i.pointer.any_pressed())
            && ui
                .ctx()
                .pointer_latest_pos()
                .is_some_and(|p| !area.response.rect.contains(p));
        let at = state.at;
        if chosen.is_some() || close || clicked_elsewhere {
            self.search = None;
        }
        chosen.map(|t| (t, at))
    }
}

/// Makes `id` an option of the canvas list box for screen readers, with
/// the text `label` builds. Call only while AccessKit is active: the
/// label is built for every visible item each frame.
fn expose(ui: &Ui, id: Id, rect: Rect, selected: bool, label: impl FnOnce() -> String) {
    ui.ctx().accesskit_node_builder(id, |n| {
        n.set_role(accesskit::Role::ListBoxOption);
        n.set_label(label());
        n.set_selected(selected);
        n.set_bounds(accesskit::Rect {
            x0: rect.min.x.into(),
            y0: rect.min.y.into(),
            x1: rect.max.x.into(),
            y1: rect.max.y.into(),
        });
        n.add_action(accesskit::Action::Click);
    });
}

/// The "!" mark of a node in error, a warning triangle centred on `at`
/// with half-height `r`: the error is not shown by colour alone.
fn error_mark(painter: &egui::Painter, at: Pos2, r: f32, theme: &Theme) {
    painter.add(egui::Shape::convex_polygon(
        vec![
            at + Vec2::new(0.0, -r * 1.1),
            at + Vec2::new(r * 1.15, r * 0.9),
            at + Vec2::new(-r * 1.15, r * 0.9),
        ],
        theme.error,
        Stroke::new(1.0, theme.on_error),
    ));
    if r >= 4.0 {
        painter.text(
            at + Vec2::new(0.0, r * 0.2),
            Align2::CENTER_CENTER,
            "!",
            FontId::proportional(r * 1.5),
            theme.on_error,
        );
    }
}

/// The wire's type (IMG, SIG, ...) in a small box at its middle.
fn wire_label(painter: &egui::Painter, a: Pos2, b: Pos2, zoom: f32, kind: WireType, theme: &Theme) {
    let dx = ((b.x - a.x).abs() * 0.5).max(40.0 * zoom);
    // The cubic's point at t = 0.5: (a + 3c1 + 3c2 + b) / 8, with the
    // control points draw_wire uses.
    let (c1, c2) = (a + Vec2::new(dx, 0.0), b - Vec2::new(dx, 0.0));
    let mid = Pos2::new(
        (a.x + 3.0 * c1.x + 3.0 * c2.x + b.x) / 8.0,
        (a.y + 3.0 * c1.y + 3.0 * c2.y + b.y) / 8.0,
    );
    if !painter.clip_rect().contains(mid) {
        return;
    }
    let fill = theme.wire(kind);
    let galley = painter.layout_no_wrap(
        wires::tag(kind).to_owned(),
        FontId::monospace(9.0 * zoom.min(1.5)),
        wires::text_on(fill),
    );
    let r = Rect::from_center_size(mid, galley.size()).expand(2.0);
    painter.rect(
        r,
        2.0,
        fill,
        Stroke::new(1.0, theme.node_body),
        StrokeKind::Outside,
    );
    painter.galley(r.min + Vec2::splat(2.0), galley, wires::text_on(fill));
}

/// A wire from `a` to `b`, over the theme's casing when it has one.
fn draw_wire(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    colour: Color32,
    theme: &Theme,
    zoom: f32,
    dashed: bool,
) {
    let dx = ((b.x - a.x).abs() * 0.5).max(40.0 * zoom);
    let points = [a, a + Vec2::new(dx, 0.0), b - Vec2::new(dx, 0.0), b];
    // Culling: the curve stays inside its control points' bounding box.
    if !painter.clip_rect().intersects(Rect::from_points(&points)) {
        return;
    }
    if zoom < LOD_ZOOM {
        // Far out, curves are not worth tessellating.
        let colour = if dashed {
            colour.gamma_multiply(0.5)
        } else {
            colour
        };
        painter.line_segment([a, b], Stroke::new(1.0, colour));
        return;
    }
    let width = (2.0 * zoom).clamp(1.0, 3.0);
    if theme.wire_casing != Color32::TRANSPARENT {
        painter.add(CubicBezierShape::from_points_stroke(
            points,
            false,
            Color32::TRANSPARENT,
            Stroke::new(width + 2.0, theme.wire_casing),
        ));
    }
    if dashed {
        let curve =
            CubicBezierShape::from_points_stroke(points, false, Color32::TRANSPARENT, Stroke::NONE);
        let pts = curve.flatten(Some(0.5));
        painter.add(egui::Shape::dashed_line(
            &pts,
            Stroke::new(width, colour),
            6.0,
            4.0,
        ));
    } else {
        painter.add(CubicBezierShape::from_points_stroke(
            points,
            false,
            Color32::TRANSPARENT,
            Stroke::new(width, colour),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_growing_node_shows_its_wired_inputs_and_one_free() {
        let mut reg = Registry::default();
        lsr_ops_cmp::register(&mut reg);
        lsr_ops_sig::register(&mut reg);
        let panel = reg.get(lsr_ops_cmp::panel::TYPE_ID).unwrap().clone();
        assert!(panel.grows);
        let mut net = Network::default();
        let add = |net: &mut Network, type_id: &str, name: &str| {
            let id = net.alloc_id();
            net.apply(
                &reg,
                Edit::AddNode {
                    node: Node::new(id, type_id, name),
                },
            )
            .unwrap();
            id
        };
        let p = add(&mut net, lsr_ops_cmp::panel::TYPE_ID, "panel1");
        // Nothing wired: one free input, one row.
        assert_eq!(shown_inputs(&net, &panel, p), [0]);
        let one_row = node_size(&net, &panel, p);
        assert_eq!(one_row.y, HEADER + ROW + 6.0);
        // Wired into the 1st, 2nd and 40th: those, and the 3rd as the free one.
        for (k, input) in [0, 1, 39].into_iter().enumerate() {
            let lfo = add(&mut net, "sig.lfo", &format!("lfo{k}"));
            net.apply(
                &reg,
                Edit::Connect {
                    wire: Wire::new(
                        Endpoint::new(lfo, "out"),
                        Endpoint::new(p, lsr_ops_cmp::panel::input_name(input)),
                    ),
                },
            )
            .unwrap();
        }
        assert_eq!(shown_inputs(&net, &panel, p), [0, 1, 2, 39]);
        assert_eq!(input_row(&net, &panel, p, 39), Some(3));
        assert_eq!(input_row(&net, &panel, p, 10), None, "not shown");
        assert_eq!(node_size(&net, &panel, p).y, HEADER + 4.0 * ROW + 6.0);
        // A wire dropped on it goes to the free input first, and only shown
        // inputs are offered.
        let lfo = add(&mut net, "sig.lfo", "lfo9");
        assert_eq!(wire_inputs(&net, &reg, lfo, 0, p), [2, 0, 1, 39]);
        // Any other operator shows every input.
        let other = reg.get("sig.merge").unwrap();
        let m = add(&mut net, "sig.merge", "merge1");
        assert_eq!(shown_inputs(&net, other, m).len(), other.inputs.len());
        assert_eq!(input_row(&net, other, m, 1), Some(1));
    }

    #[test]
    fn socket_layout() {
        let p = Pos2::new(10.0, 20.0);
        assert_eq!(input_pos(p, 0), Pos2::new(10.0, 20.0 + HEADER + ROW * 0.5));
        assert_eq!(output_pos(p, 1).x, 10.0 + NODE_W);
    }

    #[test]
    fn search_ranks_label_prefix_first() {
        let mut reg = Registry::default();
        lsr_ops_img::register(&mut reg);
        let hits = search(&reg, "co");
        assert_eq!(hits[0].type_id, "img.composite");
        assert!(hits.iter().any(|o| o.type_id == "img.constant"));
        assert!(
            search(&reg, "gaussian")
                .iter()
                .any(|o| o.type_id == "img.blur"),
            "matches summaries"
        );
        assert!(search(&reg, "zzzz").is_empty());
        // The whole query beats word-by-word matches.
        lsr_ops_sig::register(&mut reg);
        assert_eq!(search(&reg, "audio in")[0].type_id, "sig.audio_in");
        assert_eq!(search(&reg, "").len(), reg.len());
    }

    /// The popup matches once per query and operator list, with the same
    /// results and order as matching every frame.
    #[test]
    fn search_results_are_kept_until_the_query_or_operators_change() {
        let mut reg = Registry::default();
        lsr_ops_img::register(&mut reg);
        let ids = |reg: &Registry, q: &str| -> Vec<String> {
            search(reg, q).iter().map(|o| o.type_id.clone()).collect()
        };
        let mut cache = None;
        let first = cached_search(&mut cache, &reg, 1, "co").as_ptr();
        assert_eq!(cached_search(&mut cache, &reg, 1, "co"), ids(&reg, "co"));
        assert_eq!(
            cached_search(&mut cache, &reg, 1, "co").as_ptr(),
            first,
            "not matched again"
        );
        assert_eq!(
            cached_search(&mut cache, &reg, 1, "blur"),
            ids(&reg, "blur")
        );
        // A network change (a project's own operators come with one).
        assert_eq!(
            cached_search(&mut cache, &reg, 2, "audio in"),
            ids(&reg, "audio in")
        );
        // More operators under the same revision.
        lsr_ops_sig::register(&mut reg);
        assert_eq!(
            cached_search(&mut cache, &reg, 2, "audio in"),
            ids(&reg, "audio in")
        );
        assert_eq!(
            cached_search(&mut cache, &reg, 2, "audio in")[0],
            "sig.audio_in"
        );
    }

    #[test]
    fn arrows_pick_the_nearest_node_that_way() {
        let (a, b, c, d) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
        let nodes = [
            (a, Pos2::new(0.0, 0.0)),
            (b, Pos2::new(200.0, 10.0)),
            (c, Pos2::new(150.0, 300.0)),
            (d, Pos2::new(-200.0, 0.0)),
        ];
        let from = Pos2::new(0.0, 0.0);
        assert_eq!(nearest_in_direction(from, Vec2::RIGHT, nodes), Some(b));
        assert_eq!(nearest_in_direction(from, Vec2::DOWN, nodes), Some(c));
        assert_eq!(nearest_in_direction(from, Vec2::LEFT, nodes), Some(d));
        assert_eq!(nearest_in_direction(from, Vec2::UP, nodes), None);
        // Along the line beats closer but far off it.
        let near_off = [(b, Pos2::new(100.0, 90.0)), (c, Pos2::new(160.0, 0.0))];
        assert_eq!(nearest_in_direction(from, Vec2::RIGHT, near_off), Some(c));
    }

    /// D steps through a node's wires: inputs in the operator's order,
    /// then outputs; it wraps round, and a wire no longer there restarts.
    #[test]
    fn d_steps_through_inputs_then_outputs() {
        let mut reg = Registry::default();
        lsr_ops_img::register(&mut reg);
        let mut net = Network::default();
        let (n1, n2, comp, lvl) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
        for (id, ty, name) in [
            (n1, "img.noise", "noise1"),
            (n2, "img.noise", "noise2"),
            (comp, "img.composite", "comp1"),
            (lvl, "img.level", "level1"),
        ] {
            net.apply(
                &reg,
                Edit::AddNode {
                    node: Node::new(id, ty, name),
                },
            )
            .unwrap();
        }
        let wire = |a: NodeId, out: &str, b: NodeId, inp: &str| {
            Wire::new(Endpoint::new(a, out), Endpoint::new(b, inp))
        };
        // Connected b before a: the order is the operator's, not the edits'.
        for w in [
            wire(n2, "out", comp, "b"),
            wire(n1, "out", comp, "a"),
            wire(comp, "out", lvl, "in"),
        ] {
            net.apply(&reg, Edit::Connect { wire: w }).unwrap();
        }
        let list = connections(&net, &reg, comp);
        assert_eq!(
            list,
            vec![
                wire(n1, "out", comp, "a"),
                wire(n2, "out", comp, "b"),
                wire(comp, "out", lvl, "in"),
            ]
        );
        assert_eq!(next_connection(&list, None), Some(list[0].clone()));
        assert_eq!(
            next_connection(&list, Some(&list[0])),
            Some(list[1].clone())
        );
        assert_eq!(
            next_connection(&list, Some(&list[2])),
            Some(list[0].clone())
        );
        let gone = wire(n2, "out", lvl, "in");
        assert_eq!(next_connection(&list, Some(&gone)), Some(list[0].clone()));
        assert_eq!(next_connection(&[], None), None);
        assert!(connections(&net, &reg, NodeId(99)).is_empty());
        assert!(wire_exists(&net, &list[1]));
        assert!(!wire_exists(&net, &gone));
    }

    /// What a screen reader hears for a node, with and without an error.
    #[test]
    fn node_labels_name_the_operator_wires_and_error() {
        assert_eq!(
            node_label("level1", "Level", 1, 2, None, None, None),
            "level1, Level, 1 wire in, 2 wires out"
        );
        assert_eq!(
            node_label(
                "blur1",
                "Blur",
                0,
                1,
                Some("input a is not connected"),
                None,
                Some("")
            ),
            "blur1, Blur, 0 wires in, 1 wire out. Error: input a is not connected"
        );
        assert_eq!(
            node_label(
                "gen1",
                "Generate",
                0,
                0,
                None,
                Some("needs win+nvidia for full quality"),
                Some("lan:studio · 28.4 AI fps")
            ),
            "gen1, Generate, 0 wires in, 0 wires out. Warning: needs win+nvidia for full \
             quality. lan:studio · 28.4 AI fps"
        );
        assert_eq!(comment_label("Inputs\nfrom the camera"), "Comment: Inputs");
    }

    /// Without a mouse: D then Delete disconnects a wire (one undo step, as
    /// right-clicking the input does) and leaves the node; the arrows reach
    /// a comment, Enter edits its text, Ctrl/Cmd+Enter keeps it and focus
    /// comes back to the canvas; Shift+arrows move it with its nodes.
    /// AccessKit exposes each node as a labelled option, and builds nothing
    /// while it is off.
    #[test]
    fn keyboard_disconnects_edits_comments_and_reads_out() {
        let Some(mut engine) = crate::project::tests::engine() else {
            return;
        };
        let (noise, level) = (engine.alloc_id(), engine.alloc_id());
        let mut edits = Vec::new();
        for (id, ty, name, pos) in [
            (noise, "img.noise", "noise1", [0.0, 0.0]),
            (level, "img.level", "level1", [300.0, 0.0]),
        ] {
            let mut node = Node::new(id, ty, name);
            node.pos = pos;
            edits.push(Edit::AddNode { node });
        }
        edits.push(Edit::Connect {
            wire: Wire::new(Endpoint::new(noise, "out"), Endpoint::new(level, "in")),
        });
        let note = engine.alloc_comment_id();
        edits.push(Edit::AddComment {
            comment: Comment {
                id: note,
                text: "Notes".into(),
                pos: [250.0, -300.0],
                size: [200.0, 100.0],
            },
        });
        engine.edit("build", edits).unwrap();

        let mut editor = PatchEditor::default();
        let platform = PlatformInfo::host();
        let ctx = egui::Context::default();
        let screen = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0)));
        let key = |key, modifiers| {
            vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                },
            ]
        };
        let frame = |editor: &mut PatchEditor, engine: &mut Session, events: Vec<egui::Event>| {
            let mut last = None;
            for events in [
                events,
                vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)],
            ] {
                let input = egui::RawInput {
                    screen_rect: screen,
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| {
                    let _ = ui.button("before");
                    editor.ui(ui, engine, &platform);
                });
                out.textures_delta.clear();
                last = Some(out);
            }
            last.expect("two frames")
        };
        let none = egui::Modifiers::NONE;
        frame(&mut editor, &mut engine, vec![]);
        frame(&mut editor, &mut engine, key(Key::Tab, none));
        let out = frame(&mut editor, &mut engine, key(Key::Tab, none));
        let canvas = ctx.memory(|m| m.focused());
        assert!(canvas.is_some(), "Tab focuses the canvas");
        assert!(
            out.platform_output.accesskit_update.is_none(),
            "nothing is built for screen readers while AccessKit is off"
        );

        // D shows level1's wire; Delete disconnects it, not the node.
        editor.select_only(Some(level));
        frame(&mut editor, &mut engine, key(Key::D, none));
        assert!(editor.key_unplug.is_some());
        frame(&mut editor, &mut engine, key(Key::Delete, none));
        assert_eq!(engine.network().wires().count(), 0, "disconnected");
        assert!(engine.network().node(level).is_some(), "the node stays");
        assert_eq!(engine.history().undo_label(), Some("disconnect level1.in"));
        assert!(editor.key_unplug.is_none());
        engine.undo().unwrap();
        assert_eq!(engine.network().wires().count(), 1, "undo reconnects");

        // Up from level1 reaches the comment; Enter edits its text.
        frame(&mut editor, &mut engine, key(Key::ArrowUp, none));
        assert_eq!(editor.selected_comment, Some(note));
        assert_eq!(editor.selected, None);
        frame(&mut editor, &mut engine, key(Key::Enter, none));
        assert!(editor.editing.as_ref().is_some_and(|e| e.from_keyboard));
        frame(
            &mut editor,
            &mut engine,
            vec![egui::Event::Text(" here".into())],
        );
        assert!(
            editor
                .editing
                .as_ref()
                .is_some_and(|e| e.text.contains("here")),
            "typing goes to the comment"
        );
        frame(
            &mut editor,
            &mut engine,
            key(Key::Enter, egui::Modifiers::COMMAND),
        );
        frame(&mut editor, &mut engine, vec![]);
        assert!(editor.editing.is_none());
        let text = &engine.network().comment(note).unwrap().text;
        assert!(text.contains("here") && text.contains("Notes"), "{text}");
        assert_eq!(engine.history().undo_label(), Some("edit comment"));
        assert_eq!(ctx.memory(|m| m.focused()), canvas, "focus is back");

        // Shift+Down moves the comment (no node is inside it).
        frame(
            &mut editor,
            &mut engine,
            key(Key::ArrowDown, egui::Modifiers::SHIFT),
        );
        assert_eq!(
            engine.network().comment(note).unwrap().pos,
            [250.0, -300.0 + KEY_STEP]
        );
        assert_eq!(engine.history().undo_label(), Some("move comment"));

        // A screen reader: each node is a labelled option of the canvas.
        ctx.enable_accesskit();
        editor.select_only(Some(level));
        let out = frame(&mut editor, &mut engine, vec![]);
        let update = out.platform_output.accesskit_update.expect("a tree");
        let labels: Vec<(accesskit::Role, String, Option<bool>)> = update
            .nodes
            .iter()
            .filter_map(|(_, n)| Some((n.role(), n.label()?.to_owned(), n.is_selected())))
            .collect();
        assert!(
            labels.contains(&(
                accesskit::Role::ListBoxOption,
                "level1, Level, 1 wire in, 0 wires out".into(),
                Some(true)
            )),
            "{labels:#?}"
        );
        assert!(
            labels.contains(&(
                accesskit::Role::ListBoxOption,
                "noise1, Noise, 0 wires in, 1 wire out".into(),
                Some(false)
            )),
            "{labels:#?}"
        );
        assert!(
            labels
                .iter()
                .any(|(r, l, _)| *r == accesskit::Role::ListBoxOption
                    && l.starts_with("Comment: ")
                    && l.contains("Notes")),
            "{labels:#?}"
        );
        assert!(
            labels
                .iter()
                .any(|(r, l, _)| *r == accesskit::Role::ListBox && l == "Patch, 2 nodes")
        );
    }

    /// The canvas without a mouse: Tab focuses it, arrows select, W /
    /// arrows / Enter wire, Shift+arrows move, Delete deletes; Tab leaves.
    #[test]
    fn keyboard_selects_wires_moves_and_deletes() {
        let instance = lsr_gpu::primary_instance();
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        else {
            assert!(
                !std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0"),
                "LSR_REQUIRE_GPU is set but there is no GPU adapter"
            );
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let mut library = lsr_gpu::engine::OpLibrary::default();
        lsr_ops_img::library(&mut library);
        let mut registry = Registry::default();
        lsr_ops_img::register(&mut registry);
        let config = lsr_gpu::engine::EngineConfig {
            width: 64,
            height: 64,
            format: wgpu::TextureFormat::Rgba8Unorm,
        };
        let mut engine = Session::new(lsr_gpu::engine::Engine::new(
            device, queue, registry, library, config,
        ));
        let (noise, level, blur) = (engine.alloc_id(), engine.alloc_id(), engine.alloc_id());
        let mut edits = Vec::new();
        for (id, ty, name, pos) in [
            (noise, "img.noise", "noise1", [0.0, 0.0]),
            (level, "img.level", "level1", [300.0, 0.0]),
            (blur, "img.blur", "blur1", [300.0, 300.0]),
        ] {
            let mut node = Node::new(id, ty, name);
            node.pos = pos;
            edits.push(Edit::AddNode { node });
        }
        engine.edit("build", edits).unwrap();

        let mut editor = PatchEditor::default();
        let platform = PlatformInfo::host();
        let ctx = egui::Context::default();
        let press = |editor: &mut PatchEditor,
                     engine: &mut Session,
                     key: Option<(Key, egui::Modifiers)>| {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                ..Default::default()
            };
            if let Some((key, modifiers)) = key {
                input.events.push(egui::Event::ModifiersChanged(modifiers));
                input.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                });
            }
            // Another tab stop before the canvas, as in the app.
            let frame = |ui: &mut Ui| {
                let _ = ui.button("before");
                editor.ui(ui, engine, &platform);
            };
            ctx.run_ui(input, frame).textures_delta.clear();
            // A quiet frame, as between real key presses.
            let quiet = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0))),
                events: vec![egui::Event::ModifiersChanged(egui::Modifiers::NONE)],
                ..Default::default()
            };
            let frame = |ui: &mut Ui| {
                let _ = ui.button("before");
                editor.ui(ui, engine, &platform);
            };
            ctx.run_ui(quiet, frame).textures_delta.clear();
        };
        let none = egui::Modifiers::NONE;
        let shift = egui::Modifiers::SHIFT;

        press(&mut editor, &mut engine, None);
        // The button, then the canvas.
        press(&mut editor, &mut engine, Some((Key::Tab, none)));
        press(&mut editor, &mut engine, Some((Key::Tab, none)));
        assert!(
            ctx.memory(|m| m.focused()).is_some(),
            "Tab focuses the canvas"
        );

        editor.select_only(Some(noise));
        press(&mut editor, &mut engine, Some((Key::ArrowRight, none)));
        assert_eq!(editor.selected, Some(level), "right of noise1");
        assert!(
            ctx.memory(|m| m.focused()).is_some(),
            "arrows stay on the canvas"
        );
        press(&mut editor, &mut engine, Some((Key::ArrowDown, none)));
        assert_eq!(editor.selected, Some(blur));
        press(&mut editor, &mut engine, Some((Key::ArrowUp, none)));
        press(&mut editor, &mut engine, Some((Key::ArrowLeft, none)));
        assert_eq!(editor.selected, Some(noise));

        // Wire noise1 → level1, then Esc cancels a second one.
        press(&mut editor, &mut engine, Some((Key::W, none)));
        press(&mut editor, &mut engine, Some((Key::ArrowRight, none)));
        press(&mut editor, &mut engine, Some((Key::Enter, none)));
        let wires: Vec<_> = engine.network().wires().collect();
        assert_eq!(wires.len(), 1);
        assert_eq!((wires[0].from.node, wires[0].to.node), (noise, level));
        assert_eq!(
            editor.selected,
            Some(level),
            "the wired-to node is selected"
        );
        press(&mut editor, &mut engine, Some((Key::W, none)));
        press(&mut editor, &mut engine, Some((Key::ArrowDown, none)));
        press(&mut editor, &mut engine, Some((Key::Escape, none)));
        assert_eq!(engine.network().wires().count(), 1, "Esc cancels");
        assert!(editor.key_wire.is_none());
        assert!(
            ctx.memory(|m| m.focused()).is_some(),
            "Esc on a wire keeps focus"
        );

        // Shift+arrow moves by a step: one undo step per press.
        press(&mut editor, &mut engine, Some((Key::ArrowDown, shift)));
        assert_eq!(engine.network().node(level).unwrap().pos, [300.0, KEY_STEP]);
        assert_eq!(engine.history().undo_label(), Some("move with keys"));

        press(&mut editor, &mut engine, Some((Key::Delete, none)));
        assert!(engine.network().node(level).is_none(), "Delete removes it");

        // N opens the add-operator search at the centre; Esc returns focus.
        press(&mut editor, &mut engine, Some((Key::N, none)));
        assert!(editor.search.as_ref().is_some_and(|s| s.from_keyboard));
        press(&mut editor, &mut engine, Some((Key::Escape, none)));
        press(&mut editor, &mut engine, None);
        assert!(editor.search.is_none());

        // Tab leaves the canvas in one press (nodes are not tab stops).
        let canvas = ctx.memory(|m| m.focused());
        assert!(
            canvas.is_some(),
            "focus is back on the canvas after the search"
        );
        press(&mut editor, &mut engine, Some((Key::Tab, none)));
        assert_ne!(ctx.memory(|m| m.focused()), canvas);
    }

    /// FR-P1: a 2,000-node network stays interactive. Times layout plus
    /// tessellation of the whole Patch editor, headless, at 100% zoom (most
    /// nodes culled) and at 10% (every node visible).
    #[test]
    fn two_thousand_nodes_stay_interactive() {
        let instance = lsr_gpu::primary_instance();
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()));
        let Ok(adapter) = adapter else {
            let required =
                std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
            assert!(
                !required,
                "LSR_REQUIRE_GPU is set but there is no GPU adapter"
            );
            eprintln!("skipping: no GPU adapter");
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let mut library = lsr_gpu::engine::OpLibrary::default();
        lsr_ops_img::library(&mut library);
        let mut registry = Registry::default();
        lsr_ops_img::register(&mut registry);
        lsr_ops_sig::register(&mut registry);
        let config = lsr_gpu::engine::EngineConfig {
            width: 64,
            height: 64,
            format: wgpu::TextureFormat::Rgba8Unorm,
        };
        let mut engine = Session::new(lsr_gpu::engine::Engine::new(
            device, queue, registry, library, config,
        ));

        // 40 rows of 50: noise → level → level … wired in a chain.
        let mut edits = Vec::new();
        for row in 0..40 {
            let mut prev = None;
            for col in 0..50 {
                let id = engine.alloc_id();
                let ty = if col == 0 { "img.noise" } else { "img.level" };
                let mut node = Node::new(id, ty, format!("n{row}_{col}"));
                node.pos = [col as f32 * 200.0, row as f32 * 90.0];
                edits.push(Edit::AddNode { node });
                if let Some(p) = prev {
                    edits.push(Edit::Connect {
                        wire: Wire::new(Endpoint::new(p, "out"), Endpoint::new(id, "in")),
                    });
                }
                prev = Some(id);
            }
        }
        engine.edit("build", edits).unwrap();
        assert_eq!(engine.network().len(), 2000);

        let mut editor = PatchEditor::default();
        let platform = PlatformInfo::host();
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1600.0, 1000.0))),
            ..Default::default()
        };
        for (label, zoom) in [("100%", 1.0), ("10%", 0.1)] {
            editor.view.zoom = zoom;
            let mut frame = || {
                let mut out = ctx.run_ui(input(), |ui| editor.ui(ui, &mut engine, &platform));
                out.textures_delta.clear();
                ctx.tessellate(out.shapes, out.pixels_per_point).len()
            };
            for _ in 0..3 {
                frame();
            }
            let frames = 10;
            let start = Instant::now();
            let mut prims = 0;
            for _ in 0..frames {
                prims = frame();
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(frames);
            eprintln!("2,000 nodes at {label}: {ms:.2} ms/frame ({prims} primitives)");
            // Timing is only meaningful in optimised builds.
            if !cfg!(debug_assertions) {
                assert!(ms < 16.0, "{label}: {ms:.2} ms per frame");
            }
        }
    }

    /// Pasting your own nodes keeps their allowed Python running in the
    /// copies; pasted Python that was never allowed (from anyone's
    /// clipboard) stays blocked, and nothing already running stops.
    #[test]
    fn pasted_python_runs_only_if_it_was_allowed() {
        let _flag = crate::project::tests::python_flag();
        let Some(mut engine) = crate::project::tests::engine() else {
            return;
        };
        let own_src = "[0.25, 0.5][int(time) % 2]";
        let id = engine.alloc_id();
        let mut node = Node::new(id, "img.level", "level1");
        node.params.insert(
            "brightness".into(),
            lsr_core::graph::Param {
                value: serde_json::json!(1.0),
                expr: Some(own_src.into()),
                bind: None,
            },
        );
        engine.edit("add", [Edit::AddNode { node }]).unwrap();
        lsr_py::allow::clear();
        lsr_py::allow::allow_network(engine.network(), engine.registry());
        let mut editor = PatchEditor::default();

        // Copy and paste our own node: the copy's Python runs too.
        let own = Fragment::copy(engine.network(), &BTreeSet::from([id]));
        editor.paste(&mut engine, &own, PASTE_OFFSET);
        assert_eq!(engine.network().len(), 2);
        assert!(crate::project::blocked_python(&engine).is_empty());

        // A clipboard from elsewhere: same node ID, other code. Blocked;
        // ours keeps running.
        let mut foreign = own.clone();
        foreign.nodes[0].params.get_mut("brightness").unwrap().expr =
            Some("__import__('os').getpid() * 0".into());
        editor.paste(&mut engine, &foreign, PASTE_OFFSET);
        let blocked = crate::project::blocked_python(&engine);
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(
            blocked[0]
                .describe(|id| engine.display(id))
                .contains("getpid")
        );
        assert!(lsr_py::allow::allows_expr(id, "brightness", own_src));
        lsr_py::allow::clear();
    }

    /// D8: a node dragged far past the canvas edge (so it would be culled)
    /// keeps its drag, and the drop lands where the pointer let go.
    #[test]
    fn a_node_dragged_off_the_canvas_still_drops() {
        let Some(mut engine) = crate::project::tests::engine() else {
            return;
        };
        let id = engine.alloc_id();
        let mut node = Node::new(id, "img.level", "level1");
        node.pos = [100.0, 100.0];
        engine.edit("add", [Edit::AddNode { node }]).unwrap();
        let mut editor = PatchEditor::default();
        let platform = PlatformInfo::host();
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| editor.ui(ui, &mut engine, &platform))
                .textures_delta
                .clear();
        };
        let button = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Inside the node's header, whatever the panel margin.
        let start = Pos2::new(170.0, 112.0);
        let far = Pos2::new(-2500.0, 112.0);
        frame(vec![egui::Event::PointerMoved(start)]);
        frame(vec![button(start, true)]);
        frame(vec![egui::Event::PointerMoved(
            start + Vec2::new(-20.0, 0.0),
        )]);
        frame(vec![egui::Event::PointerMoved(far)]);
        frame(vec![egui::Event::PointerMoved(far + Vec2::new(-10.0, 0.0))]);
        let end = far + Vec2::new(-10.0, 0.0);
        frame(vec![button(end, false)]);
        frame(vec![]);
        let pos = engine.network().node(id).unwrap().pos;
        assert_eq!(
            pos,
            [100.0 + (end.x - start.x), 100.0],
            "dropped where let go"
        );
        assert!(editor.drag.is_none(), "the drag ended");
    }

    /// The Unlock button says when it copies more than the Pack shown.
    #[test]
    fn unlock_says_what_it_copies() {
        let pack = |name: &str| lsr_core::pack::PackDef::new(name);
        let (a, b, c) = (pack("shell"), pack("mid"), pack("core"));
        assert_eq!(unlock_text(&[&c]).0, "Unlock");
        let (text, hover) = unlock_text(&[&b, &c]);
        assert_eq!(text, "Unlock this and the Pack around it");
        assert!(hover.contains("mid") && !hover.contains("core"), "{hover}");
        let (text, hover) = unlock_text(&[&a, &b, &c]);
        assert_eq!(text, "Unlock this and 2 Packs around it");
        assert!(hover.contains("shell, mid"), "{hover}");
    }

    /// The canvas inside a Pack: it draws the Pack's nodes with the bar
    /// that leads back, forgets the selection of the network it left, and
    /// adds where it is (refused by a locked Pack).
    #[test]
    fn the_canvas_goes_inside_a_pack_and_back() {
        let Some(mut engine) = crate::project::tests::engine() else {
            return;
        };
        crate::session::tests::with_example(&mut engine, "pack-beat-flash.lasair");
        let flash1 = engine.network().node_by_name("flash1").unwrap().id;
        let mut editor = PatchEditor::with_selection(Some(flash1));
        let platform = PlatformInfo::host();
        let ctx = egui::Context::default();
        let screen = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 800.0)));
        let frame = |editor: &mut PatchEditor, engine: &mut Session| {
            let input = egui::RawInput {
                screen_rect: screen,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| editor.ui(ui, engine, &platform))
                .textures_delta
                .clear();
        };
        frame(&mut editor, &mut engine);
        assert_eq!(editor.selected, Some(flash1));

        assert!(engine.enter(flash1));
        frame(&mut editor, &mut engine);
        assert_eq!(editor.selected, None, "IDs of the network it left");
        let inside = engine.canvas().len();
        editor.add_node(&mut engine, "sig.lfo", Pos2::new(10.0, 10.0));
        assert_eq!(engine.canvas().len(), inside, "the Pack is locked");
        assert!(
            editor
                .status
                .as_ref()
                .is_some_and(|(m, _)| m.contains("locked"))
        );

        engine.unlock_entered().unwrap();
        frame(&mut editor, &mut engine);
        editor.add_node(&mut engine, "sig.lfo", Pos2::new(10.0, 10.0));
        assert_eq!(engine.canvas().len(), inside + 1);
        let added = editor.selected.expect("the new node");
        assert_eq!(engine.canvas().node(added).unwrap().name, "lfo1");
        assert_eq!(
            engine.network().len(),
            3,
            "the project's network is as it was"
        );
        frame(&mut editor, &mut engine);

        engine.leave_to(0);
        // Before the canvas is drawn again, for the panels drawn first.
        editor.follow_scope(&engine);
        assert_eq!(editor.selected, None);
        frame(&mut editor, &mut engine);
        assert_eq!(engine.canvas().len(), 3);

        // With the keys: Enter goes inside the selected Pack node, U comes
        // back up.
        let press = |editor: &mut PatchEditor, engine: &mut Session, key: Key| {
            let none = egui::Modifiers::NONE;
            let mut input = egui::RawInput {
                screen_rect: screen,
                ..Default::default()
            };
            input.events.push(egui::Event::ModifiersChanged(none));
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: none,
            });
            ctx.run_ui(input, |ui| editor.ui(ui, engine, &platform))
                .textures_delta
                .clear();
            frame(editor, engine);
        };
        press(&mut editor, &mut engine, Key::Tab);
        assert!(
            ctx.memory(|m| m.focused()).is_some(),
            "the canvas has focus"
        );
        editor.select_only(Some(flash1));
        press(&mut editor, &mut engine, Key::Enter);
        assert_eq!(engine.depth(), 1);
        assert_eq!(editor.selected, None);
        press(&mut editor, &mut engine, Key::U);
        assert_eq!(engine.depth(), 0);
    }
}
