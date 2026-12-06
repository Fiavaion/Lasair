//! GEO wires end to end (design: docs/design/geometry-attributes.md §3.2):
//! caching, copy on write, the in-place hand-over to a sole consumer,
//! simulation state through GEO feedback, IMG operators reading geometry,
//! and steady-state pooling. Test-only operators; skips without a GPU
//! unless `LSR_REQUIRE_GPU` is set.

use std::sync::{Arc, Mutex};

use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::{OpFamily, OperatorSchema, ParamSchema, Registry, SocketSchema, WireType};
use lsr_gpu::engine::{CookCtx, CookMode, Engine, EngineConfig, GeoCtx, GeoOp, GpuOp, OpLibrary};
use lsr_gpu::geo::kernels::{Deformer, Packer, Wrote};
use lsr_gpu::geo::{Attribute, Residency, readback};
use serde_json::json;

fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = lsr_gpu::primary_instance();
    let Ok(adapter) =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
    else {
        let required = std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
        assert!(
            !required,
            "LSR_REQUIRE_GPU is set but there is no GPU adapter"
        );
        eprintln!("skipping: no GPU adapter");
        return None;
    };
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: lsr_gpu::required_limits(&adapter),
        ..Default::default()
    }))
    .ok()
}

fn socket(name: &str, wire: WireType, feedback: bool) -> SocketSchema {
    SocketSchema {
        name: name.into(),
        wire,
        optional: true,
        feedback,
    }
}

fn schema(
    type_id: &str,
    inputs: Vec<SocketSchema>,
    output: WireType,
    params: Vec<ParamSchema>,
    time_dependent: bool,
) -> OperatorSchema {
    let family = if output == WireType::Img {
        OpFamily::Img
    } else {
        OpFamily::Pnt
    };
    OperatorSchema {
        type_id: type_id.into(),
        family,
        label: type_id.into(),
        summary: "test operator".into(),
        version: 1,
        params,
        inputs,
        outputs: vec![socket("out", output, false)],
        capabilities: vec![],
        cook_budget_us: 1000,
        time_dependent,
        sink: false,
        grows: false,
    }
}

/// `count` points at P = (i + value, 0, 0), made on the CPU and uploaded.
struct Gen;
impl GeoOp for Gen {
    fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
        let n = ctx.params.i64("count").max(0) as u32;
        let v = ctx.params.f32("value");
        let p: Vec<[f32; 3]> = (0..n).map(|i| [i as f32 + v, 0.0, 0.0]).collect();
        let p = Attribute::from_vec3("P", &p);
        p.ensure_gpu(ctx.queue, ctx.buffers);
        let header = ctx.cpu_header(n);
        ctx.output.clear();
        ctx.output.set_points(n, Some(header));
        ctx.output.set_point(p);
        // A CPU-only attribute rides along untouched.
        ctx.output
            .set_point(Attribute::from_u32("id", &(0..n).collect::<Vec<_>>()));
        Ok(())
    }
}

/// Shared record of how each offset node wrote, by node name.
type Log = Arc<Mutex<Vec<(String, Wrote)>>>;

/// P.x += amount, through a [`Deformer`].
struct Offset {
    deform: Deformer,
    log: Log,
}
impl GeoOp for Offset {
    fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
        let Some(mut g) = ctx.take_input(0) else {
            ctx.output.clear();
            return Ok(());
        };
        let mut p = Packer::<16>::new();
        p.f32(ctx.params.f32("amount"));
        let wrote = self.deform.apply(ctx, &mut g, "P", None, p.bytes())?;
        let name = ctx.params.str("tag").to_owned();
        self.log.lock().unwrap().push((name, wrote));
        *ctx.output = g;
        Ok(())
    }
}

/// A solver step: `init` on the first frame (or without `prev`), else
/// `prev` with P.x + 1. `prev` is a feedback input.
struct Step {
    deform: Deformer,
}
impl GeoOp for Step {
    fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
        let prev_ok = ctx.input(1).is_some_and(|g| g.points() > 0);
        if !prev_ok {
            *ctx.output = ctx.take_input(0).unwrap_or_default();
            return Ok(());
        }
        let mut g = ctx.take_input(1).expect("checked");
        let mut p = Packer::<16>::new();
        p.f32(1.0);
        self.deform.apply(ctx, &mut g, "P", None, p.bytes())?;
        *ctx.output = g;
        Ok(())
    }
}

/// An IMG operator reading geometry: fills its output with red = points/255.
struct CountImg;
impl GpuOp for CountImg {
    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let n = ctx.geo_inputs.get(0).map_or(0, |g| g.points());
        let view = ctx.output.create_view(&Default::default());
        ctx.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: f64::from(n) / 255.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        Ok(())
    }
}

const ADD_X: &str = "struct Params { amount: f32, pad0: f32, pad1: f32, pad2: f32 };";
const ADD_X_BODY: &str = "return value + vec4f(params.amount, 0.0, 0.0, 0.0);";

fn setup(device: wgpu::Device, queue: wgpu::Queue) -> (Engine, Log) {
    let geo = WireType::Geo;
    let mut reg = Registry::default();
    let count = ParamSchema::int("count", "Count", 4, Some(0), None);
    let value = ParamSchema::float("value", "Value", 0.0, None, None);
    let amount = ParamSchema::float("amount", "Amount", 1.0, None, None);
    let tag = ParamSchema::string("tag", "Tag", "");
    reg.register(schema("pnt.gen", vec![], geo, vec![count, value], false))
        .unwrap();
    for (id, live) in [("pnt.offset", false), ("pnt.offset_live", true)] {
        reg.register(schema(
            id,
            vec![socket("in", geo, false)],
            geo,
            vec![amount.clone(), tag.clone()],
            live,
        ))
        .unwrap();
    }
    reg.register(schema(
        "pnt.step",
        vec![socket("init", geo, false), socket("prev", geo, true)],
        geo,
        vec![],
        false,
    ))
    .unwrap();
    reg.register(schema(
        "img.count",
        vec![socket("geo", geo, false)],
        WireType::Img,
        vec![],
        false,
    ))
    .unwrap();
    let log: Log = Arc::default();
    let mut lib = OpLibrary::default();
    lib.add_geo("pnt.gen", |_| Box::new(Gen));
    for id in ["pnt.offset", "pnt.offset_live"] {
        let log = log.clone();
        lib.add_geo(id, move |d| {
            Box::new(Offset {
                deform: Deformer::new(d, "test-offset", ADD_X, ADD_X_BODY, 16, false),
                log: log.clone(),
            })
        });
    }
    lib.add_geo("pnt.step", |d| {
        Box::new(Step {
            deform: Deformer::new(d, "test-step", ADD_X, ADD_X_BODY, 16, false),
        })
    });
    lib.add("img.count", |_, _| Box::new(CountImg));
    let config = EngineConfig {
        width: 8,
        height: 8,
        format: wgpu::TextureFormat::Rgba8Unorm,
    };
    (Engine::new(device, queue, reg, lib, config), log)
}

fn node(
    e: &mut Engine,
    edits: &mut Vec<Edit>,
    ty: &str,
    params: &[(&str, serde_json::Value)],
) -> NodeId {
    let id = e.alloc_id();
    edits.push(Edit::AddNode {
        node: Node::new(id, ty, format!("n{}", id.0)),
    });
    for (p, v) in params {
        edits.push(Edit::SetParam {
            node: id,
            param: (*p).into(),
            value: Some(Param::constant(v.clone())),
        });
    }
    id
}

fn wire(edits: &mut Vec<Edit>, from: NodeId, to: NodeId, socket: &str) {
    edits.push(Edit::Connect {
        wire: Wire::new(Endpoint::new(from, "out"), Endpoint::new(to, socket)),
    });
}

/// The x of every point of `node`'s geometry.
fn xs(e: &Engine, node: NodeId) -> Vec<f32> {
    let g = e.geometry(node).expect("geometry");
    let p = g.point("P").expect("P");
    let bytes = readback::read_blocking(e.device(), e.queue(), e.buffer_pool(), p).unwrap();
    bytes
        .chunks_exact(16)
        .map(|c| f32::from_le_bytes(c[..4].try_into().unwrap()))
        .collect()
}

fn writes(log: &Log, tag: &str) -> Vec<Wrote> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t == tag)
        .map(|(_, w)| *w)
        .collect()
}

#[test]
fn geo_results_cook_once_and_read_back() {
    let Some((device, queue)) = gpu() else { return };
    let (mut e, log) = setup(device, queue);
    let mut edits = Vec::new();
    let g = node(
        &mut e,
        &mut edits,
        "pnt.gen",
        &[("count", json!(5)), ("value", json!(1.0))],
    );
    let o = node(
        &mut e,
        &mut edits,
        "pnt.offset",
        &[("amount", json!(10.0)), ("tag", json!("o"))],
    );
    wire(&mut edits, g, o, "in");
    e.edit("build", edits).unwrap();
    assert_eq!(e.cook(&[o], 0.0).unwrap(), 2);
    assert_eq!(e.error(o), None);
    let geo = e.geometry(o).unwrap();
    assert_eq!(geo.points(), 5);
    // P was written on the GPU; `id` is still the generator's CPU copy.
    assert_eq!(geo.point("P").unwrap().residency(), Residency::Gpu);
    assert_eq!(geo.point("id").unwrap().residency(), Residency::Cpu);
    assert_eq!(geo.residency(), Some(Residency::Gpu));
    assert_eq!(xs(&e, o), [11.0, 12.0, 13.0, 14.0, 15.0]);
    // Reading back added a CPU copy: P is now on both sides.
    let geo = e.geometry(o).unwrap();
    assert_eq!(geo.point("P").unwrap().residency(), Residency::Both);
    assert_eq!(e.cook(&[o], 0.1).unwrap(), 0, "cached");
    let geo = e.geometry(o).unwrap();
    assert!(
        geo.point("id")
            .unwrap()
            .shares(e.geometry(g).unwrap().point("id").unwrap()),
        "untouched attributes are shared, not copied"
    );
    // The static generator's value cannot be handed over: copy on write.
    assert_eq!(writes(&log, "o"), [Wrote::Copy]);
    assert_eq!(xs(&e, g), [1.0, 2.0, 3.0, 4.0, 5.0], "the source is intact");
}

#[test]
fn a_sole_consumer_writes_in_place_and_a_viewed_source_is_copied() {
    let Some((device, queue)) = gpu() else { return };
    let (mut e, log) = setup(device, queue);
    let mut edits = Vec::new();
    let g = node(&mut e, &mut edits, "pnt.gen", &[("count", json!(3))]);
    let a = node(
        &mut e,
        &mut edits,
        "pnt.offset_live",
        &[("amount", json!(1.0)), ("tag", json!("a"))],
    );
    let b = node(
        &mut e,
        &mut edits,
        "pnt.offset_live",
        &[("amount", json!(100.0)), ("tag", json!("b"))],
    );
    wire(&mut edits, g, a, "in");
    wire(&mut edits, a, b, "in");
    e.edit("build", edits).unwrap();
    for i in 0..5 {
        e.cook(&[b], f64::from(i) / 60.0).unwrap();
        assert_eq!(
            xs(&e, b),
            [101.0, 102.0, 103.0],
            "frame {i}: not accumulating"
        );
    }
    // First frame: nothing is continuous yet... a is time-dependent, so b
    // takes a's value from the first frame on and writes it in place; a
    // copies from the static generator every frame.
    assert!(writes(&log, "a").iter().all(|w| *w == Wrote::Copy));
    assert_eq!(writes(&log, "b"), [Wrote::InPlace; 5]);
    assert!(e.geometry(a).is_none(), "a's value moved to b");
    assert_eq!(xs(&e, g), [0.0, 1.0, 2.0], "the generator is intact");

    // Viewing a as well: b must not take it, and copies instead.
    log.lock().unwrap().clear();
    for i in 5..8 {
        e.cook(&[a, b], f64::from(i) / 60.0).unwrap();
        assert_eq!(xs(&e, a), [1.0, 2.0, 3.0]);
        assert_eq!(xs(&e, b), [101.0, 102.0, 103.0]);
    }
    assert_eq!(writes(&log, "b"), [Wrote::Copy; 3]);
}

#[test]
fn a_second_reader_prevents_the_hand_over() {
    let Some((device, queue)) = gpu() else { return };
    let (mut e, log) = setup(device, queue);
    let mut edits = Vec::new();
    let g = node(&mut e, &mut edits, "pnt.gen", &[("count", json!(2))]);
    let a = node(
        &mut e,
        &mut edits,
        "pnt.offset_live",
        &[("amount", json!(1.0)), ("tag", json!("a"))],
    );
    let b = node(
        &mut e,
        &mut edits,
        "pnt.offset",
        &[("amount", json!(10.0)), ("tag", json!("b"))],
    );
    let c = node(
        &mut e,
        &mut edits,
        "pnt.offset",
        &[("amount", json!(20.0)), ("tag", json!("c"))],
    );
    wire(&mut edits, g, a, "in");
    wire(&mut edits, a, b, "in");
    wire(&mut edits, a, c, "in");
    e.edit("build", edits).unwrap();
    for i in 0..3 {
        e.cook(&[b, c], f64::from(i) / 60.0).unwrap();
    }
    assert_eq!(xs(&e, b), [11.0, 12.0]);
    assert_eq!(xs(&e, c), [21.0, 22.0]);
    assert!(
        writes(&log, "b")
            .iter()
            .chain(&writes(&log, "c"))
            .all(|w| *w == Wrote::Copy)
    );
}

#[test]
fn simulation_state_travels_on_a_feedback_wire() {
    let Some((device, queue)) = gpu() else { return };
    let (mut e, _) = setup(device, queue);
    let mut edits = Vec::new();
    let g = node(
        &mut e,
        &mut edits,
        "pnt.gen",
        &[("count", json!(2)), ("value", json!(5.0))],
    );
    // A solver wired into its own feedback input...
    let s = node(&mut e, &mut edits, "pnt.step", &[]);
    wire(&mut edits, g, s, "init");
    wire(&mut edits, s, s, "prev");
    // ... and one whose loop goes through another node (+0.5 per frame).
    let s2 = node(&mut e, &mut edits, "pnt.step", &[]);
    let o = node(
        &mut e,
        &mut edits,
        "pnt.offset",
        &[("amount", json!(0.5)), ("tag", json!("o"))],
    );
    wire(&mut edits, g, s2, "init");
    wire(&mut edits, s2, o, "in");
    wire(&mut edits, o, s2, "prev");
    e.edit("build", edits).unwrap();
    let created_after = |e: &mut Engine, frames: u32| {
        for i in 0..frames {
            e.cook(&[s, o], f64::from(i) / 60.0).unwrap();
        }
        e.buffer_pool().created()
    };
    created_after(&mut e, 1);
    assert_eq!(xs(&e, s), [5.0, 6.0], "frame 0 passes init");
    assert_eq!(xs(&e, o), [5.5, 6.5]);
    created_after(&mut e, 9);
    assert_eq!(xs(&e, s), [14.0, 15.0], "nine steps of +1");
    assert_eq!(xs(&e, o), [5.0 + 9.0 * 1.5 + 0.5, 6.0 + 9.0 * 1.5 + 0.5]);
    // The loop ping-pongs between pooled generations: no new buffers (the
    // readbacks above made their staging buffers already).
    let warm = e.buffer_pool().created();
    let later = created_after(&mut e, 30);
    assert_eq!(later, warm, "steady state creates no buffers");
}

#[test]
fn img_operators_read_geometry_inputs() {
    let Some((device, queue)) = gpu() else { return };
    let (mut e, _) = setup(device, queue);
    let mut edits = Vec::new();
    let g = node(&mut e, &mut edits, "pnt.gen", &[("count", json!(51))]);
    let img = node(&mut e, &mut edits, "img.count", &[]);
    wire(&mut edits, g, img, "geo");
    e.edit("build", edits).unwrap();
    e.cook(&[img], 0.0).unwrap();
    let px =
        lsr_interop::readback::read_rgba8(e.device(), e.queue(), e.result(img).unwrap()).unwrap();
    assert_eq!(&px[..4], &[51, 0, 0, 255]);
}

#[test]
fn missing_geo_implementations_and_offline_mode() {
    let Some((device, queue)) = gpu() else { return };
    let (mut e, _) = setup(device, queue);
    e.extend(|r, _| {
        r.register(schema("pnt.nothing", vec![], WireType::Geo, vec![], false))
            .unwrap()
    });
    let mut edits = Vec::new();
    let n = node(&mut e, &mut edits, "pnt.nothing", &[]);
    e.edit("build", edits).unwrap();
    e.cook(&[n], 0.0).unwrap();
    assert!(e.error(n).unwrap().contains("no GEO implementation"));

    // Offline, the same chain gives the same values (new buffers are
    // cleared, so nothing depends on the pool's history).
    let run = |mode| {
        let Some((device, queue)) = gpu() else {
            unreachable!()
        };
        let (mut e, _) = setup(device, queue);
        e.set_mode(mode);
        let mut edits = Vec::new();
        let g = node(&mut e, &mut edits, "pnt.gen", &[("count", json!(4))]);
        let s = node(&mut e, &mut edits, "pnt.step", &[]);
        wire(&mut edits, g, s, "init");
        wire(&mut edits, s, s, "prev");
        e.edit("build", edits).unwrap();
        for i in 0..6 {
            e.set_frame(i);
            e.cook(&[s], i as f64 / 60.0).unwrap();
        }
        xs(&e, s)
    };
    let offline = run(CookMode::Offline { fps: 60.0 });
    assert_eq!(offline, [5.0, 6.0, 7.0, 8.0]);
    assert_eq!(run(CookMode::Live), offline);
}

/// A readback dropped while its staging buffers are mapping or mapped (an
/// MSH operator removed mid-readback, as when the assistant replaces the
/// network) must not leave a mapped buffer in the pool: the next readback of
/// the same size reused it and the submit failed validation ("Buffer with
/// 'lsr-geo' label is still mapped"), which panicked the app.
#[test]
fn a_readback_dropped_mid_flight_leaves_no_mapped_buffer_in_the_pool() {
    let Some((device, queue)) = gpu() else { return };
    let pool = lsr_gpu::geo::BufferPool::new(device.clone());
    let attr = |v: f32| {
        let a = Attribute::from_f32("v", &[v; 64]);
        let gpu = Attribute::gpu("v", a.ty(), 64, pool.attr(a.bytes()));
        queue.write_buffer(gpu.gpu_buffer().unwrap(), 0, a.cpu_bytes().unwrap());
        gpu
    };
    // Dropped while still mapping, then once mapped.
    for wait in [false, true] {
        let mut rb = readback::Readback::new();
        let mut encoder = device.create_command_encoder(&Default::default());
        rb.record(&mut encoder, &pool, &attr(1.0));
        queue.submit([encoder.finish()]);
        rb.start();
        if wait {
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        }
        drop(rb);
        pool.end_frame();
        // The next readback of the same size class copies into a pooled
        // staging buffer and submits.
        let bytes = readback::read_blocking(&device, &queue, &pool, &attr(2.0)).unwrap();
        assert_eq!(&bytes[..4], &2.0f32.to_le_bytes());
        pool.end_frame();
    }
}

/// Operators made on worker threads (audit R7, `build.rs`): a GEO node
/// whose operator is not there yet keeps its result and does not cook, and
/// neither does a GEO node fed by a node that waits.
mod background {
    use std::sync::Condvar;
    use std::time::{Duration, Instant};

    use lsr_gpu::engine::{
        GpuToSigCtx, GpuToSigOp, Params, PointFuser, PointStage, Repeat, STAGE_BYTES,
    };
    use lsr_gpu::geo::Geometry;

    use super::*;

    /// Holds factories back until the test opens it.
    #[derive(Clone, Default)]
    struct Gate(Arc<(Mutex<bool>, Condvar)>);

    /// A shut gate holds one of the process's build workers (at least two,
    /// `lsr_gpu::build`) until its test opens it, and the test waits for
    /// its other operators meanwhile: two such tests at once could hold
    /// every worker and each wait for the other. They take turns.
    fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static TURN: Mutex<()> = Mutex::new(());
        TURN.lock().unwrap_or_else(|e| e.into_inner())
    }

    impl Gate {
        fn open(&self) {
            *self.0.0.lock().unwrap() = true;
            self.0.1.notify_all();
        }

        /// Waits until it is open. Gives up after 20 seconds, so an
        /// operator made in the cook fails its test and does not hang it.
        fn pass(&self) {
            let (open, changed) = &*self.0;
            let _ = changed
                .wait_timeout_while(open.lock().unwrap(), Duration::from_secs(20), |open| !*open)
                .unwrap();
        }
    }

    /// Keeps the geometry it first cooked with and outputs it ever after:
    /// a simulation that takes its start from its input once.
    struct Latch(Option<Geometry>);
    impl GeoOp for Latch {
        fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
            let start = self
                .0
                .get_or_insert_with(|| ctx.input(0).cloned().unwrap_or_default());
            *ctx.output = start.clone();
            Ok(())
        }
    }

    /// Three points when its image input is there, none without.
    struct FromImage;
    impl GeoOp for FromImage {
        fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
            let n = if ctx.images[0].is_some() { 3 } else { 0 };
            let header = ctx.cpu_header(n);
            ctx.output.clear();
            ctx.output.set_points(n, Some(header));
            Ok(())
        }
    }

    /// A [`Step`] whose loop makes three passes a frame.
    struct Thrice(Step);
    impl GeoOp for Thrice {
        fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
            self.0.cook(ctx)
        }
        fn repeat(&self, _: &Params<'_>) -> Repeat {
            Repeat::Iterations(3)
        }
    }

    /// An [`Offset`] that is a per-point stage, so the engine may fuse it.
    struct Stage(Offset);
    impl GeoOp for Stage {
        fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
            self.0.cook(ctx)
        }
        fn point_stage(&self, _: &Params<'_>, _: f64) -> Option<PointStage> {
            Some(PointStage {
                kind: "offset",
                uniforms: [0; STAGE_BYTES],
                velocity: false,
            })
        }
    }

    /// Notes the length of every run it is asked to fuse, and fuses none.
    struct NotesRuns(Arc<Mutex<Vec<usize>>>);
    impl PointFuser for NotesRuns {
        fn cook(&mut self, _: &mut GeoCtx<'_>, stages: &[PointStage]) -> bool {
            self.0.lock().unwrap().push(stages.len());
            false
        }
    }

    /// The point count of its geometry input as the channel `n`.
    struct Count;
    impl GpuToSigOp for Count {
        fn cook(&mut self, ctx: &mut GpuToSigCtx<'_>) -> Result<(), String> {
            let n = ctx.geo_inputs.get(0).map_or(0, |g| g.points());
            ctx.output.set_single(&["n"], &[n as f32]);
            Ok(())
        }
    }

    /// The engine of [`setup`] making its operators in the background,
    /// with more: `pnt.gated_gen`, `pnt.gated_offset`, `pnt.gated_thrice`,
    /// `pnt.gated_stage`, `img.gated_count` and `pnt.gated_count` are made
    /// once `gate` is open; `pnt.latch`; `pnt.from_image`; `pnt.stage`;
    /// `pnt.panics`.
    fn engine(gate: &Gate) -> Option<(Engine, Log)> {
        engine_noting(gate, &Arc::default())
    }

    /// [`engine`], whose fuser notes the runs it is offered in `runs`.
    fn engine_noting(gate: &Gate, runs: &Arc<Mutex<Vec<usize>>>) -> Option<(Engine, Log)> {
        let (device, queue) = gpu()?;
        let (mut e, log) = setup(device, queue);
        e.set_background_builds(true);
        let geo = WireType::Geo;
        let offsets = log.clone();
        let runs = runs.clone();
        e.extend(|reg, lib| {
            let amount = ParamSchema::float("amount", "Amount", 1.0, None, None);
            let tag = ParamSchema::string("tag", "Tag", "");
            let offset = |log: &Log, d: &wgpu::Device| Offset {
                deform: Deformer::new(d, "test-offset", ADD_X, ADD_X_BODY, 16, false),
                log: log.clone(),
            };
            for (id, live) in [
                ("pnt.gated_offset", false),
                ("pnt.stage", true),
                ("pnt.gated_stage", true),
            ] {
                reg.register(schema(
                    id,
                    vec![socket("in", geo, false)],
                    geo,
                    vec![amount.clone(), tag.clone()],
                    live,
                ))
                .unwrap();
            }
            reg.register(schema("pnt.panics", vec![], geo, vec![], false))
                .unwrap();
            let (g, log) = (gate.clone(), offsets.clone());
            lib.add_geo("pnt.gated_offset", move |d| {
                g.pass();
                Box::new(offset(&log, d))
            });
            let log = offsets.clone();
            lib.add_geo("pnt.stage", move |d| Box::new(Stage(offset(&log, d))));
            let (g, log) = (gate.clone(), offsets.clone());
            lib.add_geo("pnt.gated_stage", move |d| {
                g.pass();
                Box::new(Stage(offset(&log, d)))
            });
            lib.add_geo("pnt.panics", |_| panic!("no such kernel"));
            lib.set_point_fuser(move |_| Box::new(NotesRuns(runs.clone())));

            let count = ParamSchema::int("count", "Count", 4, Some(0), None);
            let value = ParamSchema::float("value", "Value", 0.0, None, None);
            let params = vec![count, value];
            reg.register(schema("pnt.gated_gen", vec![], geo, params, false))
                .unwrap();
            let one = || vec![socket("in", geo, false)];
            reg.register(schema("pnt.latch", one(), geo, vec![], false))
                .unwrap();
            let image = vec![socket("image", WireType::Img, false)];
            reg.register(schema("pnt.from_image", image, geo, vec![], false))
                .unwrap();
            let step = vec![socket("init", geo, false), socket("prev", geo, true)];
            reg.register(schema("pnt.gated_thrice", step, geo, vec![], false))
                .unwrap();
            reg.register(schema(
                "img.gated_count",
                one(),
                WireType::Img,
                vec![],
                false,
            ))
            .unwrap();
            reg.register(schema(
                "pnt.gated_count",
                one(),
                WireType::Sig,
                vec![],
                false,
            ))
            .unwrap();

            let g = gate.clone();
            lib.add_geo("pnt.gated_gen", move |_| {
                g.pass();
                Box::new(Gen)
            });
            lib.add_geo("pnt.latch", |_| Box::new(Latch(None)));
            lib.add_geo("pnt.from_image", |_| Box::new(FromImage));
            let g = gate.clone();
            lib.add_geo("pnt.gated_thrice", move |d| {
                g.pass();
                let deform = Deformer::new(d, "test-thrice", ADD_X, ADD_X_BODY, 16, false);
                Box::new(Thrice(Step { deform }))
            });
            let g = gate.clone();
            lib.add("img.gated_count", move |_, _| {
                g.pass();
                Box::new(CountImg)
            });
            let g = gate.clone();
            lib.add_gpu_to_sig("pnt.gated_count", move |_| {
                g.pass();
                Box::new(Count)
            });
        });
        Some((e, log))
    }

    /// Cooks `node`, a frame a millisecond, until nothing is being made
    /// and nothing asks to cook again.
    fn settle(e: &mut Engine, node: NodeId) {
        let start = Instant::now();
        loop {
            e.cook(&[node], start.elapsed().as_secs_f64()).unwrap();
            if e.building() == 0 && !e.pending() {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "never settled");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn red(e: &Engine, node: NodeId) -> u8 {
        let tex = e.result(node).expect("an image");
        lsr_interop::readback::read_rgba8(e.device(), e.queue(), tex).unwrap()[0]
    }

    #[test]
    fn a_geometry_node_waits_for_its_operator_and_so_do_the_nodes_it_feeds() {
        let _turn = one_at_a_time();
        let gate = Gate::default();
        let Some((mut e, log)) = engine(&gate) else {
            return;
        };
        let mut edits = Vec::new();
        let g = node(&mut e, &mut edits, "pnt.gated_gen", &[("count", json!(5))]);
        let o = node(
            &mut e,
            &mut edits,
            "pnt.offset",
            &[("amount", json!(10.0)), ("tag", json!("o"))],
        );
        let latch = node(&mut e, &mut edits, "pnt.latch", &[]);
        let img = node(&mut e, &mut edits, "img.count", &[]);
        wire(&mut edits, g, o, "in");
        wire(&mut edits, o, latch, "in");
        wire(&mut edits, latch, img, "geo");
        e.edit("build", edits).unwrap();
        // The other operators are made; the generator's is behind the gate.
        let start = Instant::now();
        while e.building() > 1 {
            assert!(e.finish_builds(Duration::from_millis(1)) || start.elapsed().as_secs() < 10);
        }

        // The cook does not wait for it (the gate is shut).
        for frame in 0..3 {
            e.cook(&[img], f64::from(frame)).unwrap();
            assert!(e.pending());
            for n in [g, o, latch, img] {
                assert_eq!(e.error(n), None);
            }
            assert!(e.geometry(g).is_none());
            assert!(e.geometry(latch).is_none(), "it has not started");
            assert_eq!(red(&e, img), 0, "nothing to draw yet");
        }
        assert!(writes(&log, "o").is_empty(), "it never cooked on nothing");

        gate.open();
        settle(&mut e, img);
        assert_eq!(xs(&e, o), [10.0, 11.0, 12.0, 13.0, 14.0]);
        assert_eq!(e.geometry(latch).unwrap().points(), 5, "the real start");
        assert_eq!(red(&e, img), 5);
        assert_eq!(writes(&log, "o").len(), 1, "cooked once, with its input");
    }

    /// The picture an image node shows while its operator is made is not
    /// the real one: geometry is not made from it.
    #[test]
    fn geometry_waits_for_the_images_it_reads() {
        let _turn = one_at_a_time();
        let gate = Gate::default();
        let Some((mut e, _)) = engine(&gate) else {
            return;
        };
        let mut edits = Vec::new();
        let image = node(&mut e, &mut edits, "img.gated_count", &[]);
        let points = node(&mut e, &mut edits, "pnt.from_image", &[]);
        let latch = node(&mut e, &mut edits, "pnt.latch", &[]);
        wire(&mut edits, image, points, "image");
        wire(&mut edits, points, latch, "in");
        e.edit("build", edits).unwrap();
        for frame in 0..3 {
            e.cook(&[latch], f64::from(frame)).unwrap();
            assert!(e.pending());
            assert!(e.result(image).is_some(), "the image node shows black");
            assert!(e.geometry(points).is_none());
            assert!(e.geometry(latch).is_none());
        }
        gate.open();
        settle(&mut e, latch);
        assert_eq!(e.geometry(latch).unwrap().points(), 3);
    }

    /// A loop whose head has no operator yet makes no pass: nothing says
    /// how many, and its body would cook on nothing.
    #[test]
    fn a_loop_waits_for_its_head() {
        let _turn = one_at_a_time();
        let gate = Gate::default();
        let Some((mut e, log)) = engine(&gate) else {
            return;
        };
        let mut edits = Vec::new();
        let g = node(
            &mut e,
            &mut edits,
            "pnt.gen",
            &[("count", json!(2)), ("value", json!(5.0))],
        );
        let head = node(&mut e, &mut edits, "pnt.gated_thrice", &[]);
        let body = node(
            &mut e,
            &mut edits,
            "pnt.offset",
            &[("amount", json!(0.5)), ("tag", json!("body"))],
        );
        wire(&mut edits, g, head, "init");
        wire(&mut edits, head, body, "in");
        wire(&mut edits, body, head, "prev");
        e.edit("build", edits).unwrap();
        for frame in 0..3 {
            e.cook(&[body], f64::from(frame)).unwrap();
            assert!(e.pending());
            assert_eq!((e.error(head), e.error(body)), (None, None));
            assert!(e.geometry(body).is_none());
        }
        assert!(writes(&log, "body").is_empty());

        gate.open();
        // The first frame with the operator: pass 0 takes `init`, passes 1
        // and 2 step what the body gave back.
        let start = Instant::now();
        while e.building() > 0 {
            assert!(e.finish_builds(Duration::from_millis(1)) || start.elapsed().as_secs() < 10);
        }
        e.cook(&[body], 3.0).unwrap();
        assert_eq!(writes(&log, "body").len(), 3, "three passes");
        assert_eq!(xs(&e, body), [5.0 + 2.0 * 1.5 + 0.5, 6.0 + 2.0 * 1.5 + 0.5]);
        e.cook(&[body], 4.0).unwrap();
        assert_eq!(writes(&log, "body").len(), 6);
    }

    /// A node that reads geometry into channels keeps its channels (none,
    /// the first time) until its operator is made; a check can wait.
    #[test]
    fn a_node_that_reads_geometry_into_channels_waits_for_its_operator() {
        let _turn = one_at_a_time();
        let gate = Gate::default();
        let Some((mut e, _)) = engine(&gate) else {
            return;
        };
        let mut edits = Vec::new();
        let g = node(&mut e, &mut edits, "pnt.gated_gen", &[("count", json!(7))]);
        let count = node(&mut e, &mut edits, "pnt.gated_count", &[]);
        wire(&mut edits, g, count, "in");
        e.edit("build", edits).unwrap();
        assert_eq!(e.building(), 2);
        e.cook(&[count], 0.0).unwrap();
        assert!(e.pending());
        assert_eq!(e.error(count), None);
        assert!(e.channels(count).is_none());
        assert!(
            !e.finish_builds(Duration::from_millis(20)),
            "the gate is shut"
        );

        gate.open();
        assert!(e.finish_builds(Duration::from_secs(10)));
        assert_eq!(e.building(), 0);
        e.cook(&[count], 1.0).unwrap();
        assert!(!e.pending(), "the first cook with them is the real one");
        assert_eq!(e.channels(count).unwrap().value("n"), Some(7.0));

        // A load drops the operators and asks for them again.
        e.load(e.network().clone()).unwrap();
        assert_eq!(e.building(), 2);
        settle(&mut e, count);
        assert_eq!(e.channels(count).unwrap().value("n"), Some(7.0));
    }

    /// A node put into the body of a running simulation: while its
    /// operator is made the state stays where it is (the head of the loop
    /// must not move it out of a tail that does not cook), and the
    /// simulation then goes on from it.
    #[test]
    fn a_running_simulation_keeps_its_state_while_an_operator_is_made() {
        let _turn = one_at_a_time();
        let gate = Gate::default();
        let Some((mut e, _)) = engine(&gate) else {
            return;
        };
        let mut edits = Vec::new();
        let g = node(&mut e, &mut edits, "pnt.gen", &[("count", json!(2))]);
        let head = node(&mut e, &mut edits, "pnt.step", &[]);
        let a = node(&mut e, &mut edits, "pnt.offset", &[("amount", json!(0.5))]);
        let tail = node(&mut e, &mut edits, "pnt.offset", &[("amount", json!(0.25))]);
        wire(&mut edits, g, head, "init");
        wire(&mut edits, head, a, "in");
        wire(&mut edits, a, tail, "in");
        wire(&mut edits, tail, head, "prev");
        e.edit("build", edits).unwrap();
        assert!(e.finish_builds(Duration::from_secs(10)));
        // Each frame the head adds 1 to what the tail gave back.
        for frame in 0..4 {
            e.cook(&[tail], f64::from(frame)).unwrap();
        }
        assert_eq!(xs(&e, tail), [6.0, 7.0]);

        // A node between `a` and the tail, its operator behind the gate.
        let mut edits = Vec::new();
        let params = [("amount", json!(100.0))];
        let new = node(&mut e, &mut edits, "pnt.gated_offset", &params);
        edits.push(Edit::Disconnect {
            wire: Wire::new(Endpoint::new(a, "out"), Endpoint::new(tail, "in")),
        });
        wire(&mut edits, a, new, "in");
        wire(&mut edits, new, tail, "in");
        e.edit("insert", edits).unwrap();
        for frame in 4..7 {
            e.cook(&[tail], f64::from(frame)).unwrap();
            assert!(e.pending());
            assert_eq!(xs(&e, tail), [6.0, 7.0], "the state is kept");
        }

        gate.open();
        assert!(e.finish_builds(Duration::from_secs(10)));
        e.cook(&[tail], 7.0).unwrap();
        // From 6: + 1 (head) + 0.5 + 100 + 0.25. Started again from
        // `init` it would be 100.75.
        assert_eq!(xs(&e, tail), [107.75, 108.75], "it goes on from there");
    }

    /// A run of per-point stages is fused whole or not at all: not the
    /// part of it before a node whose operator is being made, which would
    /// build a pipeline used for a frame or two.
    #[test]
    fn a_run_is_not_fused_short_of_a_node_whose_operator_is_made() {
        let _turn = one_at_a_time();
        let gate = Gate::default();
        let runs = Arc::default();
        let Some((mut e, _)) = engine_noting(&gate, &runs) else {
            return;
        };
        let mut edits = Vec::new();
        let g = node(&mut e, &mut edits, "pnt.gen", &[]);
        let s1 = node(&mut e, &mut edits, "pnt.stage", &[]);
        let s2 = node(&mut e, &mut edits, "pnt.stage", &[]);
        let s3 = node(&mut e, &mut edits, "pnt.gated_stage", &[]);
        wire(&mut edits, g, s1, "in");
        wire(&mut edits, s1, s2, "in");
        wire(&mut edits, s2, s3, "in");
        e.edit("build", edits).unwrap();
        let start = Instant::now();
        while e.building() > 1 {
            assert!(e.finish_builds(Duration::from_millis(1)) || start.elapsed().as_secs() < 10);
        }
        for frame in 0..3 {
            e.cook(&[s3], f64::from(frame)).unwrap();
            assert!(e.pending());
            assert_eq!(xs(&e, s2), [2.0, 3.0, 4.0, 5.0], "the two made cook");
        }
        assert_eq!(*runs.lock().unwrap(), [0usize; 0], "no run of two");

        gate.open();
        assert!(e.finish_builds(Duration::from_secs(10)));
        e.cook(&[s3], 3.0).unwrap();
        assert_eq!(*runs.lock().unwrap(), [3], "the whole run");
        assert_eq!(xs(&e, s3), [3.0, 4.0, 5.0, 6.0]);
    }

    /// What holds for image operators holds for these: a panic while one
    /// is made is its node's error, a node removed meanwhile gets no
    /// operator, and the node that returns with its ID gets its own.
    #[test]
    fn a_geometry_operator_that_panics_or_whose_node_goes_is_dealt_with() {
        let _turn = one_at_a_time();
        let gate = Gate::default();
        let Some((mut e, _)) = engine(&gate) else {
            return;
        };
        let mut edits = Vec::new();
        let bad = node(&mut e, &mut edits, "pnt.panics", &[]);
        e.edit("build", edits).unwrap();
        let start = Instant::now();
        while e.error(bad).is_none() {
            e.cook(&[bad], start.elapsed().as_secs_f64()).unwrap();
            assert!(start.elapsed() < Duration::from_secs(10), "never known");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(e.error(bad).unwrap().contains("no such kernel"));
        assert!(!e.pending(), "not tried again every frame");

        let mut edits = Vec::new();
        let g = node(&mut e, &mut edits, "pnt.gated_gen", &[]);
        e.edit("add", edits).unwrap();
        e.cook(&[g], 0.0).unwrap();
        assert!(e.pending());
        e.edit("remove", [Edit::RemoveNode { id: g }]).unwrap();
        assert_eq!(e.building(), 0);
        e.cook(&[], 1.0).unwrap();
        assert!(!e.pending());
        e.undo().unwrap();
        assert_eq!(e.building(), 1, "asked for again");
        gate.open();
        settle(&mut e, g);
        assert_eq!(e.geometry(g).unwrap().points(), 4);
    }
}
