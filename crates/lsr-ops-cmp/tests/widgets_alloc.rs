//! Rule 2 for the widgets and the Panel: once warm, a cook allocates
//! nothing, with the value moving every frame as it does under a
//! performer's hand. A Field or List whose text changes replaces its text
//! output, which is a move of the widget and not a steady frame; here the
//! text stays and the number moves.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;

use lsr_core::dat::Dat;
use lsr_core::graph::{Edit, Network, Node, NodeId, Param};
use lsr_core::registry::Registry;
use lsr_gpu::engine::{Channels, DatIo, Params, SigCtx, SigInputs};
use lsr_ops_cmp::{panel, widgets};
use serde_json::{Value, json};

struct Counting;
thread_local! {
    static COUNTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ALLOCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
// SAFETY: forwards to the system allocator; only counts calls on threads
// that turned counting on.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(std::cell::Cell::get).unwrap_or(false) {
            let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.try_with(std::cell::Cell::get).unwrap_or(false) {
            let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

/// Allocations made by `f` on this thread.
fn allocations(f: impl FnOnce()) -> usize {
    let before = ALLOCS.with(std::cell::Cell::get);
    COUNTING.with(|c| c.set(true));
    f();
    COUNTING.with(|c| c.set(false));
    ALLOCS.with(std::cell::Cell::get) - before
}

fn set(net: &mut Network, reg: &Registry, node: NodeId, param: &str, value: Value) {
    net.apply(
        reg,
        Edit::SetParam {
            node,
            param: param.into(),
            value: Some(Param::constant(value)),
        },
    )
    .unwrap_or_else(|e| panic!("{param}: {e}"));
}

/// Allocations in 120 cooks of one widget, its `value` set by `value(f)`
/// before each (the setting is the editor's, and is not counted).
fn widget(type_id: &str, params: &[(&str, Value)], value: impl Fn(u32) -> Value) -> usize {
    let mut reg = Registry::default();
    lsr_ops_cmp::register(&mut reg);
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
        set(&mut net, &reg, id, p, v.clone());
    }
    let sig: HashMap<NodeId, Channels> = HashMap::new();
    let mut out = Channels::default();
    let mut text = Dat::default();
    let (_, create) = widgets::DEFS
        .iter()
        .find(|d| (d.0)().type_id == type_id)
        .expect("a widget type");
    let mut op = create();
    let mut total = 0;
    for f in 0..130 {
        set(&mut net, &reg, id, widgets::VALUE, value(f));
        let mut ctx = SigCtx {
            dat: DatIo {
                output: Some(&mut text),
                ..DatIo::none()
            },
            inputs: SigInputs::new(&[], &sig),
            output: &mut out,
            params: Params::new(&net, &reg, &sig, id),
            time: f64::from(f) / 60.0,
            dt: 1.0 / 60.0,
            frame: u64::from(f),
        };
        let n = allocations(|| op.cook(&mut ctx).unwrap());
        // Warm-up: the output gets its channels and its text.
        if f >= 10 {
            total += n;
        }
    }
    assert!(!out.is_empty(), "{type_id} put out a channel");
    total
}

#[test]
fn a_moving_widget_allocates_nothing_in_its_cook() {
    let x = |f: u32| f64::from(f % 50) / 49.0;
    assert_eq!(widget(widgets::BUTTON, &[], |f| json!(f % 2 == 0)), 0);
    assert_eq!(widget(widgets::SLIDER, &[], |f| json!(x(f))), 0, "Slider");
    let named = [("name", json!("a longer channel name than the default"))];
    assert_eq!(widget(widgets::SLIDER, &named, |f| json!(x(f))), 0, "named");
    let pad = |f: u32| json!([x(f), 1.0 - x(f)]);
    assert_eq!(widget(widgets::XY, &[], pad), 0, "XY Pad");
    // The text stays: a Field and a List replace their text output only
    // when it changes.
    assert_eq!(widget(widgets::FIELD, &[], |_| json!("12.5")), 0, "Field");
    let items = [("items", json!("first\nsecond\na third item"))];
    assert_eq!(widget(widgets::LIST, &items, |_| json!(2)), 0, "List");
}

#[test]
fn a_panel_allocates_nothing_in_its_cook() {
    let mut reg = Registry::default();
    lsr_ops_cmp::register(&mut reg);
    let mut net = Network::default();
    let id = net.alloc_id();
    net.apply(
        &reg,
        Edit::AddNode {
            node: Node::new(id, panel::TYPE_ID, "panel1"),
        },
    )
    .unwrap();
    let (a, b) = (NodeId(100), NodeId(101));
    let mut sources = vec![None; panel::INPUTS];
    sources[0] = Some(a);
    sources[5] = Some(b);
    let mut sig: HashMap<NodeId, Channels> = HashMap::new();
    let mut out = Channels::default();
    let mut op = panel::create();
    let mut total = 0;
    for f in 0..130u16 {
        // What the widgets put out this frame: theirs, not counted.
        let v = f32::from(f % 50) / 49.0;
        sig.insert(a, Channels::single(&["x", "y"], &[v, 1.0 - v]));
        sig.insert(b, Channels::single(&["speed"], &[4.0 * v]));
        let mut ctx = SigCtx {
            dat: DatIo::none(),
            inputs: SigInputs::new(&sources, &sig),
            output: &mut out,
            params: Params::new(&net, &reg, &sig, id),
            time: f64::from(f) / 60.0,
            dt: 1.0 / 60.0,
            frame: u64::from(f),
        };
        let n = allocations(|| op.cook(&mut ctx).unwrap());
        if f >= 10 {
            total += n;
        }
    }
    assert_eq!(out.len(), 3);
    assert_eq!(total, 0, "allocations in 120 cooks of the Panel");
}
