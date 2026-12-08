//! The widgets (PRD §6 CMP "Widgets", FR-P6, decision A99): `cmp.button`,
//! `cmp.slider`, `cmp.xy`, `cmp.field` and `cmp.list`. A widget is a
//! control: its `value` parameter is what it is set to, and its cook puts
//! that out as a channel, which any parameter follows by a channel
//! binding. Wired into a Panel (`cmp.panel`, [`crate::panel`]) it is drawn
//! there, in the Viewer and in perform mode; moving it sets the live value
//! of `value` (the app, `panel_run.rs`), so the cook here is the same
//! whoever moved it: the performer, a mapped controller, a timeline track
//! or an edit.
//!
//! The cooks allocate nothing; a Field or List replaces its text output
//! only when the text changes.

use lsr_core::dat::Dat;
use lsr_core::registry::{OpFamily, OperatorSchema, ParamSchema, SocketSchema, WireType};
use lsr_gpu::engine::{SigCtx, SigOp};

pub const BUTTON: &str = "cmp.button";
pub const SLIDER: &str = "cmp.slider";
pub const XY: &str = "cmp.xy";
pub const FIELD: &str = "cmp.field";
pub const LIST: &str = "cmp.list";

/// Every widget type.
pub const TYPES: [&str; 5] = [BUTTON, SLIDER, XY, FIELD, LIST];

/// The parameter a widget is set by.
pub const VALUE: &str = "value";

/// A Button's modes.
pub const MODES: [&str; 2] = ["momentary", "toggle"];

/// Whether `type_id` is a widget's.
pub fn is_widget(type_id: &str) -> bool {
    TYPES.contains(&type_id)
}

/// The lines of a List's `items` that are items: trimmed, empty ones left
/// out.
pub fn items(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty())
}

fn socket(name: &str, wire: WireType) -> SocketSchema {
    SocketSchema {
        name: name.into(),
        wire,
        optional: true,
        feedback: false,
    }
}

fn label() -> ParamSchema {
    ParamSchema::string("label", "Label", "")
        .help("The text shown with the widget in a Panel. Empty: the node's name.")
}

fn widget(
    type_id: &str,
    label: &str,
    summary: &str,
    params: Vec<ParamSchema>,
    text: bool,
) -> OperatorSchema {
    let mut outputs = vec![socket("out", WireType::Sig)];
    if text {
        outputs.push(socket("text", WireType::Dat));
    }
    OperatorSchema {
        type_id: type_id.into(),
        family: OpFamily::Cmp,
        label: label.into(),
        summary: summary.into(),
        version: 1,
        params,
        inputs: vec![],
        outputs,
        capabilities: vec![],
        cook_budget_us: 20,
        time_dependent: false,
        sink: false,
        grows: false,
    }
}

pub fn button_schema() -> OperatorSchema {
    widget(
        BUTTON,
        "Button",
        "A button for a Panel: puts 1 out while it is on and 0 while it is off, as one channel. Wire it into a Panel to show it; bind any toggle or number to its channel.",
        vec![
            label(),
            ParamSchema::string("name", "Channel", "button")
                .help("The name of the channel it puts out."),
            ParamSchema::menu("mode", "Mode", &MODES, "momentary")
                .help("`momentary`: on while it is held. `toggle`: each press turns it on or off."),
            ParamSchema::toggle(VALUE, "Value", false)
                .help("Whether it is on. Pressing it in a Panel sets this as a live value: no undo step. Save stores a `toggle` Button as it is and a `momentary` one off."),
        ],
        false,
    )
}

pub fn slider_schema() -> OperatorSchema {
    widget(
        SLIDER,
        "Slider",
        "A slider for a Panel: puts its value out as one channel, kept between Minimum and Maximum. Wire it into a Panel to show it; bind any number to its channel.",
        vec![
            label(),
            ParamSchema::string("name", "Channel", "slider")
                .help("The name of the channel it puts out."),
            ParamSchema::float("min", "Minimum", 0.0, None, None)
                .help("The lowest value. If it is above Maximum, the two change places."),
            ParamSchema::float("max", "Maximum", 1.0, None, None)
                .help("The highest value."),
            ParamSchema::float("step", "Step", 0.0, Some(0.0), None)
                .help("The slider moves in steps of this size in a Panel. 0: smoothly."),
            ParamSchema::float(VALUE, "Value", 0.0, None, None)
                .help("Where the slider is. Moving it in a Panel sets this as a live value: no undo step, and Save stores it."),
        ],
        false,
    )
}

pub fn xy_schema() -> OperatorSchema {
    widget(
        XY,
        "XY Pad",
        "A pad for a Panel that is moved in two directions at once: puts its position out as two channels, each from 0 to 1 (x to the right, y upwards). Wire it into a Panel to show it.",
        vec![
            label(),
            ParamSchema::string("name_x", "X Channel", "x")
                .help("The name of the channel with the position across."),
            ParamSchema::string("name_y", "Y Channel", "y")
                .help("The name of the channel with the position upwards."),
            ParamSchema::vec(VALUE, "Value", &[0.5, 0.5])
                .help("The position, each part from 0 to 1. Moving the pad in a Panel sets this as a live value: no undo step, and Save stores it."),
        ],
        false,
    )
}

pub fn field_schema() -> OperatorSchema {
    widget(
        FIELD,
        "Field",
        "A text field for a Panel: puts its text out on `text` and, when the text is a number, that number as one channel (0 otherwise). Wire `out` into a Panel to show it; wire `text` to anything that takes text.",
        vec![
            label(),
            ParamSchema::string("name", "Channel", "field")
                .help("The name of the channel it puts out."),
            ParamSchema::string(VALUE, "Value", "")
                .help("The text. Typing in a Panel and pressing Enter sets this as a live value: no undo step, and Save stores it."),
        ],
        true,
    )
}

pub fn list_schema() -> OperatorSchema {
    widget(
        LIST,
        "List",
        "A list for a Panel to choose one item from: puts the chosen item's number out as one channel (the first is 0) and its text on `text`. Wire `out` into a Panel to show it.",
        vec![
            label(),
            ParamSchema::string("name", "Channel", "list")
                .help("The name of the channel it puts out."),
            ParamSchema::string("items", "Items", "One\nTwo\nThree")
                .multiline()
                .help("The items, one on each line. Empty lines are left out."),
            ParamSchema::int(VALUE, "Value", 0, Some(0), None)
                .help("The number of the chosen item, the first being 0. Choosing in a Panel sets this as a live value: no undo step, and Save stores it."),
        ],
        true,
    )
}

/// `name`, or `fallback` when it is empty.
fn named<'a>(name: &'a str, fallback: &'a str) -> &'a str {
    if name.is_empty() { fallback } else { name }
}

/// Puts `text` on the node's DAT output if it is not there yet.
fn put_text(ctx: &mut SigCtx<'_>, text: &str) {
    if let Some(out) = ctx.dat.output.as_deref_mut()
        && out.as_text() != text
    {
        *out = Dat::text(text);
    }
}

struct Button;
impl SigOp for Button {
    fn cook(&mut self, ctx: &mut SigCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let on = if p.bool(VALUE) { 1.0 } else { 0.0 };
        ctx.output.writer().push(named(p.str("name"), "button"), on);
        Ok(())
    }
}

/// A Slider's value as it is put out: between `min` and `max`, whichever
/// is the larger.
pub fn slider_value(value: f64, min: f64, max: f64) -> f64 {
    let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
    if value.is_nan() {
        lo
    } else {
        value.clamp(lo, hi)
    }
}

struct Slider;
impl SigOp for Slider {
    fn cook(&mut self, ctx: &mut SigCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let v = slider_value(
            f64::from(p.f32(VALUE)),
            f64::from(p.f32("min")),
            f64::from(p.f32("max")),
        );
        ctx.output
            .writer()
            .push(named(p.str("name"), "slider"), v as f32);
        Ok(())
    }
}

struct Xy;
impl SigOp for Xy {
    fn cook(&mut self, ctx: &mut SigCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let v = p.vec4(VALUE);
        let part = |x: f32| if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) };
        let mut w = ctx.output.writer();
        w.push(named(p.str("name_x"), "x"), part(v[0]));
        w.push(named(p.str("name_y"), "y"), part(v[1]));
        Ok(())
    }
}

struct Field;
impl SigOp for Field {
    fn cook(&mut self, ctx: &mut SigCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let text = p.str(VALUE);
        let number = text
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        ctx.output
            .writer()
            .push(named(p.str("name"), "field"), number);
        put_text(ctx, text);
        Ok(())
    }
}

/// The item a List's `value` chooses among `count`: the last one when it
/// is past the end, 0 for an empty list.
pub fn list_index(value: i64, count: usize) -> usize {
    usize::try_from(value)
        .unwrap_or(0)
        .min(count.saturating_sub(1))
}

struct List;
impl SigOp for List {
    fn cook(&mut self, ctx: &mut SigCtx<'_>) -> Result<(), String> {
        let p = ctx.params;
        let text = p.str("items");
        let at = list_index(p.i64(VALUE), items(text).count());
        ctx.output
            .writer()
            .push(named(p.str("name"), "list"), at as f32);
        put_text(ctx, items(text).nth(at).unwrap_or(""));
        Ok(())
    }
}

/// A widget's schema and what makes its operator.
pub type Def = (fn() -> OperatorSchema, fn() -> Box<dyn SigOp>);

/// Every widget.
pub const DEFS: [Def; 5] = [
    (button_schema, || Box::new(Button)),
    (slider_schema, || Box::new(Slider)),
    (xy_schema, || Box::new(Xy)),
    (field_schema, || Box::new(Field)),
    (list_schema, || Box::new(List)),
];

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use lsr_core::graph::{Edit, Network, Node, NodeId, Param};
    use lsr_core::registry::Registry;
    use lsr_gpu::engine::{Channels, DatIo, Params, SigInputs};
    use serde_json::{Value, json};

    use super::*;

    /// Cooks one widget with `params`: its channels and its text.
    fn cook(type_id: &str, params: &[(&str, Value)]) -> (Vec<(String, f32)>, String) {
        let mut reg = Registry::default();
        crate::register(&mut reg);
        let mut net = Network::default();
        let id = net.alloc_id();
        net.apply(
            &reg,
            Edit::AddNode {
                node: Node::new(id, type_id, "w1"),
            },
        )
        .unwrap();
        for (p, v) in params {
            net.apply(
                &reg,
                Edit::SetParam {
                    node: id,
                    param: (*p).into(),
                    value: Some(Param::constant(v.clone())),
                },
            )
            .unwrap_or_else(|e| panic!("{type_id}.{p}: {e}"));
        }
        let sig: HashMap<NodeId, Channels> = HashMap::new();
        let mut out = Channels::default();
        let mut text = Dat::default();
        let (_, create) = DEFS
            .iter()
            .find(|d| (d.0)().type_id == type_id)
            .expect("a widget type");
        let mut op = create();
        // Twice: the second cook finds its text already there.
        for _ in 0..2 {
            let mut ctx = SigCtx {
                dat: DatIo {
                    output: Some(&mut text),
                    ..DatIo::none()
                },
                inputs: SigInputs::new(&[], &sig),
                output: &mut out,
                params: Params::new(&net, &reg, &sig, id),
                time: 0.0,
                dt: 0.0,
                frame: 0,
            };
            op.cook(&mut ctx).unwrap();
        }
        let channels = (0..out.len())
            .map(|c| (out.name(c).to_owned(), out.last(c)))
            .collect();
        (channels, text.as_text().into_owned())
    }

    fn one(type_id: &str, params: &[(&str, Value)]) -> (String, f32) {
        let (channels, _) = cook(type_id, params);
        assert_eq!(channels.len(), 1, "{channels:?}");
        channels[0].clone()
    }

    #[test]
    fn a_button_puts_out_one_or_zero() {
        assert_eq!(one(BUTTON, &[]), ("button".into(), 0.0));
        assert_eq!(
            one(BUTTON, &[(VALUE, json!(true)), ("name", json!("flash"))]),
            ("flash".into(), 1.0)
        );
        // An emptied name is still a channel.
        assert_eq!(one(BUTTON, &[("name", json!(""))]).0, "button");
    }

    #[test]
    fn a_slider_stays_between_its_ends() {
        assert_eq!(
            one(SLIDER, &[(VALUE, json!(0.25))]),
            ("slider".into(), 0.25)
        );
        assert_eq!(one(SLIDER, &[(VALUE, json!(7.0))]).1, 1.0);
        assert_eq!(one(SLIDER, &[(VALUE, json!(-7.0))]).1, 0.0);
        let ends = [("min", json!(10.0)), ("max", json!(-10.0))];
        let at = |v: f64| {
            let mut p = ends.to_vec();
            p.push((VALUE, json!(v)));
            one(SLIDER, &p).1
        };
        assert_eq!(at(4.0), 4.0, "ends the other way round");
        assert_eq!(at(40.0), 10.0);
        assert_eq!(at(-40.0), -10.0);
    }

    #[test]
    fn a_pad_puts_out_two_channels_from_zero_to_one() {
        let (channels, _) = cook(XY, &[]);
        assert_eq!(channels, [("x".into(), 0.5), ("y".into(), 0.5)]);
        let (channels, _) = cook(
            XY,
            &[(VALUE, json!([-1.0, 3.0])), ("name_y", json!("height"))],
        );
        assert_eq!(channels, [("x".into(), 0.0), ("height".into(), 1.0)]);
    }

    #[test]
    fn a_field_puts_out_its_text_and_its_number() {
        let (channels, text) = cook(FIELD, &[(VALUE, json!(" 12.5 "))]);
        assert_eq!(channels, [("field".into(), 12.5)]);
        assert_eq!(text, " 12.5 ", "the text as typed");
        let (channels, text) = cook(FIELD, &[(VALUE, json!("a red moon"))]);
        assert_eq!(channels[0].1, 0.0, "not a number");
        assert_eq!(text, "a red moon");
        assert_eq!(cook(FIELD, &[(VALUE, json!("inf"))]).0[0].1, 0.0);
    }

    #[test]
    fn a_list_puts_out_the_chosen_item() {
        let items = ("items", json!("red\n\n  green  \nblue\n"));
        let (channels, text) = cook(LIST, &[items.clone(), (VALUE, json!(1))]);
        assert_eq!(channels, [("list".into(), 1.0)]);
        assert_eq!(text, "green", "empty lines are no items");
        let (channels, text) = cook(LIST, &[items, (VALUE, json!(9))]);
        assert_eq!(
            (channels[0].1, text.as_str()),
            (2.0, "blue"),
            "past the end"
        );
        let (channels, text) = cook(LIST, &[("items", json!(""))]);
        assert_eq!((channels[0].1, text.as_str()), (0.0, ""), "an empty list");
    }
}
