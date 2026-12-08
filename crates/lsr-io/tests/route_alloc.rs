//! CLAUDE.md rule 2: a vector an OSCQuery route holds allocates nothing
//! per frame while its other components follow their expression, and
//! neither does a control that moves a colour, a vector or a menu.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use lsr_core::graph::{NodeId, assign_value};
use lsr_core::registry::ParamKind;
use lsr_format::mappings::{Curve, Mapping, Mappings, Mode, Source, Target};
use lsr_io::mapping::{MappingRuntime, Route};
use serde_json::{Value, json};

struct Counting;

thread_local! {
    /// Only this test's frames are measured, not other tests' threads.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    /// Allocations of this test's frames (each test runs on its own thread).
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}

fn count() {
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
    }
}

// SAFETY: forwards to the system allocator; only counts calls.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const N: NodeId = NodeId(1);

/// One frame: the runtime's update, its writes applied as live values.
/// Only the runtime is counted; `current` stands in for the engine's value.
fn frame(rt: &mut MappingRuntime, kind: &ParamKind, live: &mut Value, t: f64) -> usize {
    let current = live.clone();
    COUNTING.with(|c| c.set(true));
    rt.update(
        &Mappings::default(),
        |n, p| (n == N && p == "scale").then_some((kind, &current)),
        |_, _, i| (i > 0).then(|| (t + i as f64).sin()),
    );
    let mut n = 0;
    for (_, _, v) in rt.writes() {
        assign_value(live, v);
        n += 1;
    }
    COUNTING.with(|c| c.set(false));
    n
}

#[test]
fn a_held_route_allocates_nothing_per_frame() {
    let kind = ParamKind::Vec { n: 3 };
    let mut rt = MappingRuntime::new();
    rt.set_routes(vec![Route {
        address: "/s".into(),
        node: N,
        param: "scale".into(),
        kind: kind.clone(),
    }]);
    let mut live = json!([1.0, 1.0, 1.0]);
    rt.hub().push_osc("/s", &[0.5]);
    assert_eq!(frame(&mut rt, &kind, &mut live, 0.0), 1);
    assert_eq!(frame(&mut rt, &kind, &mut live, 1.0), 1, "warm-up");
    ALLOCS.set(0);
    for f in 2..100 {
        assert_eq!(
            frame(&mut rt, &kind, &mut live, f64::from(f)),
            1,
            "frame {f}: [1] and [2] follow the expression"
        );
        assert_eq!(live[0], json!(0.5), "frame {f}: OSC holds [0]");
    }
    assert_eq!(ALLOCS.get(), 0, "allocations per frame");
}

/// A mapping from OSC address `address` onto `param` of the node.
fn mapping(id: u64, address: &str, param: &str, component: Option<usize>, top: f64) -> Mapping {
    Mapping {
        id,
        source: Source::Osc {
            address: address.into(),
            arg: 0,
        },
        target: Target {
            node: N,
            param: param.into(),
            component,
        },
        input: [0.0, 1.0],
        output: [0.0, top],
        curve: Curve::Linear,
        mode: Mode::Absolute,
        pickup: false,
    }
}

/// Two faders on two components of one colour, a route setting a whole
/// vector and a fader on a menu, all moving every frame.
#[test]
fn moving_controls_allocate_nothing_per_frame() {
    let kinds = [
        ("tint", ParamKind::Colour, json!([0.0, 0.0, 0.0, 1.0])),
        ("scale", ParamKind::Vec { n: 3 }, json!([1.0, 1.0, 1.0])),
        (
            "mode",
            ParamKind::Menu {
                options: vec!["first".into(), "second".into(), "a third option".into()],
            },
            json!("first"),
        ),
    ];
    let maps = Mappings {
        mappings: vec![
            mapping(1, "/r", "tint", Some(0), 1.0),
            mapping(2, "/g", "tint", Some(1), 1.0),
            mapping(3, "/m", "mode", None, 2.0),
        ],
        next_id: 4,
        ..Mappings::default()
    };
    let mut rt = MappingRuntime::new();
    rt.set_routes(vec![Route {
        address: "/s".into(),
        node: N,
        param: "scale".into(),
        kind: kinds[1].1.clone(),
    }]);
    let mut live: Vec<Value> = kinds.iter().map(|k| k.2.clone()).collect();
    let mut frame = |rt: &mut MappingRuntime, f: u32| {
        let x = f64::from(f % 50) / 49.0;
        let current = live.clone();
        let at = |p: &str| kinds.iter().position(|k| k.0 == p);
        // Messages arrive on the listener's thread; the frame is the update.
        rt.hub().push_osc("/r", &[x]);
        rt.hub().push_osc("/g", &[1.0 - x]);
        rt.hub().push_osc("/m", &[x]);
        rt.hub().push_osc("/s", &[x, x, x]);
        COUNTING.with(|c| c.set(true));
        rt.update(
            &maps,
            |n, p| at(p).filter(|_| n == N).map(|i| (&kinds[i].1, &current[i])),
            |_, _, _| None,
        );
        let mut n = 0;
        for (_, p, v) in rt.writes() {
            assign_value(&mut live[at(p).unwrap()], v);
            n += 1;
        }
        COUNTING.with(|c| c.set(false));
        n
    };
    // The first update is what tells the hub of the mappings.
    frame(&mut rt, 0);
    for f in 0..50 {
        assert_eq!(frame(&mut rt, f), 3, "warm-up, through every menu option");
    }
    ALLOCS.set(0);
    for f in 50..200 {
        assert_eq!(frame(&mut rt, f), 3, "frame {f}");
    }
    assert_eq!(ALLOCS.get(), 0, "allocations per frame");
    assert_eq!(live[0][0], json!(1.0), "the colour followed its faders");
    assert_eq!(live[2], json!("a third option"));
}
