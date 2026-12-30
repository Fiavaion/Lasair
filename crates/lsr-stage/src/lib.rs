//! Stage performance layer (PRD §7.3, FR-S1, FR-S8; decision A54).
//!
//! The Stage owns no media pipeline and no second data model: it is a view
//! and a controller over the graph the Patch edits.
//!
//! - [`Stage::read`] builds the model from a network: decks are `img.mixer`
//!   nodes, layers are `img.layer` nodes wired into them (directly or
//!   through effects, which may be Packs), clips are the nodes wired into a
//!   layer's slots, and columns are slot indices.
//! - [`Launcher`] turns performer actions into [`Launch`] commands on the
//!   layers' `target` parameter: trigger, toggle, flash (press and
//!   release), one-shot (back after the clip's length), column launch (every
//!   layer at once) and stop. [`Launcher::tick`], called by the app each
//!   frame with the clock's beat position, returns one-shots and runs the
//!   autopilot (FR-S8).
//!
//! A launch is live state (decision A80, amending A54): the app applies
//! each [`Launch`] as a live value of the layer's `target`, not as an edit,
//! so it is no undo step and does not mark the project unsaved; Save stores
//! what plays as the stored `target`. [`Stage::follow_live`] puts the live
//! targets on a model read from the network. Quantised switching and
//! transitions happen inside the layer's cook (`lsr-ops-img`), so a launch
//! is still a parameter value on the layer, deterministic offline.

pub mod ai;
pub mod handover;

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use lsr_core::graph::{Edit, Network, Node, NodeId, Param};
use lsr_core::pack::is_inner;
use lsr_core::registry::{Registry, WireType};
use serde_json::{Value, json};

/// Clip slots per layer and layers per deck.
pub const SLOTS: usize = 16;

/// A mixer's opacity parameter for each of its layer inputs: a layer's
/// level.
pub const LEVELS: [&str; SLOTS] = [
    "opacity0",
    "opacity1",
    "opacity2",
    "opacity3",
    "opacity4",
    "opacity5",
    "opacity6",
    "opacity7",
    "opacity8",
    "opacity9",
    "opacity10",
    "opacity11",
    "opacity12",
    "opacity13",
    "opacity14",
    "opacity15",
];

/// A mixer's blend parameter for each of its layer inputs: how the layer
/// combines with the layers below it.
pub const BLENDS: [&str; SLOTS] = [
    "blend0", "blend1", "blend2", "blend3", "blend4", "blend5", "blend6", "blend7", "blend8",
    "blend9", "blend10", "blend11", "blend12", "blend13", "blend14", "blend15",
];

/// A mixer's crossfader-group parameter for each of its layer inputs: the
/// side of the crossfader the layer is on (`a`, `b` or `none`).
pub const SIDES: [&str; SLOTS] = [
    "group0", "group1", "group2", "group3", "group4", "group5", "group6", "group7", "group8",
    "group9", "group10", "group11", "group12", "group13", "group14", "group15",
];

/// Operator types the Stage reads.
pub const LAYER: &str = "img.layer";
pub const MIXER: &str = "img.mixer";

/// Beats a one-shot clip plays when its slot gives no length.
pub const DEFAULT_ONE_SHOT_BEATS: f64 = 4.0;

/// Nodes looked at upstream of a mixer input to find its layer through
/// effects.
const MAX_UPSTREAM: usize = 4096;

/// What a click on a clip does (FR-S1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LaunchMode {
    /// Plays the clip.
    #[default]
    Trigger,
    /// Plays the clip; launching it again stops the layer.
    Toggle,
    /// Plays the clip while held, then returns to what played before.
    Flash,
    /// Plays the clip for its length, then returns to what played before.
    OneShot,
}

impl LaunchMode {
    pub const ALL: [LaunchMode; 4] = [Self::Trigger, Self::Toggle, Self::Flash, Self::OneShot];

    pub fn name(self) -> &'static str {
        match self {
            Self::Trigger => "trigger",
            Self::Toggle => "toggle",
            Self::Flash => "flash",
            Self::OneShot => "one_shot",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.name() == s)
    }
}

/// How a layer changes clip, as its `transition` parameter and a slot's
/// line name it.
pub const TRANSITIONS: &[&str] = &["cut", "fade", "wipe"];

/// A clip's own transition, from its slot's line in `slots`: the layer
/// uses it when that clip is launched, in place of its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipTransition {
    /// Index into [`TRANSITIONS`].
    pub kind: usize,
    /// In the layer's Transition Unit, above 0; `None`: the layer's
    /// Transition Length (a line may say so with 0, or with no length).
    pub length: Option<f64>,
}

/// One line of a `slots` parameter, as read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotLine<'a> {
    pub slot: usize,
    pub mode: LaunchMode,
    pub transition: Option<ClipTransition>,
    /// The clip's length in beats; 0 when not given.
    pub beats: f64,
    /// May contain commas; empty when not given.
    pub label: &'a str,
}

/// Reads one line of a `slots` parameter: `slot,mode,beats,label`. The
/// mode may be followed by the clip's own transition, `mode/transition`
/// or `mode/transition/length` (`one_shot/fade/0.5`). `None` for a blank
/// line or a `#` comment; an error for a line that cannot be read, which
/// then sets nothing. The layer operator and [`parse_slots`] both read
/// with this, so they agree on every line. Allocates nothing.
pub fn slot_line(line: &str) -> Option<Result<SlotLine<'_>, ()>> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    Some(read_slot_line(line).ok_or(()))
}

fn read_slot_line(line: &str) -> Option<SlotLine<'_>> {
    let mut parts = line.splitn(4, ',').map(str::trim);
    let slot = parts.next()?.parse::<usize>().ok().filter(|s| *s < SLOTS)?;
    let mut field = parts.next().unwrap_or("").split('/').map(str::trim);
    let mode = match field.next() {
        None | Some("") => LaunchMode::Trigger,
        Some(mode) => LaunchMode::parse(mode)?,
    };
    let transition = match field.next() {
        None => None,
        Some(name) => {
            let kind = TRANSITIONS.iter().position(|t| *t == name)?;
            let length = match field.next() {
                None | Some("") => None,
                // 0 is the layer's length too: a cut is written `cut`.
                Some(length) => Some(
                    length
                        .parse::<f64>()
                        .ok()
                        .filter(|l| l.is_finite() && *l >= 0.0)?,
                )
                .filter(|l| *l > 0.0),
            };
            Some(ClipTransition { kind, length })
        }
    };
    if field.next().is_some() {
        return None;
    }
    let beats = match parts.next() {
        None | Some("") => 0.0,
        Some(beats) => beats.parse::<f64>().ok().filter(|b| *b >= 0.0)?,
    };
    Some(SlotLine {
        slot,
        mode,
        transition,
        beats,
        label: parts.next().unwrap_or(""),
    })
}

/// Per-slot clip settings, from a layer's `slots` parameter.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SlotSettings {
    pub mode: LaunchMode,
    /// The clip's own transition (FR-S3): the layer uses it when this
    /// clip is launched. `None`: the layer's.
    pub transition: Option<ClipTransition>,
    /// Clip length in beats; 0 when not given.
    pub beats: f64,
    /// Empty: the source node's name.
    pub label: String,
}

/// Parses a `slots` parameter: one `slot,mode,beats,label` line per slot
/// (the label may contain commas; blank lines and `#` comments are
/// skipped). The mode may be followed by the clip's own transition:
/// `mode/transition` or `mode/transition/length`. Returns the settings by
/// slot and a message per line that could not be read. The layer reads the
/// same lines the same way ([`slot_line`]).
pub fn parse_slots(text: &str) -> (BTreeMap<usize, SlotSettings>, Vec<String>) {
    let mut slots = BTreeMap::new();
    let mut errors = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let Some(read) = slot_line(line) else {
            continue;
        };
        match read.ok() {
            Some(l) => {
                slots.insert(
                    l.slot,
                    SlotSettings {
                        mode: l.mode,
                        transition: l.transition,
                        beats: l.beats,
                        label: l.label.to_owned(),
                    },
                );
            }
            None => errors.push(format!(
                "slots line {}: expected `slot,mode,beats,label` with slot 0–{}, mode trigger, toggle, flash or one_shot, and after the mode at most `/cut`, `/fade` or `/wipe` and `/length`: `{}`",
                n + 1,
                SLOTS - 1,
                line.trim()
            )),
        }
    }
    (slots, errors)
}

/// Writes settings in the form [`parse_slots`] reads, one line per slot in
/// slot order.
pub fn format_slots(slots: &BTreeMap<usize, SlotSettings>) -> String {
    let mut out = String::new();
    for (slot, s) in slots {
        out.push_str(&write_slot_line(*slot, s));
        out.push('\n');
    }
    out
}

/// A number as a `slots` line has it: whole numbers without a fraction.
fn number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// One `slot,mode,beats,label` line (without its line break); the clip's
/// own transition, if any, after its mode.
fn write_slot_line(slot: usize, s: &SlotSettings) -> String {
    let mut mode = s.mode.name().to_owned();
    if let Some(t) = s.transition {
        mode.push('/');
        mode.push_str(TRANSITIONS.get(t.kind).copied().unwrap_or(TRANSITIONS[0]));
        if let Some(length) = t.length.filter(|l| *l > 0.0) {
            mode.push('/');
            mode.push_str(&number(length.max(0.0)));
        }
    }
    // A label is one line, read back trimmed.
    let label = s.label.replace(['\n', '\r'], " ");
    format!("{slot},{mode},{},{}", number(s.beats), label.trim())
}

/// A `slots` parameter with `slot`'s settings replaced by `settings` (the
/// Stage grid's clip editor). The line [`parse_slots`] reads for that slot
/// is rewritten in place, or a line is added; comments, other slots and
/// lines it cannot read are kept as they are.
pub fn with_slot(text: &str, slot: usize, settings: &SlotSettings) -> String {
    let line = write_slot_line(slot, settings);
    // The last readable line for the slot is the one that counts.
    let reads_slot = |l: &str| {
        parse_slots(l)
            .0
            .first_key_value()
            .is_some_and(|(s, _)| *s == slot)
    };
    let mut lines: Vec<&str> = text.lines().collect();
    match lines.iter().rposition(|l| reads_slot(l)) {
        Some(at) => lines[at] = &line,
        None => lines.push(&line),
    }
    let mut out = String::new();
    for l in lines {
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// A clip: the node wired into a layer slot.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub slot: usize,
    pub source: NodeId,
    pub label: String,
    pub mode: LaunchMode,
    /// The clip's own transition, if its slot gives one.
    pub transition: Option<ClipTransition>,
    /// Length in beats; 0 when not given.
    pub beats: f64,
}

/// A layer of a deck.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub node: NodeId,
    pub name: String,
    /// The deck's mixer input it reaches (`layer{input}`), itself or
    /// through its group.
    pub input: usize,
    /// The group it is in ([`Deck::groups`]), if any.
    pub group: Option<usize>,
    /// The mixer it is wired into, the deck's or its group's, and the
    /// input there.
    pub mixer: NodeId,
    pub mixer_input: usize,
    /// Its level: that mixer's opacity for the input ([`LEVELS`]).
    pub level: f64,
    /// What plays: the live `target` once [`Stage::follow_live`] has put
    /// it on, else [`Self::stored`].
    pub target: Option<usize>,
    /// The stored `target` (its fallback value when bound to a channel).
    pub stored: Option<usize>,
    /// Whether `target` follows a channel or an expression rather than
    /// launches.
    pub target_driven: bool,
    /// The SIG node wired into `clock`, if any.
    pub clock: Option<NodeId>,
    /// A clip launched over another takes over its place in time
    /// ([`handover`]).
    pub legato: bool,
    /// Clips by slot, in slot order.
    pub clips: Vec<Clip>,
    /// Problems reading the layer's `slots` parameter.
    pub warnings: Vec<String>,
    /// Its effects: the nodes between it and its mixer, in the order the
    /// picture passes them. Empty until [`Stage::find_chains`].
    pub chain: Vec<NodeId>,
}

impl Layer {
    pub fn clip(&self, slot: usize) -> Option<&Clip> {
        self.clips.iter().find(|c| c.slot == slot)
    }
}

/// Which column the autopilot launches next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AutopilotMode {
    #[default]
    Off,
    Next,
    Random,
    Column(usize),
}

/// When the autopilot moves on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutopilotAfter {
    Beats(u32),
    /// When the longest clip of the playing column ends (its `beats`); the
    /// beat count when no clip there has a length.
    ClipEnd {
        fallback_beats: u32,
    },
}

/// The autopilot's settings, from the mixer (FR-S8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Autopilot {
    pub mode: AutopilotMode,
    pub after: AutopilotAfter,
}

/// A group of layers (FR-S1): an `img.mixer` wired into a deck's layer
/// input, directly or through effects. Its layers composite in it, and
/// what lies between it and the deck is the group's effect chain (FR-S3).
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub mixer: NodeId,
    pub name: String,
    /// The deck's mixer input it reaches.
    pub input: usize,
    /// The group's level: its mixer's `master`.
    pub level: f64,
    /// Its effects: the nodes between its mixer and the deck's. Empty
    /// until [`Stage::find_chains`].
    pub chain: Vec<NodeId>,
}

/// A deck: an `img.mixer` and the layers wired into it.
#[derive(Debug, Clone, PartialEq)]
pub struct Deck {
    pub mixer: NodeId,
    pub name: String,
    /// Marked as the deck the Stage shows.
    pub stage: bool,
    /// This mixer is a group of another deck: the Stage shows it as a
    /// deck of its own only when it is marked.
    pub grouped: bool,
    /// Layers in composite order, bottom first: by mixer input, a group's
    /// layers together in the place of the group's input.
    pub layers: Vec<Layer>,
    /// The deck's groups, by mixer input.
    pub groups: Vec<Group>,
    pub crossfader: f64,
    pub master: f64,
    pub autopilot: Autopilot,
    /// The deck's effects: the nodes its picture passes after its mixer,
    /// as far as there is one way to go. Empty until
    /// [`Stage::find_chains`].
    pub chain: Vec<NodeId>,
}

impl Deck {
    /// The deck's faders, as (node, parameter): its crossfader and master,
    /// each group's level and each layer's level. Allocates nothing.
    pub fn faders(&self) -> impl Iterator<Item = (NodeId, &'static str)> + '_ {
        [(self.mixer, "crossfader"), (self.mixer, "master")]
            .into_iter()
            .chain(self.groups.iter().map(|g| (g.mixer, "master")))
            .chain(self.layers.iter().map(|l| (l.mixer, LEVELS[l.mixer_input])))
    }

    /// Columns the grid shows: one past the highest slot with a clip.
    pub fn columns(&self) -> usize {
        self.layers
            .iter()
            .flat_map(|l| l.clips.iter().map(|c| c.slot + 1))
            .max()
            .unwrap_or(0)
    }

    /// The clock the deck follows: the first layer's (bottom up) that has
    /// one.
    pub fn clock(&self) -> Option<NodeId> {
        self.layers.iter().find_map(|l| l.clock)
    }

    /// The column most layers target (the lowest on a tie), if any layer
    /// plays.
    pub fn current_column(&self) -> Option<usize> {
        let mut counts = [0usize; SLOTS];
        for t in self.layers.iter().filter_map(|l| l.target) {
            counts[t] += 1;
        }
        let best = counts.iter().copied().max().filter(|n| *n > 0)?;
        counts.iter().position(|n| *n == best)
    }

    pub fn layer(&self, node: NodeId) -> Option<&Layer> {
        self.layers.iter().find(|l| l.node == node)
    }

    /// The layers of group `group` ([`Self::groups`]), bottom first.
    pub fn group_layers(&self, group: usize) -> impl Iterator<Item = &Layer> {
        self.layers.iter().filter(move |l| l.group == Some(group))
    }
}

/// The Stage model of a network.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stage {
    /// Every deck, in node ID order.
    pub decks: Vec<Deck>,
}

fn param<'a>(net: &'a Network, reg: &'a Registry, node: NodeId, name: &str) -> Option<&'a Value> {
    net.param_value(reg, node, name)
}

fn int(net: &Network, reg: &Registry, node: NodeId, name: &str) -> i64 {
    param(net, reg, node, name)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
        .unwrap_or(0)
}

fn float(net: &Network, reg: &Registry, node: NodeId, name: &str) -> f64 {
    param(net, reg, node, name)
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

fn text<'a>(net: &'a Network, reg: &'a Registry, node: NodeId, name: &str) -> &'a str {
    param(net, reg, node, name)
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// The source of `node`'s input `socket`.
fn source(net: &Network, node: NodeId, socket: &str) -> Option<NodeId> {
    net.inputs_of(node)
        .find(|(name, _)| *name == socket)
        .map(|(_, src)| src.node)
}

/// The layer feeding a mixer input: the source itself, or the one layer
/// upstream of it through effects. An effect may have other things wired
/// into it (a mask, a clock) and may be a Pack, whose inner nodes are what
/// the cooked network has in its place: the same layer is found in the
/// network as written and in the one that cooks. Two layers upstream (a
/// blend of two) are no layer of this input. Nothing is looked for above a
/// layer, nor further than [`MAX_UPSTREAM`] nodes.
///
/// `groups`: a mixer upstream, with no layer beside it, is found as a
/// layer is (the input's group, [`Group`]), and nothing is looked for above
/// it; otherwise it is looked through as an effect.
///
/// `own`: the mixer is a node of the project's own network. A layer inside
/// a Pack (in a cooked network) is then part of an effect and is looked
/// through, as the instance is in the network as written. `seen` and
/// `todo` are scratch space.
fn find_layer<'a>(
    net: &'a Network,
    source: NodeId,
    own: bool,
    groups: bool,
    seen: &mut BTreeSet<NodeId>,
    todo: &mut Vec<NodeId>,
) -> Option<&'a Node> {
    let mut found: Option<&Node> = None;
    // The one mixer met, and whether a second was.
    let mut mixer: Option<&Node> = None;
    let mut mixers = false;
    seen.clear();
    seen.insert(source);
    todo.clear();
    todo.push(source);
    while let Some(id) = todo.pop() {
        let n = net.node(id)?;
        let part_of_an_effect = own && is_inner(id);
        if n.type_id == LAYER && !part_of_an_effect {
            if found.is_some_and(|f| f.id != n.id) {
                return None;
            }
            found = Some(n);
            continue;
        }
        if groups && n.type_id == MIXER && !part_of_an_effect {
            mixers |= mixer.is_some_and(|m| m.id != n.id);
            mixer = Some(n);
            continue;
        }
        for (_, from) in net.inputs_of(id) {
            if seen.insert(from.node) {
                if seen.len() > MAX_UPSTREAM {
                    return None;
                }
                todo.push(from.node);
            }
        }
    }
    // A layer beside a mixer is the input's layer, as it was before there
    // were groups; two mixers are no group.
    found.or(if mixers { None } else { mixer })
}

/// The nodes between `layer` (a layer, or a group's mixer) and the mixer
/// input its picture reaches through `source`, first the one next to the
/// layer: the shortest way, by the order of the inputs where two are as
/// short. What else is wired into an effect (a mask, a clock) is not on it.
fn effects(net: &Network, source: NodeId, layer: NodeId) -> Vec<NodeId> {
    // Each node with the one after it towards the mixer.
    let mut after: BTreeMap<NodeId, Option<NodeId>> = BTreeMap::from([(source, None)]);
    let mut todo = VecDeque::from([source]);
    while let Some(id) = todo.pop_front() {
        if id == layer {
            return std::iter::successors(after[&id], |n| after[n]).collect();
        }
        for (_, from) in net.inputs_of(id) {
            after.entry(from.node).or_insert_with(|| {
                todo.push_back(from.node);
                Some(id)
            });
        }
    }
    Vec::new()
}

/// The nodes the picture of `mixer` passes, in order: the one node that
/// reads it, the one that reads that, and so on. It ends where nothing or
/// more than one node reads the picture, before another mixer or a layer
/// (this deck is a clip there), and before a node that gives no picture on
/// (an output window, a recorder).
fn deck_chain(net: &Network, reg: &Registry, mixer: NodeId) -> Vec<NodeId> {
    // The node that reads each node's outputs; `None`: more than one does.
    let mut readers: BTreeMap<NodeId, Option<NodeId>> = BTreeMap::new();
    for wire in net.wires() {
        let reader = readers.entry(wire.from.node).or_insert(Some(wire.to.node));
        if *reader != Some(wire.to.node) {
            *reader = None;
        }
    }
    let effect = |n: &Node| {
        n.type_id != MIXER
            && n.type_id != LAYER
            && reg
                .get(&n.type_id)
                .is_some_and(|s| !s.sink && s.outputs.iter().any(|o| o.wire == WireType::Img))
    };
    let mut chain: Vec<NodeId> = Vec::new();
    let mut at = mixer;
    while let Some(Some(next)) = readers.get(&at)
        && !chain.contains(next)
        && net.node(*next).is_some_and(effect)
    {
        chain.push(*next);
        at = *next;
    }
    chain
}

impl Stage {
    pub fn read(net: &Network, reg: &Registry) -> Self {
        let mut decks: Vec<Deck> = net
            .nodes()
            .filter(|n| n.type_id == MIXER)
            .map(|m| read_deck(net, reg, m))
            .collect();
        // Of the project's own decks: a mixer inside a Pack is part of an
        // effect, and the network as written does not have it.
        let groups: BTreeSet<NodeId> = decks
            .iter()
            .filter(|d| !is_inner(d.mixer))
            .flat_map(|d| d.groups.iter().map(|g| g.mixer))
            .collect();
        for deck in &mut decks {
            deck.grouped = groups.contains(&deck.mixer);
        }
        Self { decks }
    }

    /// Finds the effects of the deck the Stage shows ([`Deck::chain`] and
    /// those of its layers and groups), for the tab that lists them:
    /// [`Self::read`] leaves them out, as the show reads a stage at every
    /// edit and has no use for them.
    pub fn find_chains(&mut self, net: &Network, reg: &Registry) {
        let Some(shown) = self.deck().map(|d| d.mixer) else {
            return;
        };
        let Some(deck) = self.decks.iter_mut().find(|d| d.mixer == shown) else {
            return;
        };
        let way = |mixer: NodeId, input: usize, to: NodeId| {
            source(net, mixer, &format!("layer{input}"))
                .map_or_else(Vec::new, |src| effects(net, src, to))
        };
        for l in &mut deck.layers {
            l.chain = way(l.mixer, l.mixer_input, l.node);
        }
        for g in &mut deck.groups {
            g.chain = way(shown, g.input, g.mixer);
        }
        deck.chain = deck_chain(net, reg, shown);
    }

    /// The deck the Stage shows: the one marked `stage`, else the first
    /// that is not a group of another, else the first, of the decks in the
    /// project's own network. A deck inside a Pack (in a cooked network)
    /// is never it: the network as written, which the Stage tab reads,
    /// does not have it.
    pub fn deck(&self) -> Option<&Deck> {
        let mut own = self.own_decks();
        own.clone()
            .find(|d| d.stage)
            .or_else(|| own.clone().find(|d| !d.grouped))
            .or_else(|| own.next())
    }

    /// The decks of the project's own network, the Stage's and the others
    /// (a group is one too): a deck inside a Pack is part of an effect,
    /// and the network as written does not have it. A group's layers and
    /// faders are in its own deck and in the deck it is a group of.
    pub fn own_decks(&self) -> impl Iterator<Item = &Deck> + Clone {
        self.decks.iter().filter(|d| !is_inner(d.mixer))
    }

    /// Puts what plays on every layer: `live` gives a layer's live
    /// `target` ([`target_of`] its value), and a layer without one plays
    /// its stored target. Live values do not change the network, so a
    /// model cached by revision calls this every frame; it allocates
    /// nothing.
    pub fn follow_live(&mut self, live: impl Fn(NodeId) -> Option<Option<usize>>) {
        for layer in self.decks.iter_mut().flat_map(|d| d.layers.iter_mut()) {
            layer.target = live(layer.node).unwrap_or(layer.stored);
        }
    }
}

/// The slot a `target` value plays (`None`: stopped), or `None` when the
/// value is not a number.
pub fn target_of(value: &Value) -> Option<Option<usize>> {
    let t = value
        .as_i64()
        .or_else(|| value.as_f64().map(|f| f.round() as i64))?;
    Some(usize::try_from(t).ok().filter(|t| *t < SLOTS))
}

/// What a number on `target` plays, as a `target` value: the slot it
/// rounds to, as the Layer reads a channel or an expression, or -1 when
/// that is no slot. A take keeps this, so a channel that moves within a
/// slot is no change.
pub fn played(target: f64) -> f64 {
    let slot = target.round() as i64;
    if (0..SLOTS as i64).contains(&slot) {
        slot as f64
    } else {
        -1.0
    }
}

/// A launch: what plays on a layer from now (`None` stops it). Plain data
/// a performer action or the clock produces ([`Launcher`]) and the app
/// applies in one place as the live value of the layer's `target` (A80);
/// a show thread can receive the same commands over a channel (A78).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Launch {
    pub layer: NodeId,
    pub target: Option<usize>,
}

impl Launch {
    /// The `target` value it sets: the slot, or -1 to stop. A number, so
    /// building one allocates nothing.
    pub fn value(self) -> Value {
        self.target.map_or(json!(-1), |t| json!(t))
    }
}

fn read_deck(net: &Network, reg: &Registry, mixer: &Node) -> Deck {
    let id = mixer.id;
    let own = !is_inner(id);
    let mut layers = Vec::new();
    let mut groups = Vec::new();
    let (mut seen, mut todo) = (BTreeSet::new(), Vec::new());
    for input in 0..SLOTS {
        let Some(src) = source(net, id, &format!("layer{input}")) else {
            continue;
        };
        let Some(found) = find_layer(net, src, own, true, &mut seen, &mut todo) else {
            continue;
        };
        if found.type_id == LAYER {
            layers.push(read_layer(net, reg, found, (id, input), input, None));
            continue;
        }
        // A mixer: a group, unless it is this deck (through a feedback).
        if found.id == id {
            continue;
        }
        let group = groups.len();
        groups.push(Group {
            mixer: found.id,
            name: found.name.clone(),
            input,
            level: float(net, reg, found.id, "master"),
            chain: Vec::new(),
        });
        for inner in 0..SLOTS {
            let Some(src) = source(net, found.id, &format!("layer{inner}")) else {
                continue;
            };
            // A mixer further up is an effect of that layer: groups do
            // not nest.
            if let Some(layer) = find_layer(net, src, own, false, &mut seen, &mut todo) {
                let at = (found.id, inner);
                layers.push(read_layer(net, reg, layer, at, input, Some(group)));
            }
        }
    }
    let beats = int(net, reg, id, "autopilot_beats").clamp(1, i64::from(u32::MAX)) as u32;
    let mode = match text(net, reg, id, "autopilot") {
        "next" => AutopilotMode::Next,
        "random" => AutopilotMode::Random,
        "column" => {
            AutopilotMode::Column(int(net, reg, id, "autopilot_column").clamp(0, 15) as usize)
        }
        _ => AutopilotMode::Off,
    };
    let after = match text(net, reg, id, "autopilot_after") {
        "clip_end" => AutopilotAfter::ClipEnd {
            fallback_beats: beats,
        },
        _ => AutopilotAfter::Beats(beats),
    };
    Deck {
        mixer: id,
        name: mixer.name.clone(),
        stage: param(net, reg, id, "stage")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        grouped: false,
        layers,
        groups,
        crossfader: float(net, reg, id, "crossfader"),
        master: float(net, reg, id, "master"),
        autopilot: Autopilot { mode, after },
        chain: Vec::new(),
    }
}

fn read_layer(
    net: &Network,
    reg: &Registry,
    layer: &Node,
    (mixer, mixer_input): (NodeId, usize),
    input: usize,
    group: Option<usize>,
) -> Layer {
    let id = layer.id;
    let (settings, warnings) = parse_slots(text(net, reg, id, "slots"));
    let mut clips = Vec::new();
    for slot in 0..SLOTS {
        let Some(src) = source(net, id, &format!("clip{slot}")) else {
            continue;
        };
        let s = settings.get(&slot).cloned().unwrap_or_default();
        let label = if s.label.is_empty() {
            net.node(src).map(|n| n.name.clone()).unwrap_or_default()
        } else {
            s.label
        };
        clips.push(Clip {
            slot,
            source: src,
            label,
            mode: s.mode,
            transition: s.transition,
            beats: s.beats,
        });
    }
    let target = usize::try_from(int(net, reg, id, "target"))
        .ok()
        .filter(|t| *t < SLOTS);
    let driven = layer
        .params
        .get("target")
        .is_some_and(|p| p.bind.is_some() || p.expr.is_some());
    Layer {
        node: id,
        name: layer.name.clone(),
        input,
        group,
        mixer,
        mixer_input,
        level: float(net, reg, mixer, LEVELS[mixer_input]),
        target,
        stored: target,
        target_driven: driven,
        clock: source(net, id, "clock"),
        legato: param(net, reg, id, "legato")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        clips,
        warnings,
        chain: Vec::new(),
    }
}

/// A layer's state as its status line reports it (`img.layer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerStatus {
    pub playing: Option<usize>,
    /// The clip fading out while a transition runs.
    pub from: Option<usize>,
    /// A launch waiting for its beat or bar: `Some(None)` is a queued stop.
    pub queued: Option<Option<usize>>,
}

impl LayerStatus {
    /// Reads `playing 2`, `playing 2 · from 0` or `playing none · queued 3`.
    pub fn parse(status: &str) -> Option<Self> {
        let slot = |s: &str| match s.trim() {
            "none" => Some(None),
            n => n.parse::<usize>().ok().map(Some),
        };
        let mut parts = status.split(" · ");
        let playing = slot(parts.next()?.strip_prefix("playing ")?)?;
        let (mut from, mut queued) = (None, None);
        for part in parts {
            if let Some(f) = part.strip_prefix("from ") {
                from = slot(f)?;
            } else {
                queued = Some(slot(part.strip_prefix("queued ")?)?);
            }
        }
        Some(Self {
            playing,
            from,
            queued,
        })
    }
}

/// The edit that stores `target` as what `layer` plays (`None`: stopped):
/// an ordinary undoable edit, for the agent and cues. Stage launches are
/// live values instead ([`Launch`]).
pub fn set_target(layer: NodeId, target: Option<usize>) -> Edit {
    Edit::SetParam {
        node: layer,
        param: "target".into(),
        value: Some(Param::constant(Launch { layer, target }.value())),
    }
}

/// A clip played for a while, then the layer returns to `back_to`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Return {
    layer: NodeId,
    slot: usize,
    back_to: Option<usize>,
    /// Beat position to return at; `None` while a flash is held.
    at: Option<f64>,
}

/// The launch of `target` on `layer`.
fn go(layer: NodeId, target: Option<usize>) -> Launch {
    Launch { layer, target }
}

/// Launch logic over a deck: performer actions and the clock in,
/// [`Launch`] commands out. Reads what plays from the layers' `target`
/// (live, after [`Stage::follow_live`]). Holds the state that is app
/// behaviour rather than graph state (held flashes, pending one-shot
/// returns, the autopilot's timing).
#[derive(Debug, Clone, Default)]
pub struct Launcher {
    returns: Vec<Return>,
    /// The column the autopilot launched last and the beat it did.
    autopilot: Option<(Option<usize>, f64)>,
    rng: u64,
    /// The beat position last seen ([`Self::clock`]).
    seen: Option<f64>,
    /// The show's time at the last [`Self::frame`], and how long that
    /// frame was, in seconds.
    last: Option<(f64, f64)>,
}

/// The fastest tempo a beat position is taken to run at (a Beat goes to
/// 999 BPM).
const FASTEST_BPM: f64 = 1000.0;

/// Whether a beat position that moved by `beats` in `seconds` did not run
/// there but was set there: a Beat held by Start/Stop Sync that is let go
/// far on in its session, a Link session joined, a new song position. What
/// waits a number of beats waits on, as it does when a clock jumps back.
pub fn leapt(beats: f64, seconds: f64) -> bool {
    beats > seconds * FASTEST_BPM / 60.0 + 0.5
}

impl Launcher {
    /// Takes in the beat position `now`. Returns and the autopilot wait
    /// for a beat position, and a clock may jump back (it is reset, a Link
    /// session is joined, the deck gets another clock): what waits is
    /// moved back as far, so it still waits the beats it had left and not
    /// until the clock has caught up.
    fn clock(&mut self, now: f64) {
        if let Some(seen) = self.seen
            && now < seen
        {
            self.moved(now - seen);
        }
        self.seen = Some(now);
    }

    /// The clock was set `by` beats on (or back): so is all that waits.
    fn moved(&mut self, by: f64) {
        for at in self.returns.iter_mut().filter_map(|r| r.at.as_mut()) {
            *at += by;
        }
        if let Some((_, since)) = &mut self.autopilot {
            *since += by;
        }
    }

    /// A frame of the show starts at `time` seconds with the clock at beat
    /// `now`; call before its presses and [`Self::tick`]. Takes in a clock
    /// that jumped on ([`leapt`]), as [`Self::clock`] does one that jumped
    /// back: a one-shot must not return, nor the autopilot launch, because
    /// the clock was set.
    pub fn frame(&mut self, now: f64, time: f64) {
        let (before, previous) = self.last.unwrap_or((time, 0.0));
        let dt = (time - before).max(0.0);
        self.last = Some((time, dt));
        // The position was read at the frame before: after a slow frame
        // the beats that went by in it show one frame later.
        if let Some(seen) = self.seen
            && leapt(now - seen, dt + previous)
        {
            self.moved(now - seen);
            self.seen = Some(now);
        }
    }

    /// A clip pressed at beat position `now`: what its launch mode does.
    pub fn press(&mut self, layer: &Layer, slot: usize, now: f64) -> Vec<Launch> {
        self.clock(now);
        let Some(clip) = layer.clip(slot) else {
            return Vec::new();
        };
        match clip.mode {
            LaunchMode::Trigger => {
                self.forget(layer.node);
                vec![go(layer.node, Some(slot))]
            }
            LaunchMode::Toggle => {
                self.forget(layer.node);
                let next = (layer.target != Some(slot)).then_some(slot);
                vec![go(layer.node, next)]
            }
            LaunchMode::Flash | LaunchMode::OneShot => {
                // Pressed again while it plays: return to the original clip.
                let back_to = self
                    .returns
                    .iter()
                    .find(|r| r.layer == layer.node)
                    .map_or(layer.target, |r| r.back_to);
                self.forget(layer.node);
                let at = (clip.mode == LaunchMode::OneShot).then(|| {
                    let beats = if clip.beats > 0.0 {
                        clip.beats
                    } else {
                        DEFAULT_ONE_SHOT_BEATS
                    };
                    now + beats
                });
                self.returns.push(Return {
                    layer: layer.node,
                    slot,
                    back_to,
                    at,
                });
                vec![go(layer.node, Some(slot))]
            }
        }
    }

    /// A clip released: a held flash returns to what played before.
    pub fn release(&mut self, layer: &Layer, slot: usize) -> Vec<Launch> {
        let Some(i) = self
            .returns
            .iter()
            .position(|r| r.layer == layer.node && r.slot == slot && r.at.is_none())
        else {
            return Vec::new();
        };
        let r = self.returns.remove(i);
        if layer.target == Some(slot) {
            vec![go(layer.node, r.back_to)]
        } else {
            Vec::new()
        }
    }

    /// Stops one layer.
    pub fn stop(&mut self, layer: &Layer) -> Vec<Launch> {
        self.forget(layer.node);
        vec![go(layer.node, None)]
    }

    /// Stops every layer of the deck.
    pub fn stop_all(&mut self, deck: &Deck) -> Vec<Launch> {
        self.returns.clear();
        deck.layers.iter().map(|l| go(l.node, None)).collect()
    }

    /// Launches column `column` on every layer of the deck at once:
    /// layers with a clip there play it, the others stop. Layers
    /// already there are left alone; layers whose target follows a channel
    /// are skipped.
    pub fn column(&mut self, deck: &Deck, column: usize, now: f64) -> Vec<Launch> {
        self.clock(now);
        self.autopilot = Some((Some(column), now));
        let mut launches = Vec::new();
        for l in deck.layers.iter().filter(|l| !l.target_driven) {
            let next = l.clip(column).map(|c| c.slot);
            self.forget(l.node);
            if l.target != next {
                launches.push(go(l.node, next));
            }
        }
        launches
    }

    /// Whether the launcher acts on the clock without input: a one-shot
    /// or flash waiting to return, or the autopilot running. The app keeps
    /// frames coming while it is.
    pub fn busy(&self) -> bool {
        !self.returns.is_empty() || self.autopilot.is_some()
    }

    /// What `layer` returns to while a held flash or a one-shot plays on
    /// it (`Some(None)`: back to stopped), else `None`. Save stores this
    /// rather than the passing clip.
    pub fn resting(&self, layer: NodeId) -> Option<Option<usize>> {
        self.returns
            .iter()
            .find(|r| r.layer == layer)
            .map(|r| r.back_to)
    }

    /// Drops `layer`'s pending return (a held flash, a one-shot): something
    /// else now decides what it plays.
    pub fn forget(&mut self, layer: NodeId) {
        self.returns.retain(|r| r.layer != layer);
    }

    /// One frame at beat position `now`: one-shots whose length has passed
    /// return, and the autopilot launches its next column when due.
    pub fn tick(&mut self, deck: &Deck, now: f64) -> Vec<Launch> {
        self.clock(now);
        let mut launches = Vec::new();
        self.returns.retain(|r| {
            let Some(at) = r.at else { return true };
            if now < at {
                return true;
            }
            // Only if nothing else was launched on the layer meanwhile.
            if deck
                .layer(r.layer)
                .is_some_and(|l| l.target == Some(r.slot))
            {
                launches.push(go(r.layer, r.back_to));
            }
            false
        });
        launches.extend(self.autopilot_tick(deck, now));
        launches
    }

    fn autopilot_tick(&mut self, deck: &Deck, now: f64) -> Vec<Launch> {
        let columns = deck.columns();
        if deck.autopilot.mode == AutopilotMode::Off || columns == 0 {
            self.autopilot = None;
            return Vec::new();
        }
        let current = deck.current_column();
        let Some((last, since)) = self.autopilot else {
            // Switched on: start counting from now.
            self.autopilot = Some((current, now));
            return Vec::new();
        };
        let playing = last.or(current);
        let wait = match deck.autopilot.after {
            AutopilotAfter::Beats(n) => f64::from(n),
            AutopilotAfter::ClipEnd { fallback_beats } => playing
                .map(|c| {
                    deck.layers
                        .iter()
                        .filter_map(|l| l.clip(c))
                        .map(|c| c.beats)
                        .fold(0.0, f64::max)
                })
                .filter(|b| *b > 0.0)
                .unwrap_or(f64::from(fallback_beats)),
        };
        if now - since < wait {
            return Vec::new();
        }
        let next = match deck.autopilot.mode {
            AutopilotMode::Next => playing.map_or(0, |c| (c + 1) % columns),
            AutopilotMode::Random => self.random_column(columns, playing),
            AutopilotMode::Column(c) => c,
            AutopilotMode::Off => unreachable!("handled above"),
        };
        self.column(deck, next, now)
    }

    /// A column other than `playing` (when there is another), from a fixed
    /// pseudo-random sequence so a set replays the same way.
    fn random_column(&mut self, columns: usize, playing: Option<usize>) -> usize {
        // SplitMix64.
        self.rng = self.rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        match playing {
            Some(p) if columns > 1 => (p + 1 + (z % (columns as u64 - 1)) as usize) % columns,
            _ => (z % columns as u64) as usize,
        }
    }
}

/// The beat position of a clock's channels (`beat` + `beat_phase`), or
/// seconds at 120 BPM when there is no clock.
pub fn beat_position(beat: Option<f32>, beat_phase: Option<f32>, seconds: f64) -> f64 {
    match beat {
        Some(b) => f64::from(b) + f64::from(beat_phase.unwrap_or(0.0)),
        None => seconds * 2.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsr_core::graph::{Endpoint, Wire};

    /// A number on `target` plays the slot the Layer rounds it to.
    #[test]
    fn a_number_on_target_plays_the_slot_it_rounds_to() {
        for (v, slot) in [
            (0.0, 0.0),
            (0.4, 0.0),
            (0.5, 1.0),
            (2.6, 3.0),
            (15.4, 15.0),
            (15.5, -1.0),
            (40.0, -1.0),
            (-0.4, 0.0),
            (-0.6, -1.0),
            (-1.0, -1.0),
        ] {
            assert_eq!(played(v), slot, "{v}");
            let value = json!(v);
            let read = target_of(&value).unwrap().map_or(-1.0, |s| s as f64);
            assert_eq!(read, slot, "as the Stage reads a live target: {v}");
        }
    }

    /// The names by input are the Mixer's own parameters.
    #[test]
    fn the_mixers_parameters_by_input_exist() {
        let f = Fixture::new();
        let mixer = f.reg.get(MIXER).unwrap();
        for names in [LEVELS, BLENDS, SIDES] {
            for (i, name) in names.iter().enumerate() {
                assert!(name.ends_with(&i.to_string()), "{name} is input {i}'s");
                assert!(
                    mixer.params.iter().any(|p| p.name == *name),
                    "the Mixer has {name}"
                );
            }
        }
    }

    /// A network and the live `target` values launches set on it (as the
    /// app's engine holds them): launches never edit the network.
    struct Fixture {
        reg: Registry,
        net: Network,
        live: BTreeMap<NodeId, Value>,
    }

    impl Fixture {
        fn new() -> Self {
            let mut reg = Registry::default();
            lsr_ops_img::register(&mut reg);
            lsr_ops_sig::register(&mut reg);
            Self {
                reg,
                net: Network::default(),
                live: BTreeMap::new(),
            }
        }

        fn node(&mut self, ty: &str, name: &str, params: &[(&str, Value)]) -> NodeId {
            let id = self.net.alloc_id();
            self.net
                .apply(
                    &self.reg,
                    Edit::AddNode {
                        node: Node::new(id, ty, name),
                    },
                )
                .unwrap();
            for (p, v) in params {
                self.set(id, p, v.clone());
            }
            id
        }

        fn set(&mut self, node: NodeId, p: &str, v: Value) {
            self.net
                .apply(
                    &self.reg,
                    Edit::SetParam {
                        node,
                        param: p.into(),
                        value: Some(Param::constant(v)),
                    },
                )
                .unwrap();
        }

        fn wire(&mut self, from: NodeId, to: NodeId, input: &str) {
            self.net
                .apply(
                    &self.reg,
                    Edit::Connect {
                        wire: Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, input)),
                    },
                )
                .unwrap();
        }

        fn apply(&mut self, launches: Vec<Launch>) {
            for l in launches {
                self.live.insert(l.layer, l.value());
            }
        }

        fn deck(&self) -> Deck {
            let mut stage = Stage::read(&self.net, &self.reg);
            stage.follow_live(|n| self.live.get(&n).and_then(target_of));
            stage.deck().unwrap().clone()
        }
    }

    /// Two layers × three columns; layer 1 reaches the mixer through a
    /// Level; slot settings on layer 0; a clock on layer 1.
    fn two_layers() -> (Fixture, [NodeId; 3]) {
        let mut f = Fixture::new();
        let clock = f.node("sig.beat", "clock", &[]);
        let mixer = f.node("img.mixer", "deck", &[]);
        let l0 = f.node(
            "img.layer",
            "backs",
            &[(
                "slots",
                json!("0,trigger,0,Tunnel\n1,one_shot,2,Hit\n# comment\n2,flash,,Strobe, white"),
            )],
        );
        let l1 = f.node("img.layer", "fronts", &[("target", json!(1))]);
        let level = f.node("img.level", "fx", &[]);
        f.wire(l0, mixer, "layer0");
        f.wire(l1, level, "in");
        f.wire(level, mixer, "layer1");
        f.wire(clock, l1, "clock");
        for (layer, slots) in [(l0, [0, 1, 2]), (l1, [0, 1, 4])] {
            for s in slots {
                let c = f.node("img.noise", &format!("n{}_{s}", layer.0), &[]);
                f.wire(c, layer, &format!("clip{s}"));
            }
        }
        (f, [mixer, l0, l1])
    }

    /// A layer is found through effects that have more wired into them
    /// than the picture (a second image, as the nodes inside a Pack have),
    /// by two paths, and not when two layers meet before the mixer.
    #[test]
    fn a_layer_is_found_through_effects_with_several_inputs() {
        let mut f = Fixture::new();
        let mixer = f.node("img.mixer", "deck", &[]);
        let layers: Vec<NodeId> = (0..3)
            .map(|i| f.node("img.layer", &format!("layer{i}"), &[]))
            .collect();
        // Input 0: layer0 → level → a glow (the level and its blur, two
        // paths to the one layer) → a texture laid over it (a generator,
        // with no layer above).
        let level = f.node("img.level", "fx", &[]);
        let blur = f.node("img.blur", "soft", &[]);
        let glow = f.node("img.composite", "glow", &[]);
        let grain = f.node("img.noise", "grain", &[]);
        let textured = f.node("img.composite", "textured", &[]);
        f.wire(layers[0], level, "in");
        f.wire(level, blur, "in");
        f.wire(level, glow, "a");
        f.wire(blur, glow, "b");
        f.wire(glow, textured, "a");
        f.wire(grain, textured, "b");
        f.wire(textured, mixer, "layer0");
        // Input 1: a blend of two layers is neither's.
        let both = f.node("img.composite", "both", &[]);
        f.wire(layers[1], both, "a");
        f.wire(layers[2], both, "b");
        f.wire(both, mixer, "layer1");
        // Input 2: a generator, with no layer above it.
        let lone = f.node("img.noise", "lone", &[]);
        f.wire(lone, mixer, "layer2");
        let mut stage = Stage::read(&f.net, &f.reg);
        stage.find_chains(&f.net, &f.reg);
        let deck = stage.deck().unwrap();
        assert_eq!(
            deck.layers
                .iter()
                .map(|l| (l.node, l.input))
                .collect::<Vec<_>>(),
            [(layers[0], 0)]
        );
        // Its effects: the short way, without the blur and the grain.
        assert_eq!(deck.layers[0].chain, [level, glow, textured]);
    }

    /// The deck's own effects follow its mixer for as long as one node
    /// reads the picture.
    #[test]
    fn the_decks_effects_are_the_nodes_after_its_mixer() {
        let (mut f, [mixer, ..]) = two_layers();
        let chains = |f: &Fixture| {
            let mut stage = Stage::read(&f.net, &f.reg);
            stage.find_chains(&f.net, &f.reg);
            stage.deck().unwrap().clone()
        };
        assert_eq!(chains(&f).chain, []);
        assert_eq!(chains(&f).layers[0].chain, []);
        assert_eq!(chains(&f).layers[1].chain.len(), 1);
        let [grade, soft, left, right] =
            ["grade", "soft", "left", "right"].map(|n| f.node("img.level", n, &[]));
        f.wire(mixer, grade, "in");
        f.wire(grade, soft, "in");
        f.wire(soft, left, "in");
        assert_eq!(chains(&f).chain, [grade, soft, left]);
        f.wire(soft, right, "in");
        assert_eq!(chains(&f).chain, [grade, soft], "two go on from there");

        // A clip of another deck's layer: that layer is no effect of it.
        let (mut f, [mixer, ..]) = two_layers();
        let grade = f.node("img.level", "grade", &[]);
        let host = f.node("img.layer", "host", &[]);
        f.wire(mixer, grade, "in");
        f.wire(grade, host, "clip0");
        f.set(mixer, "stage", json!(true));
        assert_eq!(chains(&f).chain, [grade]);
    }

    /// A cooked network, with the nodes of Packs in it (their IDs say
    /// so): a layer inside a Pack on the way to one of the project's own
    /// mixers is part of an effect, and the layer behind it is the deck's;
    /// a mixer inside a Pack keeps its layer but is never the Stage's deck.
    #[test]
    fn layers_and_decks_inside_packs_are_not_the_stages() {
        const INNER: u64 = 1 << 62;
        let mut f = Fixture::new();
        let mixer = f.node("img.mixer", "deck", &[]);
        let layer = f.node("img.layer", "layer", &[]);
        let add = |f: &mut Fixture, id: u64, ty: &str, name: &str| {
            let node = Node::new(NodeId(INNER | id), ty, name);
            f.net.apply(&f.reg, Edit::AddNode { node }).unwrap();
            NodeId(INNER | id)
        };
        // An effect Pack that switches between its input and a texture.
        let switch = add(&mut f, 1, "img.layer", "fx1__switch");
        let grain = add(&mut f, 2, "img.noise", "fx1__grain");
        f.wire(layer, switch, "clip0");
        f.wire(grain, switch, "clip1");
        f.wire(switch, mixer, "layer0");
        // A Pack with a deck of its own, marked as the Stage's.
        let inner_mixer = add(&mut f, 3, "img.mixer", "sub1__deck");
        let inner_layer = add(&mut f, 4, "img.layer", "sub1__layer");
        f.wire(inner_layer, inner_mixer, "layer0");
        f.set(inner_mixer, "stage", json!(true));
        let stage = Stage::read(&f.net, &f.reg);
        assert_eq!(stage.decks.len(), 2);
        let deck = stage.deck().unwrap();
        assert_eq!(deck.mixer, mixer, "not the one inside the Pack");
        assert_eq!(
            deck.layers.iter().map(|l| l.node).collect::<Vec<_>>(),
            [layer],
            "through the Pack's own layer"
        );
        let sub = stage.decks.iter().find(|d| d.mixer == inner_mixer).unwrap();
        assert_eq!(sub.layers[0].node, inner_layer);
        // With no deck of the project's own there is none.
        f.net.apply(&f.reg, Edit::RemoveNode { id: mixer }).unwrap();
        assert!(Stage::read(&f.net, &f.reg).deck().is_none());
    }

    #[test]
    fn reads_decks_layers_clips_and_columns_from_the_graph() {
        let (f, [mixer, l0, l1]) = two_layers();
        let stage = Stage::read(&f.net, &f.reg);
        assert_eq!(stage.decks.len(), 1);
        let deck = stage.deck().unwrap();
        assert_eq!(deck.mixer, mixer);
        assert_eq!(
            deck.layers
                .iter()
                .map(|l| (l.node, l.input))
                .collect::<Vec<_>>(),
            [(l0, 0), (l1, 1)],
            "the second layer is found through its effect"
        );
        assert_eq!(deck.columns(), 5);
        assert_eq!(deck.clock(), deck.layers[1].clock);
        assert!(deck.clock().is_some());
        let backs = &deck.layers[0];
        assert_eq!(backs.target, None);
        assert_eq!(
            backs
                .clips
                .iter()
                .map(|c| (c.slot, c.label.as_str(), c.mode, c.beats))
                .collect::<Vec<_>>(),
            [
                (0, "Tunnel", LaunchMode::Trigger, 0.0),
                (1, "Hit", LaunchMode::OneShot, 2.0),
                (2, "Strobe, white", LaunchMode::Flash, 0.0),
            ]
        );
        assert!(backs.warnings.is_empty(), "{:?}", backs.warnings);
        // Without settings a clip is a trigger named after its node.
        assert_eq!(
            deck.layers[1].clip(4).unwrap().label,
            format!("n{}_4", l1.0)
        );
        assert_eq!(deck.layers[1].target, Some(1));
        assert_eq!(deck.current_column(), Some(1));
        assert_eq!(deck.autopilot.mode, AutopilotMode::Off);
    }

    #[test]
    fn the_marked_deck_is_shown() {
        let (mut f, [mixer, ..]) = two_layers();
        let other = f.node("img.mixer", "deck2", &[("stage", json!(true))]);
        let stage = Stage::read(&f.net, &f.reg);
        assert_eq!(stage.decks.len(), 2);
        assert_eq!(stage.deck().unwrap().mixer, other);
        f.set(other, "stage", json!(false));
        assert_eq!(Stage::read(&f.net, &f.reg).deck().unwrap().mixer, mixer);
    }

    #[test]
    fn slots_parse_report_and_round_trip() {
        let (slots, errors) = parse_slots("3,toggle,8,Drop\n17,trigger,0,x\n1,spin,0,y\n2\n");
        assert_eq!(slots.len(), 2, "{slots:?}");
        assert_eq!(slots[&2], SlotSettings::default());
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("line 2"), "{errors:?}");
        let text = format_slots(&slots);
        assert_eq!(text, "2,trigger,0,\n3,toggle,8,Drop\n");
        assert_eq!(parse_slots(&text).0, slots);
    }

    /// Rule 8: a clip's own transition round-trips; a line without one is
    /// written as it was before there were any.
    #[test]
    fn a_clips_own_transition_round_trips() {
        let own = |kind, length| Some(ClipTransition { kind, length });
        let text = "0,trigger,0,Tunnel\n1,one_shot/cut,4,Hit\n2,trigger/fade/0.5,0,Clouds\n3,flash/wipe,0,\n";
        let (slots, errors) = parse_slots(text);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(slots[&0].transition, None);
        assert_eq!(slots[&1].transition, own(0, None));
        assert_eq!(slots[&2].transition, own(1, Some(0.5)));
        assert_eq!(slots[&3].transition, own(2, None));
        assert_eq!(format_slots(&slots), text, "written as read");

        // An edit of one clip's transition leaves the other lines alone.
        let wipe = SlotSettings {
            transition: own(2, Some(2.0)),
            ..slots[&0].clone()
        };
        assert_eq!(
            with_slot(text, 0, &wipe),
            text.replace("0,trigger,0,Tunnel", "0,trigger/wipe/2,0,Tunnel")
        );
        let none = SlotSettings {
            transition: None,
            ..slots[&1].clone()
        };
        assert_eq!(
            with_slot(text, 1, &none),
            text.replace("1,one_shot/cut,4,Hit", "1,one_shot,4,Hit")
        );

        // What cannot be read is reported and sets nothing.
        let (slots, errors) = parse_slots("1,trigger/dissolve,0,x\n2,trigger/fade/-1,0,y\n");
        assert!(slots.is_empty(), "{slots:?}");
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    /// FR-S1, FR-S3: a mixer wired into a deck's layer input, here through
    /// an effect, is a group. Its layers are the deck's, in composite
    /// order; column launch and Stop all reach them; it is not the deck
    /// the Stage shows unless it is marked.
    #[test]
    fn a_mixer_wired_into_a_deck_is_a_group_of_layers() {
        let mut f = Fixture::new();
        // Made first: the lower ID, and yet not the deck shown.
        let group = f.node("img.mixer", "accents", &[("master", json!(0.5))]);
        let deck = f.node("img.mixer", "deck", &[]);
        let [backs, sparks, strobes, deep, titles] =
            ["backs", "sparks", "strobes", "deep", "titles"].map(|n| f.node("img.layer", n, &[]));
        for layer in [backs, sparks, strobes, deep, titles] {
            for s in 0..2 {
                let c = f.node("img.noise", &format!("n{}_{s}", layer.0), &[]);
                f.wire(c, layer, &format!("clip{s}"));
            }
        }
        let fx = f.node("img.level", "group_fx", &[]);
        // A mixer inside a group is an effect of its layer: no group.
        let inner = f.node("img.mixer", "inner", &[]);
        f.wire(backs, deck, "layer0");
        f.wire(sparks, group, "layer0");
        f.wire(strobes, group, "layer3");
        f.wire(deep, inner, "layer0");
        f.wire(inner, group, "layer5");
        f.wire(group, fx, "in");
        f.wire(fx, deck, "layer1");
        f.wire(titles, deck, "layer2");

        let mut stage = Stage::read(&f.net, &f.reg);
        stage.find_chains(&f.net, &f.reg);
        let d = stage.deck().unwrap();
        assert_eq!(d.mixer, deck, "a group is not the deck shown");
        let order: Vec<_> = d
            .layers
            .iter()
            .map(|l| (l.node, l.input, l.group))
            .collect();
        assert_eq!(
            order,
            [
                (backs, 0, None),
                (sparks, 1, Some(0)),
                (strobes, 1, Some(0)),
                (deep, 1, Some(0)),
                (titles, 2, None)
            ]
        );
        assert_eq!(
            d.groups,
            [Group {
                mixer: group,
                name: "accents".into(),
                input: 1,
                level: 0.5,
                chain: vec![fx],
            }]
        );
        let grouped: Vec<_> = d.group_layers(0).map(|l| l.node).collect();
        assert_eq!(grouped, [sparks, strobes, deep]);
        let as_deck = stage.decks.iter().find(|d| d.mixer == group).unwrap();
        assert!(as_deck.grouped && !d.grouped);
        assert_eq!(as_deck.layers.len(), 3, "read as a deck too");
        assert_eq!(
            as_deck.groups.len(),
            1,
            "shown as a deck, the mixer inside it is its group"
        );
        // Every own deck, the groups among them: what a take reads.
        let mut own: Vec<_> = stage.own_decks().map(|d| d.mixer).collect();
        own.sort();
        let mut all = [deck, group, inner];
        all.sort();
        assert_eq!(own, all);

        // Marked, it is shown as a deck of its own.
        f.set(group, "stage", json!(true));
        assert_eq!(Stage::read(&f.net, &f.reg).deck().unwrap().mixer, group);
        f.set(group, "stage", json!(false));

        // A column and Stop all reach the grouped layers.
        let mut launch = Launcher::default();
        let launches = launch.column(&f.deck(), 1, 0.0);
        assert_eq!(launches.len(), 5, "{launches:?}");
        f.apply(launches);
        assert!(f.deck().layers.iter().all(|l| l.target == Some(1)));
        let stops = launch.stop_all(&f.deck());
        assert_eq!(stops.len(), 5, "{stops:?}");
        f.apply(stops);
        assert!(f.deck().layers.iter().all(|l| l.target.is_none()));

        // A layer blended with a mixer before the deck is that input's
        // layer, as it was before there were groups; two mixers are none.
        let mut f = Fixture::new();
        let deck = f.node("img.mixer", "deck", &[]);
        let [a, b] = ["a", "b"].map(|n| f.node("img.mixer", n, &[]));
        let layer = f.node("img.layer", "layer", &[]);
        let [over, both] = ["over", "both"].map(|n| f.node("img.composite", n, &[]));
        f.wire(layer, over, "a");
        f.wire(a, over, "b");
        f.wire(over, deck, "layer0");
        f.wire(a, both, "a");
        f.wire(b, both, "b");
        f.wire(both, deck, "layer1");
        let stage = Stage::read(&f.net, &f.reg);
        let d = stage.decks.iter().find(|d| d.mixer == deck).unwrap();
        let layers: Vec<_> = d
            .layers
            .iter()
            .map(|l| (l.node, l.input, l.group))
            .collect();
        assert_eq!(layers, [(layer, 0, None)]);
        assert!(d.groups.is_empty(), "{:?}", d.groups);

        // A deck that reaches itself through a feedback is no group of
        // itself.
        let mut f = Fixture::new();
        let deck = f.node("img.mixer", "deck", &[]);
        let fx = f.node("img.level", "fx", &[]);
        f.wire(deck, fx, "in");
        let looped = f.net.apply(
            &f.reg,
            Edit::Connect {
                wire: Wire::new(Endpoint::new(fx, "out"), Endpoint::new(deck, "layer0")),
            },
        );
        if looped.is_ok() {
            let stage = Stage::read(&f.net, &f.reg);
            let d = stage.deck().unwrap();
            assert!(d.groups.is_empty() && d.layers.is_empty());
        }
    }

    #[test]
    fn a_slot_line_may_name_the_clips_own_transition() {
        let read = |line| slot_line(line).map(|l| l.map(|l| (l.slot, l.mode, l.transition)));
        let own = |kind, length| Some(ClipTransition { kind, length });
        let (trigger, one_shot) = (LaunchMode::Trigger, LaunchMode::OneShot);
        assert_eq!(
            read("2,one_shot,4,Strobe hit"),
            Some(Ok((2, one_shot, None)))
        );
        assert_eq!(
            read("2,one_shot/cut,4,Hit"),
            Some(Ok((2, one_shot, own(0, None))))
        );
        assert_eq!(
            read("3, trigger / fade / 0.5 ,0,Clouds"),
            Some(Ok((3, trigger, own(1, Some(0.5)))))
        );
        assert_eq!(read("4,/wipe/2"), Some(Ok((4, trigger, own(2, Some(2.0))))));
        assert_eq!(
            read("5,flash/fade/"),
            Some(Ok((5, LaunchMode::Flash, own(1, None))))
        );
        assert_eq!(
            read("6,trigger/fade/0"),
            Some(Ok((6, trigger, own(1, None)))),
            "0 is the layer's length"
        );
        // The label is the rest of the line, slashes and commas included.
        let line = slot_line("1,toggle,8,A/B, mixed").unwrap().unwrap();
        assert_eq!(
            (line.beats, line.label, line.transition),
            (8.0, "A/B, mixed", None)
        );
        assert_eq!(read(""), None);
        assert_eq!(read("# 1,trigger"), None);
        for bad in [
            "16,trigger",
            "x,trigger",
            "1,loop",
            "1,trigger/dissolve",
            "1,trigger/fade/-1",
            "1,trigger/fade/long",
            "1,trigger/fade/1/2",
            "1,trigger,-4",
        ] {
            assert_eq!(read(bad), Some(Err(())), "{bad}");
        }
    }

    #[test]
    fn slot_edits_rewrite_one_line_and_round_trip() {
        let text = "# backs\n0,trigger,0,Tunnel\n1,spin,0,bad\n2,flash,0,Strobe\n";
        let hit = SlotSettings {
            mode: LaunchMode::OneShot,
            transition: None,
            beats: 2.5,
            label: " Hit, big ".into(),
        };
        let out = with_slot(text, 2, &hit);
        assert_eq!(
            out, "# backs\n0,trigger,0,Tunnel\n1,spin,0,bad\n2,one_shot,2.5,Hit, big\n",
            "the slot's line in place; the comment and the unreadable line kept"
        );
        let (slots, errors) = parse_slots(&out);
        assert_eq!(errors.len(), 1, "the line it could not read is still there");
        assert_eq!(
            slots[&2],
            SlotSettings {
                label: "Hit, big".into(),
                ..hit.clone()
            }
        );
        // A slot without a line gets one; a later duplicate is the one read
        // and rewritten.
        let out = with_slot("3,toggle,0,a\n3,trigger,0,b\n", 3, &SlotSettings::default());
        assert_eq!(out, "3,toggle,0,a\n3,trigger,0,\n");
        let out = with_slot("", 5, &hit);
        assert_eq!(parse_slots(&out).0[&5].mode, LaunchMode::OneShot);
        // Every edit reads back as written through format_slots.
        let (slots, _) = parse_slots(&with_slot(text, 7, &hit));
        assert_eq!(parse_slots(&format_slots(&slots)).0, slots);
    }

    #[test]
    fn launches_are_live_targets_over_the_stored_one() {
        let (mut f, [_, l0, l1]) = two_layers();
        let before = f.net.clone();
        let mut launch = Launcher::default();
        let deck = f.deck();
        let launches = launch.press(&deck.layers[0], 0, 0.0);
        assert_eq!(
            launches,
            [Launch {
                layer: l0,
                target: Some(0)
            }]
        );
        f.apply(launches);
        assert_eq!(f.net, before, "a launch is no edit");
        let deck = f.deck();
        let backs = deck.layer(l0).unwrap();
        assert_eq!((backs.target, backs.stored), (Some(0), None));
        // Stop is a live -1 over a stored 1.
        f.apply(launch.stop(deck.layer(l1).unwrap()));
        let fronts = f.deck().layer(l1).unwrap().clone();
        assert_eq!((fronts.target, fronts.stored), (None, Some(1)));
        assert_eq!(f.live[&l1], json!(-1));
        assert_eq!(target_of(&json!(3.0)), Some(Some(3)));
        assert_eq!(target_of(&json!(99)), Some(None));
        assert_eq!(target_of(&json!("x")), None);
    }

    #[test]
    fn status_lines_parse() {
        assert_eq!(
            LayerStatus::parse("playing 2"),
            Some(LayerStatus {
                playing: Some(2),
                from: None,
                queued: None
            })
        );
        assert_eq!(
            LayerStatus::parse("playing none · queued 3"),
            Some(LayerStatus {
                playing: None,
                from: None,
                queued: Some(Some(3))
            })
        );
        assert_eq!(
            LayerStatus::parse("playing 2 · from 0 · queued 0"),
            Some(LayerStatus {
                playing: Some(2),
                from: Some(0),
                queued: Some(Some(0))
            })
        );
        assert_eq!(
            LayerStatus::parse("playing 1 · queued none")
                .unwrap()
                .queued,
            Some(None)
        );
        assert_eq!(LayerStatus::parse("compiling"), None);
    }

    #[test]
    fn trigger_toggle_and_stop() {
        let (mut f, [_, l0, l1]) = two_layers();
        let mut launch = Launcher::default();
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 0, 0.0));
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(0));
        // Toggle: on, then off.
        f.set(l0, "slots", json!("0,toggle,0,"));
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 0, 0.0));
        assert_eq!(f.deck().layer(l0).unwrap().target, None);
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 0, 0.0));
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(0));
        // An empty slot does nothing.
        assert!(launch.press(&deck.layers[0], 9, 0.0).is_empty());
        let deck = f.deck();
        f.apply(launch.stop(deck.layer(l1).unwrap()));
        assert_eq!(f.deck().layer(l1).unwrap().target, None);
        let deck = f.deck();
        let edits = launch.stop_all(&deck);
        assert_eq!(edits.len(), 2);
    }

    #[test]
    fn flash_returns_on_release_and_one_shot_after_its_length() {
        let (mut f, [_, l0, _]) = two_layers();
        let mut launch = Launcher::default();
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 0, 0.0));
        // Flash (slot 2) while held.
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 2, 1.0));
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(2));
        assert_eq!(launch.resting(l0), Some(Some(0)), "returns to clip 0");
        assert!(launch.tick(&f.deck(), 50.0).is_empty(), "held: no return");
        let deck = f.deck();
        f.apply(launch.release(&deck.layers[0], 2));
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(0));

        // One-shot (slot 1, 2 beats) launched at beat 10.
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 1, 10.0));
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(1));
        assert!(
            launch.busy(),
            "a return is pending: frames must keep coming"
        );
        assert!(launch.tick(&f.deck(), 11.9).is_empty());
        let edits = launch.tick(&f.deck(), 12.0);
        f.apply(edits);
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(0));
        assert!(!launch.busy());
        assert_eq!(launch.resting(l0), None, "nothing pending");
        assert!(launch.tick(&f.deck(), 13.0).is_empty(), "returned once");

        // A launch meanwhile wins over the return.
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 1, 20.0));
        let deck = f.deck();
        let edits = launch.press(&deck.layers[0], 0, 21.0);
        f.apply(edits);
        assert!(launch.tick(&f.deck(), 30.0).is_empty());
    }

    /// A clock that jumps back (audit R10) does not make a one-shot or
    /// the autopilot wait until it has caught up: they wait the beats they
    /// had left.
    #[test]
    fn a_clock_that_jumps_back_does_not_stall_returns_or_the_autopilot() {
        let (mut f, [mixer, l0, _]) = two_layers();
        let mut launch = Launcher::default();
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 0, 99.0));
        // One-shot (slot 1, 2 beats) at beat 100; a beat later the clock
        // is reset.
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 1, 100.0));
        assert!(launch.tick(&f.deck(), 101.0).is_empty());
        assert!(launch.tick(&f.deck(), 0.25).is_empty(), "a beat is left");
        assert!(launch.tick(&f.deck(), 1.0).is_empty());
        let edits = launch.tick(&f.deck(), 1.25);
        f.apply(edits);
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(0));
        assert!(!launch.busy());

        // The autopilot, every four beats: two have passed at the reset.
        f.set(mixer, "autopilot", json!("next"));
        f.set(mixer, "autopilot_beats", json!(4));
        let column = f.deck().current_column();
        assert!(launch.tick(&f.deck(), 200.0).is_empty(), "starts counting");
        assert!(launch.tick(&f.deck(), 202.0).is_empty());
        assert!(launch.tick(&f.deck(), 1.0).is_empty());
        assert!(launch.tick(&f.deck(), 2.9).is_empty());
        let edits = launch.tick(&f.deck(), 3.0);
        assert!(!edits.is_empty(), "two beats after the reset");
        f.apply(edits);
        assert_ne!(f.deck().current_column(), column);
        // A press with the clock already back counts from the new clock.
        f.set(mixer, "autopilot", json!("off"));
        launch.tick(&f.deck(), 300.0);
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 1, 10.0));
        assert!(launch.tick(&f.deck(), 11.9).is_empty());
        assert!(!launch.tick(&f.deck(), 12.0).is_empty());
    }

    /// A Beat held by Start/Stop Sync is let go at the session's position,
    /// hundreds of beats on: what waited goes on waiting.
    #[test]
    fn a_clock_that_leaps_on_fires_nothing() {
        let (mut f, [mixer, ..]) = two_layers();
        let mut launch = Launcher::default();
        let mut time = 0.0;
        // Frames of 1/60 s, the clock at `now` in each.
        let mut frame = |launch: &mut Launcher, f: &Fixture, now: f64| {
            time += 1.0 / 60.0;
            launch.frame(now, time);
            launch.tick(&f.deck(), now)
        };
        for _ in 0..30 {
            assert!(frame(&mut launch, &f, 100.0).is_empty());
        }
        let deck = f.deck();
        // One-shot (slot 1, 2 beats).
        f.apply(launch.press(&deck.layers[0], 1, 100.0));
        assert!(frame(&mut launch, &f, 700.0).is_empty(), "let go");
        assert!(frame(&mut launch, &f, 700.1).is_empty());
        assert!(launch.tick(&f.deck(), 701.9).is_empty());
        assert!(!launch.tick(&f.deck(), 702.0).is_empty());

        // The autopilot, every four beats, held from its start.
        let mut launch = Launcher::default();
        f.set(mixer, "autopilot", json!("next"));
        f.set(mixer, "autopilot_beats", json!(4));
        assert!(frame(&mut launch, &f, 0.0).is_empty());
        assert!(frame(&mut launch, &f, 700.0).is_empty(), "let go");
        assert!(!launch.tick(&f.deck(), 704.0).is_empty());
    }

    /// Beats that went by in a frame that took long are beats all the
    /// same, though they are read a frame later.
    #[test]
    fn beats_of_a_slow_frame_count() {
        let (mut f, _) = two_layers();
        let mut launch = Launcher::default();
        launch.frame(100.0, 10.0);
        let deck = f.deck();
        f.apply(launch.press(&deck.layers[0], 1, 100.0));
        launch.frame(100.0, 13.0);
        assert!(launch.tick(&f.deck(), 100.0).is_empty());
        launch.frame(106.0, 13.02);
        assert!(!launch.tick(&f.deck(), 106.0).is_empty());
    }

    #[test]
    fn column_launch_moves_every_layer() {
        let (mut f, [_, l0, l1]) = two_layers();
        let mut launch = Launcher::default();
        let deck = f.deck();
        let edits = launch.column(&deck, 0, 0.0);
        assert_eq!(edits.len(), 2);
        f.apply(edits);
        let deck = f.deck();
        assert_eq!(deck.layer(l0).unwrap().target, Some(0));
        assert_eq!(deck.layer(l1).unwrap().target, Some(0));
        // Column 4: only the second layer has a clip there; the first stops.
        f.apply(launch.column(&deck, 4, 1.0));
        let deck = f.deck();
        assert_eq!(deck.layer(l0).unwrap().target, None);
        assert_eq!(deck.layer(l1).unwrap().target, Some(4));
        // Nothing to do when already there.
        assert!(launch.column(&deck, 4, 2.0).is_empty());
    }

    #[test]
    fn autopilot_next_random_column_and_clip_end() {
        let (mut f, [mixer, l0, l1]) = two_layers();
        let mut launch = Launcher::default();
        f.set(mixer, "autopilot", json!("next"));
        f.set(mixer, "autopilot_beats", json!(4));
        let deck = f.deck();
        assert_eq!(deck.current_column(), Some(1));
        assert!(launch.tick(&deck, 0.0).is_empty(), "starts counting");
        assert!(launch.busy(), "the autopilot runs");
        assert!(launch.tick(&deck, 3.9).is_empty());
        let edits = launch.tick(&deck, 4.0);
        f.apply(edits);
        let deck = f.deck();
        assert_eq!(deck.layer(l0).unwrap().target, Some(2));
        assert_eq!(deck.layer(l1).unwrap().target, None);
        // Column 3 is empty (every layer stops); wraps after the last.
        for (beat, col) in [(8.0, None), (12.0, Some(4)), (16.0, Some(0))] {
            f.apply(launch.tick(&f.deck(), beat));
            assert_eq!(f.deck().current_column(), col, "beat {beat}");
        }

        // Specific column.
        f.set(mixer, "autopilot", json!("column"));
        f.set(mixer, "autopilot_column", json!(1));
        f.apply(launch.tick(&f.deck(), 20.0));
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(1));

        // Random never repeats the playing column and replays the same way.
        f.set(mixer, "autopilot", json!("random"));
        let mut seq = Vec::new();
        for i in 0..8 {
            let before = f.deck().current_column();
            f.apply(launch.tick(&f.deck(), 24.0 + 4.0 * f64::from(i)));
            let after = f.deck().current_column();
            assert_ne!(before, after, "step {i}");
            seq.push(after);
        }
        let mut again = Launcher::default();
        let mut g = two_layers().0;
        g.set(mixer, "autopilot", json!("column"));
        g.set(mixer, "autopilot_column", json!(1));
        g.set(mixer, "autopilot_beats", json!(4));
        g.apply(again.tick(&g.deck(), 0.0));
        g.apply(again.tick(&g.deck(), 20.0));
        g.set(mixer, "autopilot", json!("random"));
        let replay: Vec<_> = (0..8)
            .map(|i| {
                g.apply(again.tick(&g.deck(), 24.0 + 4.0 * f64::from(i)));
                g.deck().current_column()
            })
            .collect();
        assert_eq!(seq, replay);

        // Clip end: column 1 holds a 2-beat clip on layer 0.
        f.set(mixer, "autopilot", json!("next"));
        f.set(mixer, "autopilot_after", json!("clip_end"));
        let deck = f.deck();
        f.apply(launch.column(&deck, 1, 100.0));
        assert!(launch.tick(&f.deck(), 101.9).is_empty());
        f.apply(launch.tick(&f.deck(), 102.0));
        assert_eq!(f.deck().layer(l0).unwrap().target, Some(2));
        // Column 2 has no length: the beat count (4) applies.
        assert!(launch.tick(&f.deck(), 105.9).is_empty());
        assert!(!launch.tick(&f.deck(), 106.0).is_empty());

        f.set(mixer, "autopilot", json!("off"));
        assert!(launch.tick(&f.deck(), 500.0).is_empty());
    }

    #[test]
    fn driven_targets_are_left_to_their_channel() {
        let (mut f, [_, _, l1]) = two_layers();
        let clock = f.deck().clock().unwrap();
        f.net
            .apply(
                &f.reg,
                Edit::SetParam {
                    node: l1,
                    param: "target".into(),
                    value: Some(Param::bound(json!(0), clock, "beat")),
                },
            )
            .unwrap();
        let deck = f.deck();
        assert!(deck.layer(l1).unwrap().target_driven);
        let mut launch = Launcher::default();
        assert_eq!(launch.column(&deck, 0, 0.0).len(), 1, "only the free layer");
    }

    #[test]
    fn beat_positions() {
        assert_eq!(beat_position(Some(3.0), Some(0.25), 99.0), 3.25);
        assert_eq!(beat_position(None, None, 1.5), 3.0);
    }
}
