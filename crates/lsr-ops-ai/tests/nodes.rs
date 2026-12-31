//! AI operators in the engine, against the reference host running in this
//! process: results come back and are governed, the render thread never
//! waits, offline renders wait one frame behind, Control Prep draws edges.

use std::net::TcpListener;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use lsr_ai::refhost::{RefHostOptions, serve};
use lsr_ai::supervisor::{HostKind, HostSpec, Supervisor};
use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::Registry;
use lsr_gpu::engine::{CookMode, Engine, EngineConfig, OpLibrary};
use lsr_interop::readback::read_rgba8;
use serde_json::{Value, json};

const W: u32 = 32;
const H: u32 = 16;

/// A supervisor whose `local` host is a reference host in this process.
fn supervisor() -> &'static Supervisor {
    static SUP: OnceLock<&'static Supervisor> = OnceLock::new();
    SUP.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || serve(listener, RefHostOptions::default()));
        let sup: &'static Supervisor = Box::leak(Box::new(Supervisor::new()));
        sup.set(HostSpec {
            name: "local".into(),
            kind: HostKind::Remote { addr, token: None },
        });
        sup
    })
}

fn engine() -> Option<Engine> {
    engine_with(supervisor())
}

fn engine_with(sup: &'static Supervisor) -> Option<Engine> {
    let instance = lsr_gpu::primary_instance();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
    let mut reg = Registry::default();
    lsr_ops_img::register(&mut reg);
    lsr_ops_ai::register(&mut reg);
    let mut lib = OpLibrary::default();
    lsr_ops_img::library(&mut lib);
    lsr_ops_ai::library_with(&mut lib, sup);
    let config = EngineConfig {
        width: W,
        height: H,
        format: wgpu::TextureFormat::Rgba8Unorm,
    };
    Some(Engine::new(device, queue, reg, lib, config))
}

macro_rules! engine_or_skip {
    () => {
        engine_or_skip!(engine())
    };
    ($engine:expr) => {
        match $engine {
            Some(e) => e,
            None => {
                let required =
                    std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
                assert!(
                    !required,
                    "LSR_REQUIRE_GPU is set but there is no GPU adapter"
                );
                eprintln!("skipping: no GPU adapter");
                return;
            }
        }
    };
}

fn add(e: &mut Engine, ty: &str, params: &[(&str, Value)]) -> NodeId {
    let id = e.alloc_id();
    let name = e.network().unique_name(ty.split('.').nth(1).unwrap());
    let mut edits = vec![Edit::AddNode {
        node: Node::new(id, ty, name),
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

fn wire(e: &mut Engine, from: NodeId, to: NodeId, input: &str) {
    e.edit(
        "wire",
        [Edit::Connect {
            wire: Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, input)),
        }],
    )
    .unwrap();
}

fn pixel(e: &Engine, node: NodeId) -> [u8; 4] {
    let px = read_rgba8(e.device(), e.queue(), e.result(node).expect("result")).unwrap();
    px[..4].try_into().unwrap()
}

#[track_caller]
fn near(got: [u8; 4], want: [u8; 4]) {
    assert!(
        got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2),
        "got {got:?}, want {want:?}"
    );
}

fn inverting(e: &mut Engine, policy: &str) -> NodeId {
    let src = add(
        e,
        "img.constant",
        &[("colour", json!([0.2, 0.4, 0.6, 1.0]))],
    );
    let ai = add(
        e,
        "ai.model",
        &[
            ("model", json!("builtin.invert")),
            ("policy", json!(policy)),
            ("width", json!(W)),
            ("height", json!(H)),
            ("effect", json!(0.0)),
        ],
    );
    wire(e, src, ai, "image");
    ai
}

/// Before the first result the input shows through; then the inverse
/// arrives, and no cook waited for the host.
#[test]
fn results_arrive_without_the_cook_waiting() {
    let mut e = engine_or_skip!();
    let ai = inverting(&mut e, "hold");
    let input = [51, 102, 153, 255];
    e.cook(&[ai], 0.0).unwrap();
    assert_eq!(e.error(ai), None);
    near(pixel(&e, ai), input);
    let t0 = Instant::now();
    let mut worst = Duration::ZERO;
    let mut frame = 1;
    loop {
        let c = Instant::now();
        e.cook(&[ai], frame as f64 / 60.0).unwrap();
        worst = worst.max(c.elapsed());
        frame += 1;
        let px = pixel(&e, ai);
        if px[0] > 150 {
            near(px, [204, 153, 102, 255]);
            break;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "no result: {:?}",
            e.status(ai)
        );
        std::thread::sleep(Duration::from_millis(16));
    }
    assert!(worst < Duration::from_millis(250), "a cook took {worst:?}");
    // The status line names the host and the rate.
    std::thread::sleep(Duration::from_millis(600));
    e.cook(&[ai], frame as f64 / 60.0).unwrap();
    let status = e.status(ai).unwrap_or_default().to_owned();
    assert!(status.starts_with("local · "), "{status}");
}

/// Offline, frame `i` shows the result for frame `i - 1`, waited for.
#[test]
fn offline_frames_wait_for_their_results() {
    let mut e = engine_or_skip!();
    e.set_mode(CookMode::Offline { fps: 30.0 });
    let ai = inverting(&mut e, "blend");
    e.cook(&[ai], 0.0).unwrap();
    near(pixel(&e, ai), [51, 102, 153, 255]);
    for i in 1..4 {
        e.cook(&[ai], f64::from(i) / 30.0).unwrap();
        assert_eq!(e.error(ai), None);
        near(pixel(&e, ai), [204, 153, 102, 255]);
    }
}

/// A route nobody can serve reports why instead of failing.
#[test]
fn an_unserved_route_says_why() {
    let mut e = engine_or_skip!();
    let ai = inverting(&mut e, "hold");
    e.edit(
        "route",
        [Edit::SetParam {
            node: ai,
            param: "route".into(),
            value: Some(Param::constant(json!("lan:nowhere"))),
        }],
    )
    .unwrap();
    let t0 = Instant::now();
    loop {
        e.cook(&[ai], t0.elapsed().as_secs_f64()).unwrap();
        assert_eq!(e.error(ai), None);
        if let Some(s) = e.status(ai)
            && s.contains("lan:nowhere: not configured")
        {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", e.status(ai));
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Offline with no AI host at all, the node error comes at once and says
/// what to do, instead of each frame waiting out the 30 s give-up.
#[test]
fn offline_with_no_host_errors_fast() {
    static EMPTY: OnceLock<&'static Supervisor> = OnceLock::new();
    let sup = *EMPTY.get_or_init(|| Box::leak(Box::new(Supervisor::new())));
    let mut e = engine_or_skip!(engine_with(sup));
    e.set_mode(CookMode::Offline { fps: 30.0 });
    let ai = inverting(&mut e, "blend");
    e.cook(&[ai], 0.0).unwrap();
    let bound = if std::env::var("LSR_TIMING_STRICT").is_ok_and(|v| v == "1") {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(2)
    };
    for i in 1..4 {
        let t0 = Instant::now();
        e.cook(&[ai], f64::from(i) / 30.0).unwrap();
        let took = t0.elapsed();
        let err = e.error(ai).expect("a node error").to_owned();
        println!("frame {i}: {took:?}: {err}");
        assert!(took < bound, "frame {i} took {took:?}");
        assert!(err.contains("no AI host can run this node"), "{err}");
        assert!(err.contains("local: not configured"), "{err}");
        assert!(err.contains("Start or configure an AI host"), "{err}");
    }
}

/// A node without a model asks no host for one: it says what to do.
#[test]
fn a_node_without_a_model_says_so() {
    let mut e = engine_or_skip!();
    let onnx = add(&mut e, "ai.onnx", &[]);
    e.cook(&[onnx], 0.0).unwrap();
    assert_eq!(e.error(onnx), None);
    assert!(e.status(onnx).unwrap().starts_with("choose a model"));
    e.set_mode(CookMode::Offline { fps: 30.0 });
    e.cook(&[onnx], 0.1).unwrap();
    assert!(e.error(onnx).unwrap().contains("Model is empty"));
}

/// Its model cleared, a node shows its input again; set again, the first
/// new result shows, however many came before.
#[test]
fn a_model_cleared_and_set_again_starts_afresh() {
    static SLOW: OnceLock<&'static Supervisor> = OnceLock::new();
    let sup = *SLOW.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let opts = RefHostOptions {
            delay: Duration::from_millis(50),
            ..Default::default()
        };
        std::thread::spawn(move || serve(listener, opts));
        let sup: &'static Supervisor = Box::leak(Box::new(Supervisor::new()));
        sup.set(HostSpec {
            name: "local".into(),
            kind: HostKind::Remote { addr, token: None },
        });
        sup
    });
    let mut e = engine_or_skip!(engine_with(sup));
    let ai = inverting(&mut e, "hold");
    let model = |e: &mut Engine, name: &str| {
        let edit = Edit::SetParam {
            node: ai,
            param: "model".into(),
            value: Some(Param::constant(json!(name))),
        };
        e.edit("model", [edit]).unwrap();
    };
    let mut frame = 0;
    let mut cook = |e: &mut Engine| {
        frame += 1;
        e.cook(&[ai], f64::from(frame) / 60.0).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        pixel(e, ai)[0]
    };
    let mut until_inverted = |e: &mut Engine| {
        let t0 = Instant::now();
        while cook(e) < 150 {
            assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", e.status(ai));
        }
        t0.elapsed()
    };
    until_inverted(&mut e);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        until_inverted(&mut e);
    }
    model(&mut e, "");
    e.cook(&[ai], 90.0).unwrap();
    near(pixel(&e, ai), [51, 102, 153, 255]);
    model(&mut e, "builtin.invert");
    let took = until_inverted(&mut e);
    assert!(took < Duration::from_millis(1500), "{took:?}");
}

#[test]
fn control_prep_finds_edges_and_thresholds() {
    let mut e = engine_or_skip!();
    let flat = add(
        &mut e,
        "img.constant",
        &[("colour", json!([1.0, 1.0, 1.0, 1.0]))],
    );
    let canny = add(&mut e, "ai.control_prep", &[]);
    wire(&mut e, flat, canny, "image");
    e.cook(&[canny], 0.0).unwrap();
    near(pixel(&e, canny), [0, 0, 0, 255]);
    let thr = add(
        &mut e,
        "ai.control_prep",
        &[("mode", json!("threshold")), ("high", json!(0.5))],
    );
    wire(&mut e, flat, thr, "image");
    e.cook(&[thr], 0.0).unwrap();
    near(pixel(&e, thr), [255, 255, 255, 255]);
    // A vertical edge: half black, half white.
    let ramp = add(&mut e, "img.ramp", &[("type", json!("horizontal"))]);
    let step = add(&mut e, "ai.control_prep", &[("mode", json!("soft_edge"))]);
    wire(&mut e, ramp, step, "image");
    e.cook(&[step], 0.0).unwrap();
    assert_eq!(e.error(step), None);
}

/// Cooks live until `done` holds for the node's error or status.
fn cook_until(e: &mut Engine, node: NodeId, done: impl Fn(Option<&str>, Option<&str>) -> bool) {
    let t0 = Instant::now();
    loop {
        let c = Instant::now();
        e.cook(&[node], t0.elapsed().as_secs_f64()).unwrap();
        assert!(c.elapsed() < Duration::from_millis(250), "a cook waited");
        if done(e.error(node), e.status(node)) {
            return;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "error {:?}, status {:?}",
            e.error(node),
            e.status(node)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A project naming a pickle-format checkpoint is refused before anything
/// goes to a host, live and offline; a safetensors-only folder or an
/// `.onnx` file is used and shown as outside the catalogue.
#[test]
fn a_pickle_model_path_is_refused_before_any_host_sees_it() {
    let dir = std::env::temp_dir().join(format!("lsr-pickle-node-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sd/unet")).unwrap();
    let ckpt = dir.join("model.ckpt");
    std::fs::write(&ckpt, b"not really a pickle").unwrap();
    std::fs::write(dir.join("sd/unet/diffusion_pytorch_model.bin"), b"x").unwrap();
    let onnx = dir.join("tiny.onnx");
    std::fs::write(&onnx, b"x").unwrap();

    let mut e = engine_or_skip!();
    // The engine's first cook sets up the GPU, which can be slow on a shared
    // machine: a node without a model takes it, so only the checks are timed.
    let idle = add(&mut e, "ai.diffusion", &[("model", json!(""))]);
    e.cook(&[idle], 0.0).unwrap();
    let ckpt_s = ckpt.to_string_lossy().into_owned();
    let ai = add(&mut e, "ai.diffusion", &[("model", json!(ckpt_s))]);
    cook_until(&mut e, ai, |err, _| {
        err.is_some_and(|m| m.contains("model.ckpt") && m.contains("pickle-format"))
    });
    // A folder whose weights are pickle only.
    let sd = dir.join("sd").to_string_lossy().into_owned();
    e.edit(
        "model",
        [Edit::SetParam {
            node: ai,
            param: "model".into(),
            value: Some(Param::constant(json!(sd))),
        }],
    )
    .unwrap();
    cook_until(&mut e, ai, |err, _| {
        err.is_some_and(|m| m.contains("diffusion_pytorch_model.bin") && m.contains("safetensors"))
    });
    // Offline the check runs in the cook and the error comes at once.
    let mut off = engine_or_skip!();
    off.set_mode(CookMode::Offline { fps: 30.0 });
    let ai = add(&mut off, "ai.diffusion", &[("model", json!(ckpt_s))]);
    let _ = off.cook(&[ai], 0.0);
    let err = off.error(ai).expect("a node error").to_owned();
    assert!(
        err.contains("model.ckpt") && err.contains("convert it to .safetensors"),
        "{err}"
    );

    // An .onnx file is allowed; its status says it is outside the catalogue.
    let onnx_s = onnx.to_string_lossy().into_owned();
    let ai = add(
        &mut e,
        "ai.model",
        &[("adapter", json!("onnx")), ("model", json!(onnx_s))],
    );
    cook_until(&mut e, ai, |err, status| {
        err.is_none()
            && status.is_some_and(|s| s.contains("outside the catalogue, no licence record"))
    });
    let _ = std::fs::remove_dir_all(&dir);
}
