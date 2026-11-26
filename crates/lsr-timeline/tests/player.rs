//! A [`Player`] on an engine. CLAUDE.md rule 2 for the live path: a
//! playing player setting number and colour live values through
//! `Engine::set_live` allocates nothing after warm-up. The engine's own
//! frame cook (wgpu records passes) is measured separately and not part of
//! the claim, as in the IMG and PNT allocation tests. Stopping releases
//! only the live values the player still owns.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::Registry;
use lsr_format::timeline::TimelineDoc;
use lsr_gpu::engine::{Engine, EngineConfig, OpLibrary};
use lsr_timeline::Player;
use serde_json::json;

/// Counts allocations on the thread that turned counting on.
struct Counting;
thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}
fn tally() {
    if COUNTING.try_with(Cell::get).unwrap_or(false) {
        let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
    }
}
// SAFETY: forwards to the system allocator; only counts calls.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        tally();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        tally();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

fn count(f: impl FnOnce()) -> usize {
    ALLOCS.with(|n| n.set(0));
    COUNTING.with(|c| c.set(true));
    f();
    COUNTING.with(|c| c.set(false));
    ALLOCS.with(Cell::get)
}

fn engine() -> Option<Engine> {
    let instance = lsr_gpu::primary_instance();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
    else {
        let required = std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
        assert!(
            !required,
            "LSR_REQUIRE_GPU is set but there is no GPU adapter"
        );
        return None;
    };
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
    let mut reg = Registry::default();
    lsr_ops_img::register(&mut reg);
    lsr_ops_sig::register(&mut reg);
    let mut lib = OpLibrary::default();
    lsr_ops_img::library(&mut lib);
    lsr_ops_sig::library(&mut lib);
    let config = EngineConfig {
        width: 32,
        height: 16,
        format: wgpu::TextureFormat::Rgba8Unorm,
    };
    Some(Engine::new(device, queue, reg, lib, config))
}

fn add(e: &mut Engine, ty: &str) -> NodeId {
    let id = e.alloc_id();
    let name = e.network().unique_name(ty.split('.').nth(1).unwrap());
    e.edit(
        "add",
        [Edit::AddNode {
            node: Node::new(id, ty, name),
        }],
    )
    .unwrap();
    id
}

#[test]
fn playing_tracks_set_live_values_without_allocating() {
    let Some(mut e) = engine() else {
        return;
    };
    let colour = add(&mut e, "img.constant");
    let level = add(&mut e, "img.level");
    e.edit(
        "wire",
        [Edit::Connect {
            wire: Wire::new(Endpoint::new(colour, "out"), Endpoint::new(level, "in")),
        }],
    )
    .unwrap();

    let mut doc = TimelineDoc {
        length: 100.0,
        ..TimelineDoc::default()
    };
    for (node, param, component) in [
        (level, "brightness", None),
        (colour, "colour", Some(0)),
        (colour, "colour", Some(2)),
    ] {
        let t = doc.track_mut(node, param, component);
        t.set_key(0.0, 0.0);
        t.set_key(100.0, 1.0);
    }
    let mut p = Player::new(doc, &e);
    p.transport.play();
    let frame = |f: u32| f64::from(f) / 60.0;
    for f in 0..60 {
        p.tick(&mut e, frame(f));
        e.cook_frame(Some(level), frame(f)).unwrap();
    }

    // Every frame changes all three values: the player and set_live add
    // nothing.
    let mut ticks = 0;
    for f in 60..180 {
        ticks += count(|| p.tick(&mut e, frame(f)));
        e.cook_frame(Some(level), frame(f)).unwrap();
    }
    let live = e.live_values();
    assert!(live.get(level, "brightness").is_some());
    assert!(live.get(colour, "colour").is_some());
    // The first value of a parameter is stored (warm-up); changes are not.
    e.set_live(level, "gamma", Some(&json!(1.0)));
    let set = count(|| {
        for f in 1..61 {
            e.set_live(level, "gamma", Some(&json!(1.0 + f64::from(f) * 0.01)));
        }
    });
    let cook = count(|| {
        for f in 180..240 {
            e.cook_frame(Some(level), frame(f)).unwrap();
        }
    });
    eprintln!(
        "allocations: Player::tick x120 {ticks}, Engine::set_live x60 {set}, \
         cook_frame x60 (engine and wgpu, not claimed) {cook}"
    );
    assert_eq!(ticks, 0, "Player::tick with set_live, 120 frames");
    assert_eq!(set, 0, "Engine::set_live of a number, 60 changes");
}

/// The components of a vector track that are not keyed follow the
/// parameter's expression (PRD A66), not its stored value.
#[test]
fn unkeyed_components_follow_a_driven_colour() {
    let Some(mut e) = engine() else {
        return;
    };
    let colour = add(&mut e, "img.constant");
    e.edit(
        "expr",
        [Edit::SetParam {
            node: colour,
            param: "colour".into(),
            value: Some(Param {
                value: json!([0.0, 0.0, 0.0, 0.75]),
                expr: Some("0.25 + 0.25".into()),
                bind: None,
            }),
        }],
    )
    .unwrap();
    e.cook_frame(Some(colour), 0.0).unwrap();
    let mut doc = TimelineDoc {
        length: 10.0,
        ..TimelineDoc::default()
    };
    let t = doc.track_mut(colour, "colour", Some(0));
    t.set_key(0.0, 1.0);
    t.set_key(10.0, 1.0);
    let mut p = Player::new(doc, &e);
    p.transport.play();
    p.tick(&mut e, 0.0);
    // Red from the track; green and blue from the expression; the stored
    // alpha.
    assert_eq!(
        e.live_values().get(colour, "colour"),
        Some(&json!([1.0, 0.5, 0.5, 0.75]))
    );
}

/// The report an editor reads (PRD A78) is refilled in place while a
/// show runs: channels, an expression value and live values change every
/// frame and nothing is allocated for them. It gives the same answers as
/// the engine.
#[test]
fn a_report_is_refilled_without_allocating() {
    use lsr_gpu::report::Report;
    let Some(mut e) = engine() else {
        return;
    };
    let lfo = add(&mut e, "sig.lfo");
    let colour = add(&mut e, "img.constant");
    let level = add(&mut e, "img.level");
    e.edit(
        "wire and drive",
        [
            Edit::Connect {
                wire: Wire::new(Endpoint::new(colour, "out"), Endpoint::new(level, "in")),
            },
            Edit::SetParam {
                node: level,
                param: "gamma".into(),
                value: Some(Param {
                    value: json!(1.0),
                    expr: Some("0.25 + 0.25".into()),
                    bind: None,
                }),
            },
        ],
    )
    .unwrap();
    let mut doc = TimelineDoc {
        length: 100.0,
        ..TimelineDoc::default()
    };
    for (node, param, component) in [(level, "brightness", None), (colour, "colour", Some(0))] {
        let t = doc.track_mut(node, param, component);
        t.set_key(0.0, 0.0);
        t.set_key(100.0, 1.0);
    }
    let mut p = Player::new(doc, &e);
    p.transport.play();
    let frame = |f: u32| f64::from(f) / 60.0;
    let mut report = Report::default();
    let mut step = |e: &mut Engine, report: &mut Report, f: u32| {
        p.tick(e, frame(f));
        e.cook(&[level, lfo], frame(f)).unwrap();
        count(|| e.report(report))
    };
    for f in 0..30 {
        step(&mut e, &mut report, f);
    }
    let allocs: usize = (30..150).map(|f| step(&mut e, &mut report, f)).sum();
    assert_eq!(allocs, 0, "Engine::report, 120 frames");

    assert_eq!(report.frame, e.frame());
    assert_eq!(report.channels(lfo), e.channels(lfo));
    assert!(report.channels(lfo).is_some_and(|c| !c.is_empty()));
    assert_eq!(
        report.expression_value(level, "gamma"),
        e.expression_value(level, "gamma")
    );
    assert!(report.expression_value(level, "gamma").is_some());
    assert_eq!(
        report.live_values().get(level, "brightness"),
        e.live_values().get(level, "brightness")
    );
    assert!(report.live_values().get(colour, "colour").is_some());
    assert_eq!(report.stat(level), e.stat(level));
    for with_live in [true, false] {
        let params = report.params(e.network(), e.registry(), level, with_live);
        assert_eq!(
            params.number("brightness"),
            e.param_number(level, "brightness", with_live)
        );
        assert_eq!(params.number("gamma"), Some(0.5));
        let params = report.params(e.network(), e.registry(), colour, with_live);
        assert_eq!(
            params.component("colour", 0),
            e.param_component(colour, "colour", 0, with_live)
        );
    }

    // An error shows while it lasts; a removed node leaves the report.
    assert_eq!(report.error(level), None);
    e.edit(
        "break",
        [Edit::SetParam {
            node: level,
            param: "gamma".into(),
            value: Some(Param {
                value: json!(1.0),
                expr: Some("1 +".into()),
                bind: None,
            }),
        }],
    )
    .unwrap();
    e.cook(&[level], frame(150)).unwrap();
    e.report(&mut report);
    assert_eq!(report.error(level), e.error(level));
    assert!(report.error(level).is_some());
    e.undo().unwrap();
    e.cook(&[level], frame(151)).unwrap();
    e.report(&mut report);
    assert_eq!(report.error(level), None, "the error is gone");
    e.edit("remove", [Edit::RemoveNode { id: lfo }]).unwrap();
    e.cook(&[level], frame(152)).unwrap();
    e.report(&mut report);
    assert_eq!(report.channels(lfo), None);
    assert_eq!(report.stat(lfo), None);
}

/// A cue's edit is applied to the engine as one undo step, unless the
/// owner asked for the edits: then they wait for it and the engine's
/// network is left alone (the app commits them to its document, PRD A78).
#[test]
fn cue_edits_are_applied_or_handed_over() {
    use lsr_format::timeline::{Cue, CueAction};
    let Some(mut e) = engine() else {
        return;
    };
    let level = add(&mut e, "img.level");
    let doc = TimelineDoc {
        length: 10.0,
        cues: vec![Cue {
            id: 1,
            name: "Dim".into(),
            t: Some(0.0),
            when: None,
            actions: vec![CueAction::Set {
                node: level,
                param: "brightness".into(),
                value: json!(0.25),
            }],
        }],
        ..TimelineDoc::default()
    };
    let stored = |e: &Engine| {
        e.network()
            .param_value(e.registry(), level, "brightness")
            .cloned()
    };
    let before = stored(&e);

    let mut p = Player::new(doc.clone(), &e);
    p.hand_over_cue_edits();
    p.transport.play();
    p.tick(&mut e, 0.0);
    assert_eq!(stored(&e), before, "the engine's network is untouched");
    let kept: Vec<_> = p.take_cue_edits().collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].0, "Cue Dim");
    assert_eq!(
        kept[0].1,
        vec![Edit::SetParam {
            node: level,
            param: "brightness".into(),
            value: Some(Param::constant(json!(0.25))),
        }]
    );
    assert_eq!(p.take_cue_edits().count(), 0, "taken once");

    let mut p = Player::new(doc, &e);
    p.transport.play();
    p.tick(&mut e, 0.0);
    assert_eq!(stored(&e), Some(json!(0.25)), "applied directly");
    assert_eq!(p.take_cue_edits().count(), 0);
}

/// Stop clears what the timeline set, but not a value another writer (a
/// mapping) set on the same parameter since.
#[test]
fn stop_leaves_values_another_writer_set() {
    let Some(mut e) = engine() else {
        return;
    };
    let level = add(&mut e, "img.level");
    let mut doc = TimelineDoc {
        length: 10.0,
        ..TimelineDoc::default()
    };
    for param in ["brightness", "gamma"] {
        let t = doc.track_mut(level, param, None);
        t.set_key(0.0, 0.5);
        t.set_key(10.0, 1.0);
    }
    let mut p = Player::new(doc, &e);
    p.transport.play();
    p.tick(&mut e, 0.0);
    p.tick(&mut e, 0.5);
    assert!(e.live_values().get(level, "brightness").is_some());
    assert!(e.live_values().get(level, "gamma").is_some());
    let mapped = json!(0.125);
    e.set_live(level, "gamma", Some(&mapped));
    p.stop(&mut e);
    assert_eq!(e.live_values().get(level, "brightness"), None, "released");
    assert_eq!(
        e.live_values().get(level, "gamma"),
        Some(&mapped),
        "the mapping's value stays"
    );
}

/// The document's `[clock]` and `stage` mode set up the player, also
/// after a rebind; offline renders always drive the Stage.
#[test]
fn the_document_sets_the_clock_and_stage_mode() {
    use lsr_format::timeline::TimecodeClock;
    use lsr_timeline::ClockSource;
    let Some(mut e) = engine() else {
        return;
    };
    let tc = add(&mut e, "sig.timecode_in");
    let doc = TimelineDoc {
        follow_stage: true,
        clock: Some(TimecodeClock {
            node: tc,
            offset: 2.5,
        }),
        ..TimelineDoc::default()
    };
    let mut p = Player::new(doc.clone(), &e);
    assert_eq!(p.transport.clock, ClockSource::Timecode);
    assert_eq!(p.timecode_node(), Some(tc));
    assert_eq!(p.transport.chase.config.offset, 2.5);
    assert!(p.timeline().follow_stage());
    assert!(p.watched().contains(&tc), "the chased node cooks");

    p.rebind(TimelineDoc::default(), &mut e);
    assert_eq!(p.transport.clock, ClockSource::Internal);
    assert_eq!(p.timecode_node(), None);
    assert!(!p.timeline().follow_stage());

    let offline = Player::offline(doc, &e);
    assert!(
        !offline.timeline().follow_stage(),
        "offline drives the Stage"
    );
}

/// Conditions read numbers as their expression or binding drives them,
/// as they read a vector's components; live values are left out.
#[test]
fn conditions_read_driven_numbers() {
    use lsr_timeline::{EngineSignals, Signals};
    let Some(mut e) = engine() else {
        return;
    };
    let level = add(&mut e, "img.level");
    let colour = add(&mut e, "img.constant");
    for (node, param, value) in [
        (level, "brightness", json!(1.0)),
        (colour, "colour", json!([0.0, 0.0, 0.0, 1.0])),
    ] {
        e.edit(
            "expr",
            [Edit::SetParam {
                node,
                param: param.into(),
                value: Some(Param {
                    value,
                    expr: Some("0.25 + 0.5".into()),
                    bind: None,
                }),
            }],
        )
        .unwrap();
    }
    e.cook_frame(Some(level), 0.0).unwrap();
    e.cook_frame(Some(colour), 0.0).unwrap();
    e.set_live(level, "brightness", Some(&json!(0.125)));
    let s = EngineSignals(&e);
    assert_eq!(s.param(level, "brightness", None), Some(0.75), "driven");
    assert_eq!(s.param(colour, "colour", Some(1)), Some(0.75), "driven");
    assert_eq!(s.param(colour, "colour", Some(3)), Some(1.0), "stored");
    assert_eq!(s.param(colour, "colour", None), None, "not a number");
    assert_eq!(s.param(level, "gamma", None), Some(1.0), "stored");
}
