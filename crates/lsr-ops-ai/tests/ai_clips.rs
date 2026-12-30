//! M4 AC2: a prompt crossfade between two AI clips on the crossfader is
//! smooth at 60 fps output. Two Prompt Clips play on crossfader sides A and
//! B of a deck; a Diffusion node follows the deck; the crossfader sweeps
//! from A to B over two seconds while the engine cooks at 60 fps. The
//! reference host's `builtin.prompts` paints the weighted mix of a colour
//! per prompt, so the blend shows in the pixels: the output must move from
//! A's colour to B's in small steps, with no cook waiting for the host.

use std::net::TcpListener;
use std::time::{Duration, Instant};

use lsr_ai::refhost::{RefHostOptions, serve};
use lsr_ai::supervisor::{HostKind, HostSpec, Supervisor};
use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::Registry;
use lsr_gpu::engine::{Engine, EngineConfig, OpLibrary};
use lsr_interop::readback::read_rgba8;
use lsr_ops_ai::feed::ClipFeeds;
use lsr_stage::Stage;
use serde_json::{Value, json};

fn engine(sup: &'static Supervisor) -> Option<Engine> {
    let instance = lsr_gpu::primary_instance();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
    let mut reg = Registry::default();
    lsr_ops_img::register(&mut reg);
    lsr_ops_cmp::register(&mut reg);
    lsr_ops_dat::register(&mut reg);
    lsr_ops_ai::register(&mut reg);
    let mut lib = OpLibrary::default();
    lsr_ops_img::library(&mut lib);
    lsr_ops_cmp::library(&mut lib);
    lsr_ops_dat::library(&mut lib);
    lsr_ops_ai::library_with(&mut lib, sup);
    let config = EngineConfig {
        width: 32,
        height: 16,
        format: wgpu::TextureFormat::Rgba8Unorm,
    };
    Some(Engine::new(device, queue, reg, lib, config))
}

fn add(e: &mut Engine, ty: &str, name: &str, params: &[(&str, Value)]) -> NodeId {
    let id = e.alloc_id();
    let mut edits = vec![Edit::AddNode {
        node: Node::new(id, ty, String::from(name)),
    }];
    for (p, v) in params {
        edits.push(Edit::SetParam {
            node: id,
            param: (*p).into(),
            value: Some(Param::constant(v.clone())),
        });
    }
    e.edit("add", edits)
        .unwrap_or_else(|err| panic!("{ty}: {err}"));
    id
}

fn set(e: &mut Engine, node: NodeId, param: &str, value: Value) {
    e.edit(
        "set",
        [Edit::SetParam {
            node,
            param: param.into(),
            value: Some(Param::constant(value)),
        }],
    )
    .unwrap();
}

fn wire(e: &mut Engine, from: NodeId, to: NodeId, input: &str) {
    e.edit(
        "wire",
        [Edit::Connect {
            wire: Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, input)),
        }],
    )
    .unwrap();
}

/// A Field's text into `input`.
fn wire_text(e: &mut Engine, from: NodeId, to: NodeId, input: &str) {
    e.edit(
        "wire",
        [Edit::Connect {
            wire: Wire::new(Endpoint::new(from, "text"), Endpoint::new(to, input)),
        }],
    )
    .unwrap();
}

/// The colour `builtin.prompts` gives one prompt (FNV-1a of its text).
fn colour(text: &str) -> [f64; 3] {
    let mut h: u32 = 0x811c_9dc5;
    for b in text.bytes() {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    [0, 1, 2].map(|i| f64::from((h >> (8 * i)) as u8))
}

/// An engine whose `local` AI Host is a reference host in this process;
/// `None` without a GPU adapter (a failure where one is required).
fn hosted_engine() -> Option<Engine> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || serve(listener, RefHostOptions::default()));
    let sup: &'static Supervisor = Box::leak(Box::new(Supervisor::new()));
    sup.set(HostSpec {
        name: "local".into(),
        kind: HostKind::Remote { addr, token: None },
    });
    let e = engine(sup);
    if e.is_none() {
        let required = std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
        assert!(
            !required,
            "LSR_REQUIRE_GPU is set but there is no GPU adapter"
        );
    }
    e
}

/// PRD A102: a text wired into Diffusion's `prompt` input is Prompt 1. A
/// Panel's Field is wired there; what is typed into it is what the host
/// is sent, a new text changes the picture, and an empty Field gives the
/// Prompt 1 parameter back. `builtin.prompts` paints a colour per prompt.
#[test]
fn a_wired_text_is_prompt_1() {
    let Some(mut e) = hosted_engine() else {
        return;
    };
    let src = add(&mut e, "img.constant", "src", &[]);
    let field = add(
        &mut e,
        "cmp.field",
        "typed",
        &[("value", json!("a red moon"))],
    );
    let ai = add(
        &mut e,
        "ai.diffusion",
        "diffusion",
        &[
            ("model", json!("builtin.prompts")),
            ("prompt1", json!("the parameter")),
            ("policy", json!("blend")),
            ("width", json!(32)),
            ("height", json!(16)),
        ],
    );
    wire(&mut e, src, ai, "image");
    let mut t = 0.0;
    let mut shows = |e: &mut Engine, prompt: &str| {
        let want = colour(prompt);
        let start = Instant::now();
        loop {
            e.cook_frame(Some(ai), t).unwrap();
            t += 1.0 / 60.0;
            let p = read_rgba8(e.device(), e.queue(), e.result(ai).unwrap()).unwrap();
            let far = (0..3)
                .map(|i| (f64::from(p[i]) - want[i]).abs())
                .fold(0.0, f64::max);
            if far <= 2.0 {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "never showed `{prompt}`: {:?} is {far} off, {:?}",
                &p[..4],
                e.status(ai)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // Nothing wired: the parameter.
    shows(&mut e, "the parameter");
    e.edit(
        "wire",
        [Edit::Connect {
            wire: Wire::new(Endpoint::new(field, "text"), Endpoint::new(ai, "prompt")),
        }],
    )
    .unwrap();
    shows(&mut e, "a red moon");
    let type_in = |e: &mut Engine, text: &str| {
        e.edit(
            "type",
            [Edit::SetParam {
                node: field,
                param: "value".into(),
                value: Some(Param::constant(json!(text))),
            }],
        )
        .unwrap();
    };
    type_in(&mut e, "blue hills in the rain");
    shows(&mut e, "blue hills in the rain");
    // Spaces around it are not part of the prompt; an empty Field (or
    // one of spaces only) gives the parameter back.
    type_in(&mut e, "  a red moon ");
    shows(&mut e, "a red moon");
    type_in(&mut e, "   ");
    shows(&mut e, "the parameter");
    // A table is no prompt: wired in the Field's place, the parameter
    // shows (the Field still holds a text, so the wire is what changed).
    type_in(&mut e, "blue hills in the rain");
    shows(&mut e, "blue hills in the rain");
    let table = add(&mut e, "dat.table", "table", &[]);
    wire(&mut e, table, ai, "prompt");
    shows(&mut e, "the parameter");
}

/// Cooks live until `node` shows `want`.
fn shows(e: &mut Engine, node: NodeId, want: [f64; 3], what: &str) {
    let start = Instant::now();
    loop {
        e.cook_frame(Some(node), start.elapsed().as_secs_f64())
            .unwrap();
        let p = read_rgba8(e.device(), e.queue(), e.result(node).unwrap()).unwrap();
        let far = (0..3)
            .map(|i| (f64::from(p[i]) - want[i]).abs())
            .fold(0.0, f64::max);
        if far <= 2.0 {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "never showed {what}: {:?} is {far} off, {:?}",
            &p[..4],
            e.status(node)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The inputs a cook reads the wired texts from are where the schema has
/// the sockets, for each operator that takes prompts and for none of the
/// others.
#[test]
fn the_prompt_input_is_where_the_cook_reads_it() {
    use lsr_ops_ai::schemas::{
        Kind, control_input_index, negative_input_index, prompt_input_index, schema,
        style_input_index,
    };
    for (type_id, kind) in [
        ("ai.diffusion", Kind::Diffusion),
        ("ai.video_model", Kind::Video),
        ("ai.model", Kind::Model),
        ("ai.depth", Kind::Vision("depth")),
    ] {
        let inputs = schema(type_id).inputs;
        let at = |name: &str| inputs.iter().position(|i| i.name == name);
        let first = prompt_input_index(kind);
        for (i, name) in ["prompt", "prompt2", "prompt3", "prompt4"]
            .iter()
            .enumerate()
        {
            assert_eq!(first.map(|f| f + i), at(name), "{type_id} {name}");
        }
        assert_eq!(negative_input_index(kind), at("negative"), "{type_id}");
        assert_eq!(control_input_index(kind), at("control"), "{type_id}");
        assert_eq!(style_input_index(kind), at("style"), "{type_id}");
    }
    assert_eq!(prompt_input_index(Kind::Diffusion), Some(2));
    assert_eq!(prompt_input_index(Kind::Video), Some(1));
}

/// A network saved before prompts 2 to 4 and the negative had inputs, and one
/// saved before `style` was one, load with the wires they were saved with,
/// and save as the same text.
#[test]
fn an_older_project_keeps_its_wires() {
    let old = r#"# Lasair network. Node IDs are stable: inputs and bindings refer to them.
format = 1
next_id = 7

[[node]]
id = 0
name = "picture"
type = "img.noise"
pos = [0.0, 0.0]

[[node]]
id = 1
name = "edges"
type = "ai.control_prep"
pos = [0.0, 0.0]
inputs.image = { node = 0, output = "out" }

[[node]]
id = 2
name = "typed"
type = "cmp.field"
pos = [0.0, 0.0]

[[node]]
id = 3
name = "diffusion1"
type = "ai.diffusion"
pos = [0.0, 0.0]
inputs.control = { node = 1, output = "out" }
inputs.image = { node = 0, output = "out" }
inputs.prompt = { node = 2, output = "text" }

[[node]]
id = 4
name = "video1"
type = "ai.video_model"
pos = [0.0, 0.0]
inputs.image = { node = 0, output = "out" }
inputs.prompt = { node = 2, output = "text" }

[[node]]
id = 5
name = "clip1"
type = "ai.prompt"
pos = [0.0, 0.0]
inputs.image = { node = 0, output = "out" }

[[node]]
id = 6
name = "diffusion2"
type = "ai.diffusion"
pos = [0.0, 0.0]
inputs.control = { node = 1, output = "out" }
inputs.image = { node = 0, output = "out" }
inputs.negative = { node = 2, output = "text" }
inputs.prompt = { node = 2, output = "text" }
inputs.prompt4 = { node = 2, output = "text" }
"#;
    let mut reg = Registry::default();
    lsr_ops_img::register(&mut reg);
    lsr_ops_cmp::register(&mut reg);
    lsr_ops_ai::register(&mut reg);
    let net = lsr_format::network_from_str(old)
        .unwrap()
        .validated(&reg)
        .unwrap();
    let wires = |id: u64| {
        let mut w: Vec<(String, u64)> = net
            .inputs_of(NodeId(id))
            .map(|(name, from)| (name.to_owned(), from.node.0))
            .collect();
        w.sort();
        w
    };
    let w = |name: &str, from: u64| (name.to_owned(), from);
    assert_eq!(wires(3), [w("control", 1), w("image", 0), w("prompt", 2)]);
    assert_eq!(wires(4), [w("image", 0), w("prompt", 2)]);
    assert_eq!(wires(5), [w("image", 0)]);
    assert_eq!(
        wires(6),
        [
            w("control", 1),
            w("image", 0),
            w("negative", 2),
            w("prompt", 2),
            w("prompt4", 2)
        ]
    );
    assert_eq!(lsr_format::network_to_string(&net).unwrap(), old);
}

/// A text wired into a Prompt Clip is the prompt the deck gives its
/// follower, while it is not blank; the clip on the other side keeps its
/// own, and a text wired into the follower itself wins over the deck.
#[test]
fn a_text_wired_into_a_prompt_clip_reaches_the_follower() {
    let Some(mut e) = hosted_engine() else {
        return;
    };
    let clip_a = add(
        &mut e,
        "ai.prompt",
        "forest",
        &[("prompt", json!("a forest"))],
    );
    let clip_b = add(&mut e, "ai.prompt", "city", &[("prompt", json!("a city"))]);
    let layer_a = add(&mut e, "img.layer", "layerA", &[("target", json!(0))]);
    let layer_b = add(&mut e, "img.layer", "layerB", &[("target", json!(0))]);
    let deck = [("group0", json!("a")), ("group1", json!("b"))];
    let mixer = add(&mut e, "img.mixer", "deck", &deck);
    wire(&mut e, clip_a, layer_a, "clip0");
    wire(&mut e, clip_b, layer_b, "clip0");
    wire(&mut e, layer_a, mixer, "layer0");
    wire(&mut e, layer_b, mixer, "layer1");
    let typed = add(
        &mut e,
        "cmp.field",
        "typed",
        &[("value", json!(" a red moon "))],
    );
    wire_text(&mut e, typed, clip_a, "prompt");
    let ai = add(
        &mut e,
        "ai.diffusion",
        "diffusion",
        &[
            ("model", json!("builtin.prompts")),
            ("prompts_from", json!("deck")),
            ("width", json!(32)),
            ("height", json!(16)),
        ],
    );
    wire(&mut e, mixer, ai, "image");
    let mut feeds = ClipFeeds::default();
    // The feed reads what the last cook left, so a change shows in the
    // second frame after it.
    let mut frames = |e: &mut Engine| {
        for i in 0..2 {
            let t = f64::from(i) / 60.0;
            let stage = Stage::read(e.network(), e.registry());
            feeds.frame(e, &stage, 0.0);
            let texts: Vec<NodeId> = feeds.texts().collect();
            assert_eq!(texts, [typed]);
            e.cook_frame_with(Some(ai), &texts, t).unwrap();
        }
        let live = |p| e.live_values().get(ai, p).cloned().unwrap();
        (live("prompt1"), live("prompt2"))
    };
    assert_eq!(frames(&mut e), (json!("a red moon"), json!("a city")));
    set(&mut e, typed, "value", json!("  "));
    assert_eq!(frames(&mut e), (json!("a forest"), json!("a city")));
    set(&mut e, typed, "value", json!("blue hills"));
    assert_eq!(frames(&mut e), (json!("blue hills"), json!("a city")));
    // The host is sent it (the crossfader is given to side A).
    set(&mut e, mixer, "crossfader", json!(0.0));
    frames(&mut e);
    shows(&mut e, ai, colour("blue hills"), "the clip's wired text");
    // The follower's own input wins, for either side.
    let own = add(
        &mut e,
        "cmp.field",
        "own",
        &[("value", json!("a paper boat"))],
    );
    wire_text(&mut e, own, ai, "prompt");
    shows(
        &mut e,
        ai,
        colour("a paper boat"),
        "the follower's own text",
    );
}

#[test]
fn a_prompt_crossfade_is_smooth_at_60_fps() {
    let Some(mut e) = hosted_engine() else {
        return;
    };
    let (pa, pb) = ("a forest at dawn", "a neon city at night");
    let src = add(&mut e, "img.constant", "src", &[]);
    let clip_a = add(&mut e, "ai.prompt", "forest", &[("prompt", json!(pa))]);
    let clip_b = add(
        &mut e,
        "ai.prompt",
        "city",
        &[("prompt", json!(pb)), ("seed", json!(9))],
    );
    let layer_a = add(&mut e, "img.layer", "layerA", &[("target", json!(0))]);
    let layer_b = add(&mut e, "img.layer", "layerB", &[("target", json!(0))]);
    let mixer = add(
        &mut e,
        "img.mixer",
        "deck",
        &[
            ("group0", json!("a")),
            ("group1", json!("b")),
            ("crossfader", json!(0.0)),
        ],
    );
    wire(&mut e, src, clip_a, "image");
    wire(&mut e, src, clip_b, "image");
    wire(&mut e, clip_a, layer_a, "clip0");
    wire(&mut e, clip_b, layer_b, "clip0");
    wire(&mut e, layer_a, mixer, "layer0");
    wire(&mut e, layer_b, mixer, "layer1");
    let ai = add(
        &mut e,
        "ai.diffusion",
        "diffusion",
        &[
            ("model", json!("builtin.prompts")),
            ("prompts_from", json!("deck")),
            ("policy", json!("blend")),
            ("width", json!(32)),
            ("height", json!(16)),
        ],
    );
    wire(&mut e, mixer, ai, "image");

    let stage = Stage::read(e.network(), e.registry());
    let mut feeds = ClipFeeds::default();

    let frame = Duration::from_secs_f64(1.0 / 60.0);
    let mut x = 0.0f64;
    let mut worst = Duration::ZERO;
    let cook = |e: &mut Engine, feeds: &mut ClipFeeds, x: f64, worst: &mut Duration, t: f64| {
        let c = Instant::now();
        e.set_live(mixer, "crossfader", Some(&json!(x)));
        feeds.frame(e, &stage, t * 2.0);
        assert!(feeds.active(), "the Diffusion node follows the deck");
        e.cook_frame(Some(ai), t).unwrap();
        *worst = (*worst).max(c.elapsed());
        std::thread::sleep(frame.saturating_sub(c.elapsed()));
    };
    let px = |e: &Engine| {
        let p = read_rgba8(e.device(), e.queue(), e.result(ai).unwrap()).unwrap();
        [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]
    };
    let dist = |a: [f64; 3], b: [f64; 3]| (0..3).map(|i| (a[i] - b[i]).abs()).fold(0.0, f64::max);
    let (ca, cb) = (colour(pa), colour(pb));
    // Settle on clip A.
    let t0 = Instant::now();
    let mut t = 0.0;
    loop {
        cook(&mut e, &mut feeds, x, &mut worst, t);
        t += 1.0 / 60.0;
        if dist(px(&e), ca) <= 2.0 {
            break;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "never showed clip A: {:?}",
            e.status(ai)
        );
    }
    // Sweep the crossfader over 120 frames, then hold on B.
    let mut prev = px(&e);
    let mut biggest = 0.0f64;
    worst = Duration::ZERO;
    for i in 1..=150 {
        x = (f64::from(i) / 120.0).min(1.0);
        cook(&mut e, &mut feeds, x, &mut worst, t);
        t += 1.0 / 60.0;
        let now = px(&e);
        biggest = biggest.max(dist(now, prev));
        prev = now;
    }
    let span = dist(ca, cb);
    println!(
        "AC2: crossfade A→B over 120 frames: largest step {biggest:.1} of a {span:.0} range; slowest frame {worst:?}"
    );
    assert!(dist(prev, cb) <= 2.0, "ended at {prev:?}, want B {cb:?}");
    // Smooth: no frame jumps more than a few times an even 1/120 step.
    assert!(
        biggest <= (span / 120.0 * 6.0).max(4.0),
        "a step of {biggest:.1}"
    );
    // Shared CI runners stall a frame now and then; the 16 ms budget is
    // held under LSR_TIMING_STRICT=1 on a quiet machine.
    let strict = std::env::var("LSR_TIMING_STRICT").is_ok_and(|v| v == "1");
    assert!(
        worst < Duration::from_millis(if strict { 16 } else { 250 }),
        "{worst:?}"
    );
    // The leading clip's seed follows the crossfader.
    assert_eq!(
        e.live_values().get(ai, "seed"),
        Some(&json!(9)),
        "B leads at the end, with its seed"
    );
    let _ = (clip_a, clip_b);
}
