//! `cmp.panel` (PRD §6 CMP "Panel", FR-P6, decision A99): the root of an
//! interface. What is wired into its inputs is drawn in input order: a
//! widget ([`crate::widgets`]) as its control, another Panel as a group,
//! any other channel source as a read-only readout. Its cook passes the
//! channels of all its inputs on, so one wire carries a whole Panel's
//! values.
//!
//! [`Panel::read`] is the model the app draws: it is read from the
//! network, not cooked, so the editor has it without the show.

use lsr_core::graph::{Network, NodeId};
use lsr_core::pack::is_inner;
use lsr_core::registry::{OpFamily, OperatorSchema, ParamSchema, Registry, SocketSchema, WireType};
use lsr_gpu::engine::{SigCtx, SigOp};

use crate::widgets::{self, VALUE};

pub const TYPE_ID: &str = "cmp.panel";

/// How many things a Panel takes (PRD A108; twelve before). The patch shows
/// only the wired inputs and the first free one, so the node grows as it is
/// wired. A Panel also takes Panels, as groups.
pub const INPUTS: usize = 64;

/// A Panel's layouts.
pub const LAYOUTS: [&str; 3] = ["column", "row", "grid"];

/// Panels inside Panels are read this deep.
const DEPTH: usize = 8;

/// The name of input `i` (from 0).
pub fn input_name(i: usize) -> String {
    format!("in{}", i + 1)
}

pub fn schema() -> OperatorSchema {
    let socket = |name: String| SocketSchema {
        name,
        wire: WireType::Sig,
        optional: true,
        feedback: false,
    };
    OperatorSchema {
        type_id: TYPE_ID.into(),
        family: OpFamily::Cmp,
        label: "Panel".into(),
        summary: "An interface made of widgets. Wire Buttons, Sliders, XY Pads, Fields, Lists and other Panels into it, up to 64 (a free input appears as one is wired): they are drawn in input order, in the Viewer and, with nothing else on the screen, in perform mode (View > Perform Mode). Another Panel is drawn as a group, and any other channel source as a readout of its channels. Its output has the channels of everything wired in.".into(),
        version: 1,
        params: vec![
            ParamSchema::string("title", "Title", "")
                .help("A heading above the Panel's widgets. Empty: none."),
            ParamSchema::menu("layout", "Layout", &LAYOUTS, "column")
                .help("How its widgets are placed: `column` (one under the other), `row` (side by side) or `grid` (in rows of Columns)."),
            ParamSchema::int("columns", "Columns", 4, Some(1), Some(INPUTS as i64))
                .help("How many widgets a row of the `grid` layout has."),
            ParamSchema::toggle("perform", "Perform Panel", false)
                .help("Perform mode shows this Panel. With none marked it shows the first Panel that is not inside another."),
        ],
        inputs: (0..INPUTS).map(|i| socket(input_name(i))).collect(),
        outputs: vec![socket("out".into())],
        capabilities: vec![],
        cook_budget_us: 20,
        time_dependent: false,
        sink: false,
        grows: true,
    }
}

pub fn create() -> Box<dyn SigOp> {
    Box::new(PanelOp)
}

struct PanelOp;
impl SigOp for PanelOp {
    fn cook(&mut self, ctx: &mut SigCtx<'_>) -> Result<(), String> {
        let inputs = ctx.inputs;
        let mut w = ctx.output.writer();
        for i in 0..inputs.len() {
            if let Some(input) = inputs.get(i) {
                for c in 0..input.len() {
                    w.push(input.name(c), input.last(c));
                }
            }
        }
        Ok(())
    }
}

/// How a Panel places what is in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Column,
    Row,
    /// In rows of this many.
    Grid(usize),
}

/// What an [`Item`] is drawn as.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Button {
        /// Each press turns it on or off; otherwise it is on while held.
        toggle: bool,
    },
    Slider {
        min: f64,
        max: f64,
        /// 0: smooth.
        step: f64,
    },
    Xy,
    Field,
    List {
        items: Vec<String>,
    },
    /// A Panel wired into this one: a group.
    Panel(Panel),
    /// Any other channel source: its channels, read only.
    Readout,
}

/// One thing wired into a Panel.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub node: NodeId,
    /// The widget's Label, or the node's name without one.
    pub label: String,
    /// A widget whose `value` follows a channel or an expression: it shows
    /// where that puts it and cannot be moved.
    pub driven: bool,
    pub kind: Kind,
}

/// A Panel as it is drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    pub node: NodeId,
    /// Empty: no heading.
    pub title: String,
    pub layout: Layout,
    /// In input order.
    pub items: Vec<Item>,
}

impl Panel {
    /// The Panel `panel` of `net`, or `None` if that node is not one.
    pub fn read(net: &Network, reg: &Registry, panel: NodeId) -> Option<Self> {
        read(net, reg, panel, 0)
    }

    /// The widget `node`, in this Panel or one inside it.
    pub fn widget(&self, node: NodeId) -> Option<&Item> {
        self.items.iter().find_map(|item| match &item.kind {
            Kind::Panel(inner) => inner.widget(node),
            Kind::Readout => None,
            _ => (item.node == node).then_some(item),
        })
    }
}

fn read(net: &Network, reg: &Registry, panel: NodeId, depth: usize) -> Option<Panel> {
    net.node(panel).filter(|n| n.type_id == TYPE_ID)?;
    let text = |name: &str| {
        net.param_value(reg, panel, name)
            .and_then(|v| v.as_str())
            .unwrap_or("")
    };
    let layout = match text("layout") {
        "row" => Layout::Row,
        "grid" => {
            let columns = net
                .param_value(reg, panel, "columns")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(4);
            Layout::Grid(columns.clamp(1, INPUTS as i64) as usize)
        }
        _ => Layout::Column,
    };
    let mut items = Vec::new();
    for i in 0..INPUTS {
        let name = input_name(i);
        let Some((_, from)) = net.inputs_of(panel).find(|(socket, _)| *socket == name) else {
            continue;
        };
        if let Some(item) = read_item(net, reg, from.node, depth) {
            items.push(item);
        }
    }
    Some(Panel {
        node: panel,
        title: text("title").to_owned(),
        layout,
        items,
    })
}

fn read_item(net: &Network, reg: &Registry, id: NodeId, depth: usize) -> Option<Item> {
    let node = net.node(id)?;
    let value = |name: &str| net.param_value(reg, id, name);
    let number = |name: &str| {
        value(name)
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.0)
    };
    let text = |name: &str| value(name).and_then(|v| v.as_str()).unwrap_or("");
    let kind = match node.type_id.as_str() {
        widgets::BUTTON => Kind::Button {
            toggle: text("mode") == "toggle",
        },
        widgets::SLIDER => Kind::Slider {
            min: number("min"),
            max: number("max"),
            step: number("step").max(0.0),
        },
        widgets::XY => Kind::Xy,
        widgets::FIELD => Kind::Field,
        widgets::LIST => Kind::List {
            items: widgets::items(text("items")).map(str::to_owned).collect(),
        },
        // Deeper than this it is drawn as a readout of its channels.
        TYPE_ID if depth < DEPTH => Kind::Panel(read(net, reg, id, depth + 1)?),
        _ => Kind::Readout,
    };
    let widget = widgets::is_widget(&node.type_id);
    let label = Some(text("label"))
        .filter(|l| widget && !l.is_empty())
        .unwrap_or(&node.name);
    Some(Item {
        node: id,
        label: label.to_owned(),
        driven: widget
            && node
                .params
                .get(VALUE)
                .is_some_and(|p| p.bind.is_some() || p.expr.is_some()),
        kind,
    })
}

/// The Panel perform mode shows: the first marked Perform Panel, else the
/// first that is not wired into another Panel, else the first, of the
/// Panels in the project's own network (one inside a Pack is part of that
/// Pack).
pub fn perform(net: &Network, reg: &Registry) -> Option<NodeId> {
    let panels = || {
        net.nodes()
            .filter(|n| n.type_id == TYPE_ID && !is_inner(n.id))
    };
    let marked = |id: NodeId| {
        net.param_value(reg, id, "perform")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    let inside = |id: NodeId| {
        net.wires()
            .any(|w| w.from.node == id && net.node(w.to.node).is_some_and(|n| n.type_id == TYPE_ID))
    };
    panels()
        .find(|n| marked(n.id))
        .or_else(|| panels().find(|n| !inside(n.id)))
        .or_else(|| panels().next())
        .map(|n| n.id)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use lsr_core::graph::{ChannelRef, Edit, Endpoint, Node, Param, Wire};
    use lsr_gpu::engine::{Channels, DatIo, Params, SigInputs};
    use serde_json::{Value, json};

    use super::*;

    struct Net {
        reg: Registry,
        net: Network,
    }

    impl Net {
        fn new() -> Self {
            let mut reg = Registry::default();
            crate::register(&mut reg);
            lsr_ops_sig::register(&mut reg);
            Self {
                reg,
                net: Network::default(),
            }
        }

        fn node(&mut self, type_id: &str, name: &str, params: &[(&str, Value)]) -> NodeId {
            let id = self.net.alloc_id();
            self.net
                .apply(
                    &self.reg,
                    Edit::AddNode {
                        node: Node::new(id, type_id, name),
                    },
                )
                .unwrap();
            for (p, v) in params {
                self.set(id, p, Param::constant(v.clone()));
            }
            id
        }

        fn set(&mut self, node: NodeId, param: &str, value: Param) {
            self.net
                .apply(
                    &self.reg,
                    Edit::SetParam {
                        node,
                        param: param.into(),
                        value: Some(value),
                    },
                )
                .unwrap();
        }

        fn wire(&mut self, from: NodeId, to: NodeId, input: usize) {
            self.net
                .apply(
                    &self.reg,
                    Edit::Connect {
                        wire: Wire::new(
                            Endpoint::new(from, "out"),
                            Endpoint::new(to, input_name(input)),
                        ),
                    },
                )
                .unwrap();
        }
    }

    #[test]
    fn a_panel_is_read_in_input_order_with_what_each_thing_is() {
        let mut n = Net::new();
        let panel = n.node(
            TYPE_ID,
            "panel1",
            &[
                ("title", json!("Set")),
                ("layout", json!("grid")),
                ("columns", json!(3)),
            ],
        );
        let button = n.node(widgets::BUTTON, "button1", &[("mode", json!("toggle"))]);
        let slider = n.node(
            widgets::SLIDER,
            "slider1",
            &[
                ("label", json!("Speed")),
                ("max", json!(4.0)),
                ("step", json!(0.5)),
            ],
        );
        let list = n.node(widgets::LIST, "list1", &[("items", json!("a\n\nb"))]);
        let lfo = n.node("sig.lfo", "lfo1", &[]);
        let inner = n.node(TYPE_ID, "panel2", &[("layout", json!("row"))]);
        let pad = n.node(widgets::XY, "xy1", &[]);
        let field = n.node(widgets::FIELD, "field1", &[]);
        // Wired out of order, and the tenth input before the second.
        n.wire(lfo, panel, 9);
        n.wire(slider, panel, 1);
        n.wire(button, panel, 0);
        n.wire(inner, panel, 4);
        n.wire(list, panel, 2);
        n.wire(pad, inner, 0);
        n.wire(field, inner, 1);
        let read = Panel::read(&n.net, &n.reg, panel).unwrap();
        assert_eq!((read.title.as_str(), read.layout), ("Set", Layout::Grid(3)));
        let nodes: Vec<NodeId> = read.items.iter().map(|i| i.node).collect();
        assert_eq!(nodes, [button, slider, list, inner, lfo]);
        let labels: Vec<&str> = read.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["button1", "Speed", "list1", "panel2", "lfo1"]);
        assert_eq!(read.items[0].kind, Kind::Button { toggle: true });
        assert_eq!(
            read.items[1].kind,
            Kind::Slider {
                min: 0.0,
                max: 4.0,
                step: 0.5
            }
        );
        assert_eq!(
            read.items[2].kind,
            Kind::List {
                items: vec!["a".into(), "b".into()]
            }
        );
        let Kind::Panel(group) = &read.items[3].kind else {
            panic!("a Panel in a Panel is a group");
        };
        assert_eq!(group.layout, Layout::Row);
        assert_eq!(group.items[0].kind, Kind::Xy);
        assert_eq!(group.items[1].kind, Kind::Field);
        assert_eq!(read.items[4].kind, Kind::Readout);
        // A widget is found wherever it is; a readout is no widget.
        assert_eq!(read.widget(field).map(|i| i.node), Some(field));
        assert_eq!(read.widget(slider).map(|i| i.node), Some(slider));
        assert!(read.widget(lfo).is_none() && read.widget(inner).is_none());
        // Not a Panel.
        assert!(Panel::read(&n.net, &n.reg, slider).is_none());
    }

    #[test]
    fn a_widget_that_follows_a_channel_is_driven() {
        let mut n = Net::new();
        let panel = n.node(TYPE_ID, "panel1", &[]);
        let lfo = n.node("sig.lfo", "lfo1", &[]);
        let free = n.node(widgets::SLIDER, "slider1", &[]);
        let bound = n.node(widgets::SLIDER, "slider2", &[]);
        let expr = n.node(widgets::SLIDER, "slider3", &[]);
        n.set(bound, VALUE, Param::bound(json!(0.0), lfo, "out"));
        n.set(
            expr,
            VALUE,
            Param {
                value: json!(0.0),
                expr: Some("time".into()),
                bind: None::<ChannelRef>,
            },
        );
        for (i, w) in [free, bound, expr].into_iter().enumerate() {
            n.wire(w, panel, i);
        }
        let read = Panel::read(&n.net, &n.reg, panel).unwrap();
        let driven: Vec<bool> = read.items.iter().map(|i| i.driven).collect();
        assert_eq!(driven, [false, true, true]);
    }

    #[test]
    fn perform_mode_shows_the_marked_panel_or_the_outermost() {
        let mut n = Net::new();
        assert_eq!(perform(&n.net, &n.reg), None);
        // The first Panel is inside the second.
        let inner = n.node(TYPE_ID, "panel1", &[]);
        let outer = n.node(TYPE_ID, "panel2", &[]);
        let other = n.node(TYPE_ID, "panel3", &[]);
        n.wire(inner, outer, 0);
        assert_eq!(perform(&n.net, &n.reg), Some(outer));
        n.set(other, "perform", Param::constant(json!(true)));
        assert_eq!(perform(&n.net, &n.reg), Some(other));
        n.set(inner, "perform", Param::constant(json!(true)));
        assert_eq!(perform(&n.net, &n.reg), Some(inner), "the first marked");
    }

    #[test]
    fn a_panel_passes_on_the_channels_of_its_inputs_in_order() {
        let mut n = Net::new();
        let panel = n.node(TYPE_ID, "panel1", &[]);
        let (a, b) = (NodeId(100), NodeId(101));
        let mut sig: HashMap<NodeId, Channels> = HashMap::new();
        sig.insert(a, Channels::single(&["x", "y"], &[0.25, 0.75]));
        sig.insert(b, Channels::single(&["speed"], &[3.0]));
        let mut sources = vec![None; INPUTS];
        sources[1] = Some(b);
        sources[7] = Some(a);
        let mut out = Channels::default();
        let mut ctx = SigCtx {
            dat: DatIo::none(),
            inputs: SigInputs::new(&sources, &sig),
            output: &mut out,
            params: Params::new(&n.net, &n.reg, &sig, panel),
            time: 0.0,
            dt: 0.0,
            frame: 0,
        };
        create().cook(&mut ctx).unwrap();
        let got: Vec<(&str, f32)> = (0..out.len()).map(|c| (out.name(c), out.last(c))).collect();
        assert_eq!(got, [("speed", 3.0), ("x", 0.25), ("y", 0.75)]);
    }
}
