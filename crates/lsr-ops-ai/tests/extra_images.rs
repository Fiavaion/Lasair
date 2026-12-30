//! Diffusion's `control` and `style` images through the engine, over shared
//! memory and on the socket. The reference host's `builtin.extras` answers
//! with rows of the input, the control and the style image in turn, and the
//! three pictures change together every frame, so a result made of two
//! frames would show. Steady frames allocate no more than the draws and
//! copies they add.
//!
//! The shared-memory host is this test binary run again (as in `pt9.rs`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use lsr_ai::client::HostCommand;
use lsr_ai::refhost::{RefHostOptions, serve, watch_parent};
use lsr_ai::supervisor::{HostKind, HostSpec, Supervisor};
use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::Registry;
use lsr_gpu::engine::{CookMode, Engine, EngineConfig, OpLibrary};
use lsr_gpu::fullscreen::FullscreenPass;
use lsr_interop::readback::read_rgba8;
use serde_json::{Value, json};

struct Counting;
thread_local! {
    /// Per thread: the link's and the host's threads do not count.
    static ALLOCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn allocs() -> usize {
    ALLOCS.with(std::cell::Cell::get)
}

fn count() {
    let _ = ALLOCS.try_with(|n| n.set(n.get() + 1));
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

const HOST: &str = "LSR_EXTRA_IMAGES_HOST";
const W: u32 = 32;
const H: u32 = 18;

fn main() {
    if std::env::var_os(HOST).is_some() {
        host();
        return;
    }
    if engine(HostKind::Remote {
        addr: "127.0.0.1:1".into(),
        token: None,
    })
    .is_none()
    {
        let required = std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
        assert!(
            !required,
            "LSR_REQUIRE_GPU is set but there is no GPU adapter"
        );
        eprintln!("extra_images: skipped, no GPU adapter");
        return;
    }
    let shm = || HostKind::Local(this_binary());
    let inline = || remote(RefHostOptions::default());
    offline_frames_send_their_own_images(shm());
    println!("test offline, shared memory ... ok");
    offline_frames_send_their_own_images(inline());
    println!("test offline, socket ... ok");
    live_results_never_mix_frames(shm());
    println!("test live, shared memory ... ok");
    live_results_never_mix_frames(inline());
    println!("test live, socket ... ok");
    the_status_says_what_is_missing();
    println!("test status ... ok");
    steady_frames_allocate_only_for_their_draws();
    println!("test allocations ... ok");
}

/// The reference host, as `lsr-ai-refhost` would run it.
fn host() {
    let mut args = std::env::args();
    while let Some(a) = args.next() {
        if a == "--parent-pid" {
            watch_parent(args.next().unwrap().parse().unwrap());
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    println!(
        "lsr-ai-host listening on {}",
        listener.local_addr().unwrap()
    );
    serve(listener, RefHostOptions::default());
}

fn this_binary() -> HostCommand {
    HostCommand {
        program: std::env::current_exe().unwrap().into(),
        args: vec![],
        env: vec![(HOST.into(), "1".into())],
    }
}

fn remote(opts: RefHostOptions) -> HostKind {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    std::thread::spawn(move || serve(listener, opts));
    HostKind::Remote { addr, token: None }
}

fn engine(kind: HostKind) -> Option<Engine> {
    let sup: &'static Supervisor = Box::leak(Box::new(Supervisor::new()));
    sup.set(HostSpec {
        name: "local".into(),
        kind,
    });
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

fn set(node: NodeId, param: &str, value: Value) -> Edit {
    Edit::SetParam {
        node,
        param: param.into(),
        value: Some(Param::constant(value)),
    }
}

/// A Diffusion node running `builtin.extras` and the three constants wired
/// into its `image`, `control` and `style`.
struct Patch {
    e: Engine,
    ai: NodeId,
    sources: [NodeId; 3],
}

const INPUTS: [&str; 3] = ["image", "control", "style"];

fn wire(from: NodeId, to: NodeId, input: &str) -> Wire {
    Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, input))
}

fn patch(kind: HostKind) -> Patch {
    let mut e = engine(kind).unwrap();
    let ai = e.alloc_id();
    let sources = [0; 3].map(|_| e.alloc_id());
    let mut edits = vec![Edit::AddNode {
        node: Node::new(ai, "ai.diffusion", "ai"),
    }];
    for (id, input) in sources.into_iter().zip(INPUTS) {
        edits.push(Edit::AddNode {
            node: Node::new(id, "img.constant", format!("{input}_source")),
        });
        edits.push(Edit::Connect {
            wire: wire(id, ai, input),
        });
    }
    for (param, value) in [
        ("model", json!("builtin.extras")),
        ("controlnet", json!("test-control")),
        ("style_model", json!("test-style")),
        ("policy", json!("hold")),
        ("effect", json!(0.0)),
        ("width", json!(W)),
        ("height", json!(H)),
    ] {
        edits.push(set(ai, param, value));
    }
    e.edit("patch", edits).unwrap();
    Patch { e, ai, sources }
}

impl Patch {
    /// Paints frame `n` on all three sources: its number in red, which
    /// source in green.
    fn paint(&mut self, n: u32) {
        let edits: Vec<Edit> = (0..3u32)
            .zip(self.sources)
            .map(|(i, id)| {
                let [r, g] = [level(n), 40 * (i + 1)].map(|v| f64::from(v) / 255.0);
                set(id, "colour", json!([r, g, 0.0, 1.0]))
            })
            .collect();
        self.e.edit("paint", edits).unwrap();
    }

    /// Unwires input `i` of [`INPUTS`].
    fn cut(&mut self, i: usize) {
        let wire = wire(self.sources[i], self.ai, INPUTS[i]);
        self.e.edit("cut", [Edit::Disconnect { wire }]).unwrap();
    }

    fn cook(&mut self, n: u32) {
        self.e.cook(&[self.ai], f64::from(n) / 60.0).unwrap();
        assert_eq!(self.e.error(self.ai), None);
    }

    /// Red and green of the first three rows.
    fn rows(&self) -> [[u8; 2]; 3] {
        let out = self.e.result(self.ai).unwrap();
        let px = read_rgba8(self.e.device(), self.e.queue(), out).unwrap();
        [0, 1, 2].map(|y| {
            let at = y * W as usize * 4;
            [px[at], px[at + 1]]
        })
    }

    /// Cooks live until the status holds `want`.
    fn cook_until_status(&mut self, want: &str) {
        let t0 = Instant::now();
        while !self.e.status(self.ai).is_some_and(|s| s.contains(want)) {
            self.cook(0);
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "no {want:?} in {:?}",
                self.e.status(self.ai)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The red of frame `n`, far enough from its neighbours'.
fn level(n: u32) -> u32 {
    10 + n % 24 * 10
}

fn near(a: u8, b: u32) -> bool {
    u32::from(a).abs_diff(b) <= 1
}

/// Offline, frame `n` shows the result for frame `n - 1`'s three images.
fn offline_frames_send_their_own_images(kind: HostKind) {
    let mut p = patch(kind);
    p.e.set_mode(CookMode::Offline { fps: 60.0 });
    for n in 0..12 {
        p.paint(n);
        p.cook(n);
        if n == 0 {
            continue;
        }
        for (i, [r, g]) in (0..).zip(p.rows()) {
            assert!(
                near(r, level(n - 1)) && near(g, 40 * (i + 1)),
                "frame {n}, row {i}: red {r}, green {g}"
            );
        }
    }
}

/// Live, frames may be skipped, but each result's three images are of one
/// frame, and no cook waits.
fn live_results_never_mix_frames(kind: HostKind) {
    let mut p = patch(kind);
    let t0 = Instant::now();
    let mut results = std::collections::BTreeSet::new();
    let mut n = 0;
    while results.len() < 15 {
        p.paint(n);
        let cook = Instant::now();
        p.cook(n);
        assert!(
            cook.elapsed() < Duration::from_millis(250),
            "a cook took {:?}",
            cook.elapsed()
        );
        let rows = p.rows();
        // Before the first result the input shows through.
        if near(rows[1][1], 80) {
            assert!(near(rows[0][1], 40) && near(rows[2][1], 120), "{rows:?}");
            assert!(
                rows.iter().all(|r| r[0] == rows[0][0]),
                "images of different frames: {rows:?}"
            );
            results.insert(rows[0][0]);
        }
        n += 1;
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "{} results: {:?}",
            results.len(),
            p.e.status(p.ai)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn the_status_says_what_is_missing() {
    // An older host still answers, without the two images.
    let mut p = patch(remote(RefHostOptions {
        no_aux_inline: true,
        ..Default::default()
    }));
    p.paint(3);
    p.cook_until_status("needs a newer AI Host to take control and style pictures");
    assert!(p.e.status(p.ai).unwrap().starts_with("local · "));
    assert_eq!(p.rows()[1..], [[0, 0]; 2]);

    // A render stops: a file must not quietly lack them.
    let mut p = patch(remote(RefHostOptions {
        no_aux_inline: true,
        ..Default::default()
    }));
    p.e.set_mode(CookMode::Offline { fps: 60.0 });
    p.paint(3);
    let error = (0..100).find_map(|n| {
        p.e.cook(&[p.ai], f64::from(n) / 60.0).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        p.e.error(p.ai).map(str::to_owned)
    });
    assert!(
        error
            .as_deref()
            .is_some_and(|e| e.contains("too old to take")),
        "{error:?}"
    );

    let mut p = patch(remote(RefHostOptions::default()));
    p.paint(3);
    p.cook_until_status(" AI fps");
    assert!(!p.e.status(p.ai).unwrap().contains("note:"));
    let ai = p.ai;
    for (model, wired, unwired) in [
        (
            "controlnet",
            "control is wired, but ControlNet names no model",
            "ControlNet is set, but no picture comes into control",
        ),
        (
            "style_model",
            "style is wired, but Style Model names no model",
            "Style Model is set, but no picture comes into style",
        ),
    ] {
        p.e.edit("clear", [set(ai, model, json!(""))]).unwrap();
        p.cook_until_status(wired);
        p.e.edit("set", [set(ai, model, json!("test"))]).unwrap();
        p.cut(if model == "controlnet" { 1 } else { 2 });
        p.cook_until_status(unwired);
    }
}

/// Allocations of this thread per cooked frame.
fn per_frame(p: &mut Patch) -> f64 {
    const FRAMES: u32 = 120;
    // Warm up: a result, and every buffer at its size.
    p.paint(1);
    p.cook_until_status(" AI fps");
    for n in 0..60 {
        p.cook(n);
        std::thread::sleep(Duration::from_millis(3));
    }
    let mut total = 0;
    for n in 0..FRAMES {
        let before = allocs();
        p.cook(n);
        total += allocs() - before;
        std::thread::sleep(Duration::from_millis(3));
    }
    f64::from(total as u32) / f64::from(FRAMES)
}

/// The engine and wgpu allocate for every pass and copy they record, so a
/// frame with both images is held against one without them plus what its two
/// more passes and three copies cost by themselves.
fn steady_frames_allocate_only_for_their_draws() {
    let mut with = patch(remote(RefHostOptions::default()));
    let both = per_frame(&mut with);
    let mut without = patch(remote(RefHostOptions::default()));
    without.cut(1);
    without.cut(2);
    let alone = per_frame(&mut without);

    let (device, queue) = (without.e.device(), without.e.queue());
    let texture = |usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: W,
                height: H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage,
            view_formats: &[],
        })
    };
    let input = texture(wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST);
    let send = texture(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC);
    let stack = texture(wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 256 * u64::from(H),
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let pass = FullscreenPass::new(
        device,
        "test",
        wgpu::TextureFormat::Rgba8Unorm,
        1,
        "",
        "return textureSample(in0, samp, uv);",
    );
    let submit = |extra: bool| {
        let before = allocs();
        let mut encoder = device.create_command_encoder(&Default::default());
        for _ in 0..if extra { 3 } else { 1 } {
            pass.draw(device, queue, &mut encoder, &[&input], &[], &send);
            if extra {
                encoder.copy_texture_to_texture(
                    send.as_image_copy(),
                    stack.as_image_copy(),
                    send.size(),
                );
            }
        }
        let copied = if extra { &stack } else { &send };
        encoder.copy_texture_to_buffer(
            copied.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: None,
                },
            },
            copied.size(),
        );
        queue.submit([encoder.finish()]);
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        allocs() - before
    };
    let mean = |extra| {
        for _ in 0..20 {
            submit(extra);
        }
        (0..50).map(|_| submit(extra)).sum::<usize>() as f64 / 50.0
    };
    let draws = mean(true) - mean(false);
    println!(
        "allocations per frame: {both:.1} with both images, {alone:.1} without; \
         two passes and three copies alone: {draws:.1}"
    );
    assert!(
        both <= alone + draws + 2.0,
        "{both:.1} with both images, {alone:.1} without, {draws:.1} for the draws"
    );
}
