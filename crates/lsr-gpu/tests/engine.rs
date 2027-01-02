//! Engine end to end on whatever GPU is available (lavapipe locally, WARP on
//! Windows CI, Metal on macOS CI), with test-only operators.

use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_core::registry::{
    OpFamily, OperatorSchema, ParamKind, ParamSchema, Registry, SocketSchema, WireType,
};
use lsr_gpu::engine::{CookCtx, Engine, EngineConfig, GpuOp, OpLibrary};
use lsr_gpu::fullscreen::FullscreenPass;
use lsr_interop::readback::read_rgba8;
use serde_json::json;

fn no_gpu() {
    let required = std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0");
    assert!(
        !required,
        "LSR_REQUIRE_GPU is set but there is no GPU adapter"
    );
    eprintln!("skipping: no GPU adapter");
}

fn socket(name: &str, feedback: bool) -> SocketSchema {
    SocketSchema {
        name: name.into(),
        wire: WireType::Img,
        optional: true,
        feedback,
    }
}

fn schema(
    type_id: &str,
    inputs: Vec<SocketSchema>,
    params: Vec<ParamSchema>,
    time_dependent: bool,
) -> OperatorSchema {
    OperatorSchema {
        type_id: type_id.into(),
        family: OpFamily::Img,
        label: type_id.into(),
        summary: "test operator".into(),
        version: 1,
        params,
        inputs,
        outputs: vec![socket("out", false)],
        capabilities: vec![],
        cook_budget_us: 1000,
        time_dependent,
        sink: false,
        grows: false,
    }
}

/// Fills the output with `colour`.
struct Fill(FullscreenPass);
impl GpuOp for Fill {
    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let c = ctx.params.vec4("colour");
        self.0
            .draw(ctx.device, ctx.queue, ctx.encoder, &[], &[c], ctx.output);
        Ok(())
    }
}

/// out = 1 - in (RGB), alpha kept.
struct Invert(FullscreenPass);
impl GpuOp for Invert {
    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let input = ctx.input_or_black(0).clone();
        self.0.draw(
            ctx.device,
            ctx.queue,
            ctx.encoder,
            &[&input],
            &[],
            ctx.output,
        );
        Ok(())
    }
}

/// out = in * 0.5 + prev * 0.5, where `prev` is a feedback input.
struct Accumulate(FullscreenPass);
impl GpuOp for Accumulate {
    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        let a = ctx.input_or_black(0).clone();
        let b = ctx.input_or_black(1).clone();
        self.0.draw(
            ctx.device,
            ctx.queue,
            ctx.encoder,
            &[&a, &b],
            &[],
            ctx.output,
        );
        Ok(())
    }
}

/// A Fill whose output size comes from its colour: (r × 1000, g × 1000)
/// pixels, so one parameter drags the size like a Resolution slider.
struct Sized(Fill);
impl GpuOp for Sized {
    fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
        self.0.cook(ctx)
    }
    fn output_size(
        &self,
        params: &lsr_gpu::engine::Params<'_>,
        _: Option<(u32, u32)>,
        _: (u32, u32),
    ) -> Option<(u32, u32)> {
        let c = params.vec4("colour");
        Some(((c[0] * 1000.0) as u32, (c[1] * 1000.0) as u32))
    }
}

/// Always fails, to test error reporting.
struct Broken;
impl GpuOp for Broken {
    fn cook(&mut self, _: &mut CookCtx<'_>) -> Result<(), String> {
        Err("deliberate failure".into())
    }
}

const W: u32 = 8;
const H: u32 = 4;

fn engine() -> Option<Engine> {
    let instance = lsr_gpu::primary_instance();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok()?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;

    let mut reg = Registry::default();
    let colour = ParamSchema {
        name: "colour".into(),
        label: "Colour".into(),
        kind: ParamKind::Colour,
        default: json!([0.0, 0.0, 0.0, 1.0]),
        help: String::new(),
        suggest: None,
        multiline: false,
        internal: false,
    };
    reg.register(schema("img.fill", vec![], vec![colour.clone()], false))
        .unwrap();
    reg.register(schema(
        "img.invert",
        vec![socket("in", false)],
        vec![],
        false,
    ))
    .unwrap();
    reg.register(schema(
        "img.accumulate",
        vec![socket("in", false), socket("prev", true)],
        vec![],
        false,
    ))
    .unwrap();
    reg.register(schema("img.sized", vec![], vec![colour.clone()], false))
        .unwrap();
    reg.register(schema("img.broken", vec![], vec![], false))
        .unwrap();
    reg.register(schema("img.unimplemented", vec![], vec![], false))
        .unwrap();

    let mut lib = OpLibrary::default();
    lib.add("img.fill", |d, f| {
        Box::new(Fill(FullscreenPass::new(
            d,
            "fill",
            f,
            0,
            "",
            "return params.v[0];",
        )))
    });
    lib.add("img.invert", |d, f| {
        Box::new(Invert(FullscreenPass::new(
            d,
            "invert",
            f,
            1,
            "",
            "let c = textureSample(in0, samp, uv); return vec4f(1.0 - c.rgb, c.a);",
        )))
    });
    lib.add("img.accumulate", |d, f| {
        Box::new(Accumulate(FullscreenPass::new(
            d,
            "accumulate",
            f,
            2,
            "",
            "return textureSample(in0, samp, uv) * 0.5 + textureSample(in1, samp, uv) * 0.5;",
        )))
    });
    lib.add("img.sized", |d, f| {
        Box::new(Sized(Fill(FullscreenPass::new(
            d,
            "sized",
            f,
            0,
            "",
            "return params.v[0];",
        ))))
    });
    lib.add("img.broken", |_, _| Box::new(Broken));

    let config = EngineConfig {
        width: W,
        height: H,
        format: wgpu::TextureFormat::Rgba8Unorm,
    };
    Some(Engine::new(device, queue, reg, lib, config))
}

fn add(e: &mut Engine, type_id: &str, name: &str) -> NodeId {
    let id = e.alloc_id();
    e.edit(
        "add",
        [Edit::AddNode {
            node: Node::new(id, type_id, name),
        }],
    )
    .unwrap();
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

fn set_colour(e: &mut Engine, node: NodeId, c: [f64; 4]) {
    e.edit(
        "colour",
        [Edit::SetParam {
            node,
            param: "colour".into(),
            value: Some(Param::constant(json!(c))),
        }],
    )
    .unwrap();
}

/// The first pixel of a node's result.
fn pixel(e: &Engine, node: NodeId) -> [u8; 4] {
    let tex = e.result(node).expect("node has a result");
    let data = read_rgba8(e.device(), e.queue(), tex).unwrap();
    assert!(data.chunks(4).all(|p| p == &data[..4]), "uniform image");
    data[..4].try_into().unwrap()
}

#[test]
fn fill_invert_chain_cooks_and_caches() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let fill = add(&mut e, "img.fill", "fill1");
    let inv = add(&mut e, "img.invert", "invert1");
    wire(&mut e, fill, inv, "in");
    set_colour(&mut e, fill, [1.0, 0.0, 0.2, 1.0]);

    e.cook(&[inv], 0.0).unwrap();
    assert_eq!(pixel(&e, fill), [255, 0, 51, 255]);
    assert_eq!(pixel(&e, inv), [0, 255, 204, 255]);
    assert_eq!(e.stat(inv).unwrap().cooks, 1);

    // Nothing changed: nothing recooks, no new textures.
    let created = e.pool().created();
    e.cook(&[inv], 1.0).unwrap();
    assert_eq!(e.stat(inv).unwrap().cooks, 1);
    assert_eq!(e.pool().created(), created);

    // A parameter edit recooks the chain and reuses pooled textures.
    set_colour(&mut e, fill, [0.0, 0.0, 0.0, 1.0]);
    e.cook(&[inv], 2.0).unwrap();
    assert_eq!(pixel(&e, inv), [255, 255, 255, 255]);
    for t in 3..10 {
        set_colour(&mut e, fill, [t as f64 / 10.0, 0.0, 0.0, 1.0]);
        e.cook(&[inv], t as f64).unwrap();
    }
    assert!(
        e.pool().created() <= created + 2,
        "steady state reuses pooled textures"
    );

    // Undo restores the previous colour.
    e.undo().unwrap();
    e.cook(&[inv], 10.0).unwrap();
    assert_eq!(pixel(&e, fill), [204, 0, 0, 255]);
}

/// A project's depth changes the engine's format (PRD A112): the
/// operators are made again for it, and read back as 8 bits the picture
/// is the same.
#[test]
fn the_format_can_change_under_a_network() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let fill = add(&mut e, "img.fill", "fill1");
    let inv = add(&mut e, "img.invert", "invert1");
    wire(&mut e, fill, inv, "in");
    set_colour(&mut e, fill, [1.0, 0.0, 0.2, 1.0]);
    e.cook(&[inv], 0.0).unwrap();
    assert_eq!(pixel(&e, inv), [0, 255, 204, 255]);

    e.set_format(wgpu::TextureFormat::Rgba16Float);
    e.cook(&[inv], 1.0).unwrap();
    let tex = e.result(inv).unwrap();
    assert_eq!(tex.format(), wgpu::TextureFormat::Rgba16Float);
    assert_eq!(pixel(&e, inv), [0, 255, 204, 255]);
    assert!(e.history().can_undo(), "the edits are kept");

    // Values above 1 stay above 1 at 16 bits; read back as 8 they clamp.
    // 0.6 is 153 exactly: 0.5 is between two steps, and GPUs differ on it.
    set_colour(&mut e, fill, [2.0, 0.6, 0.0, 1.0]);
    e.cook(&[fill], 2.0).unwrap();
    assert_eq!(pixel(&e, fill), [255, 153, 0, 255]);

    e.set_format(wgpu::TextureFormat::Rgba8Unorm);
    e.cook(&[inv], 3.0).unwrap();
    assert_eq!(
        e.result(inv).unwrap().format(),
        wgpu::TextureFormat::Rgba8Unorm
    );
    assert_eq!(pixel(&e, inv), [0, 102, 255, 255]);
}

/// A capture of 16-bit float images hands over 8-bit RGBA (Record and
/// ComfyUI's inputs in a 16-bit project, PRD A112).
#[test]
fn a_capture_of_half_floats_hands_over_eight_bits() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    e.set_format(wgpu::TextureFormat::Rgba16Float);
    e.set_resolution(64, 4);
    let fill = add(&mut e, "img.fill", "fill1");
    // 0.6 is 153 exactly: 0.5 is between two steps, and GPUs differ on it.
    set_colour(&mut e, fill, [0.6, 2.0, -1.0, 1.0]);
    e.cook(&[fill], 0.0).unwrap();
    let tex = e.result(fill).unwrap().clone();
    let (device, queue) = (e.device().clone(), e.queue().clone());

    // A capture for 8-bit textures takes none of these.
    let mut eight = lsr_gpu::capture::Capture::new(&device, 64, 4, 1);
    let mut encoder = device.create_command_encoder(&Default::default());
    assert!(!eight.record(&mut encoder, &tex));

    let mut capture =
        lsr_gpu::capture::Capture::from_format(&device, &queue, 64, 4, 2, tex.format());
    capture.copy(&device, &queue, &tex);
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let mut rows = 0;
    capture.poll(&device, |row, _| {
        assert_eq!(row.len(), 64 * 4);
        assert!(
            row.chunks(4).all(|p| p == [153, 255, 0, 255]),
            "{:?}",
            &row[..4]
        );
        rows += 1;
    });
    assert_eq!(rows, 4);

    // A half capture hands halves over, clamped to 0 to 1 and their RGB
    // scaled (Record in a 16-bit project): 0.6 × 0.5, 1.0 × 0.5, 0, 1.0.
    let mut half = lsr_gpu::capture::Capture::half(&device, &queue, 64, 4, 2, 0.5);
    assert_eq!(half.texel(), 8);
    half.copy(&device, &queue, &tex);
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let mut rows = 0;
    half.poll(&device, |row, _| {
        assert_eq!(row.len(), 64 * 8);
        let half = |i: usize| {
            lsr_interop::readback::half_to_f32(u16::from_le_bytes([row[2 * i], row[2 * i + 1]]))
        };
        // 0.3 is between two halves, and GPUs differ on it.
        assert!((half(0) - 0.3).abs() < 1e-3, "{}", half(0));
        assert_eq!([half(1), half(2), half(3)], [0.5, 0.0, 1.0]);
        rows += 1;
    });
    assert_eq!(rows, 4);

    // For HDR recording: PQ, white at 203 cd/m² and light above it kept.
    set_colour(&mut e, fill, [1.0, 1.0, 1.0, 1.0]);
    e.cook(&[fill], 1.0).unwrap();
    let white = e.result(fill).unwrap().clone();
    set_colour(&mut e, fill, [1.3533, 1.3533, 1.3533, 1.0]);
    for (tex, signal) in [(Some(white), 0.5807), (None, 0.6542)] {
        // Twice white's light is 406 cd/m².
        let tex = tex.unwrap_or_else(|| {
            e.cook(&[fill], 2.0).unwrap();
            e.result(fill).unwrap().clone()
        });
        let mut pq = lsr_gpu::capture::Capture::pq(&device, &queue, 64, 4, 2, 1.0);
        pq.copy(&device, &queue, &tex);
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        pq.poll(&device, |row, _| {
            for c in row[..6].chunks(2) {
                let v = lsr_interop::readback::half_to_f32(u16::from_le_bytes([c[0], c[1]]));
                assert!((v - signal).abs() < 2e-3, "{v}, not {signal}");
            }
            assert_eq!(row[6..8], [0x00, 0x3c]);
        });
    }
}

#[test]
fn dragging_an_output_size_does_not_keep_every_size() {
    use lsr_gpu::pool::{FREE_BUDGET, KEEP_FRAMES};
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let sized = add(&mut e, "img.sized", "sized1");
    let inv = add(&mut e, "img.invert", "invert1");
    wire(&mut e, sized, inv, "in");
    // 400 frames, each at a new size up to 1000×500 (2 MB), for two nodes:
    // about 1 GB of distinct textures, beyond the free budget.
    let mut t = 0.0;
    for i in 0..400 {
        let x = 0.2 + 0.8 * i as f64 / 400.0;
        set_colour(&mut e, sized, [x, x * 0.5, 0.0, 1.0]);
        e.cook(&[inv], t).unwrap();
        t += 1.0;
        assert!(e.pool().free_bytes() <= FREE_BUDGET);
    }
    let last = e.result(inv).map_or(0, |t| t.width());
    assert!(last > 990, "the invert follows its input's size ({last})");
    // Idle: textures of sizes no longer used are dropped.
    for _ in 0..=KEEP_FRAMES {
        e.cook(&[inv], t).unwrap();
        t += 1.0;
    }
    assert_eq!(
        e.pool().free_count(),
        0,
        "{} bytes free",
        e.pool().free_bytes()
    );
    // Back to a steady size: reuse, no new textures per frame.
    set_colour(&mut e, sized, [0.5, 0.5, 0.0, 1.0]);
    e.cook(&[inv], t).unwrap();
    let created = e.pool().created();
    for i in 0..20 {
        set_colour(&mut e, sized, [0.5, 0.5, i as f64 / 20.0, 1.0]);
        e.cook(&[inv], t + i as f64).unwrap();
    }
    assert!(
        e.pool().created() <= created + 2,
        "steady state reuses textures"
    );
}

#[test]
fn feedback_accumulates_across_frames() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let fill = add(&mut e, "img.fill", "fill1");
    let acc = add(&mut e, "img.accumulate", "acc1");
    wire(&mut e, fill, acc, "in");
    wire(&mut e, acc, acc, "prev");
    set_colour(&mut e, fill, [1.0, 1.0, 1.0, 1.0]);

    // acc(n) = 0.5 * 255 + 0.5 * acc(n-1), starting from black: 128, 191, 223, …
    let mut last = 0u8;
    for frame in 0..4 {
        e.cook(&[acc], frame as f64).unwrap();
        let r = pixel(&e, acc)[0];
        assert!(r > last, "frame {frame}: {r} should exceed {last}");
        last = r;
    }
    assert!(last >= 230, "converges towards white, got {last}");
}

#[test]
fn errors_are_reported_and_downstream_sees_black() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let broken = add(&mut e, "img.broken", "broken1");
    let missing = add(&mut e, "img.unimplemented", "missing1");
    let inv = add(&mut e, "img.invert", "invert1");
    wire(&mut e, broken, inv, "in");
    e.cook(&[inv, missing], 0.0).unwrap();
    assert_eq!(e.error(broken), Some("deliberate failure"));
    assert!(e.error(missing).unwrap().contains("no GPU implementation"));
    assert!(e.result(broken).is_none());
    // invert(black transparent) = white, alpha 0.
    assert_eq!(pixel(&e, inv), [255, 255, 255, 0]);
}

#[test]
fn removing_a_node_frees_its_state() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let fill = add(&mut e, "img.fill", "fill1");
    e.cook(&[fill], 0.0).unwrap();
    assert!(e.result(fill).is_some());
    e.edit("remove", [Edit::RemoveNode { id: fill }]).unwrap();
    assert!(e.result(fill).is_none());
    assert!(e.stat(fill).is_none());
    // Undo brings the node back; it recooks on demand.
    e.undo().unwrap();
    e.cook(&[fill], 1.0).unwrap();
    assert_eq!(pixel(&e, fill), [0, 0, 0, 255]);
}

#[test]
fn sinks_cook_without_being_viewed() {
    if engine().is_none() {
        return no_gpu();
    }
    // A registry where one operator is a sink.
    let instance = lsr_gpu::primary_instance();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
    let mut reg = Registry::default();
    let mut sink = schema("img.sink", vec![], vec![], false);
    sink.sink = true;
    reg.register(sink).unwrap();
    reg.register(schema("img.plain", vec![], vec![], false))
        .unwrap();
    let mut lib = OpLibrary::default();
    for ty in ["img.sink", "img.plain"] {
        lib.add(ty, |d, f| {
            Box::new(Fill(FullscreenPass::new(
                d,
                "fill",
                f,
                0,
                "",
                "return params.v[0];",
            )))
        });
    }
    let config = EngineConfig {
        width: W,
        height: H,
        format: wgpu::TextureFormat::Rgba8Unorm,
    };
    let mut e = Engine::new(device, queue, reg, lib, config);
    let s = add(&mut e, "img.sink", "sink1");
    let p = add(&mut e, "img.plain", "plain1");
    assert_eq!(e.cook_frame(None, 0.0).unwrap(), 1);
    assert!(e.result(s).is_some(), "the sink cooked with nothing viewed");
    assert!(e.result(p).is_none(), "ordinary nodes stay lazy");
    assert_eq!(
        e.cook_frame(Some(p), 1.0).unwrap(),
        1,
        "viewing adds the viewed node; the sink is cached"
    );
}

/// Live values (M3: MIDI/OSC mappings, the timeline) win over the stored
/// value, recook the node, are not edits (no undo step, nothing saved) and
/// fall back to the stored value when cleared.
#[test]
fn live_values_override_without_editing() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let fill = add(&mut e, "img.fill", "fill1");
    set_colour(&mut e, fill, [1.0, 0.0, 0.0, 1.0]);
    e.cook(&[fill], 0.0).unwrap();
    assert_eq!(pixel(&e, fill), [255, 0, 0, 255]);
    let saved = e.network().clone();

    e.set_live(fill, "colour", Some(&json!([0.0, 1.0, 0.0, 1.0])));
    e.cook(&[fill], 1.0).unwrap();
    assert_eq!(pixel(&e, fill), [0, 255, 0, 255]);
    assert_eq!(e.network(), &saved, "a live value is not an edit");
    let cooks = e.stat(fill).unwrap().cooks;
    // The same value again changes nothing and cooks nothing.
    e.set_live(fill, "colour", Some(&json!([0.0, 1.0, 0.0, 1.0])));
    e.cook(&[fill], 2.0).unwrap();
    assert_eq!(e.stat(fill).unwrap().cooks, cooks);

    e.set_live(fill, "colour", None);
    e.cook(&[fill], 3.0).unwrap();
    assert_eq!(pixel(&e, fill), [255, 0, 0, 255]);

    // Removing the node drops its live values.
    e.set_live(fill, "colour", Some(&json!([0.0, 0.0, 1.0, 1.0])));
    assert_eq!(e.live_values().iter().count(), 1);
    e.edit("remove", [Edit::RemoveNode { id: fill }]).unwrap();
    assert_eq!(e.live_values().iter().count(), 0);
}

/// A writer releases only the live value it set: another writer's later
/// value stays.
#[test]
fn clear_live_if_leaves_another_writers_value() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let fill = add(&mut e, "img.fill", "fill1");
    let mine = json!([0.0, 1.0, 0.0, 1.0]);
    let theirs = json!([0.0, 0.0, 1.0, 1.0]);
    e.set_live(fill, "colour", Some(&mine));
    e.set_live(fill, "colour", Some(&theirs));
    assert!(!e.clear_live_if(fill, "colour", &mine));
    assert_eq!(e.live_values().get(fill, "colour"), Some(&theirs));
    assert!(e.clear_live_if(fill, "colour", &theirs));
    assert_eq!(e.live_values().get(fill, "colour"), None);
}

/// The revision moves with every network change and not with live values.
#[test]
fn revision_counts_network_changes() {
    let Some(mut e) = engine() else {
        return no_gpu();
    };
    let r0 = e.revision();
    let fill = add(&mut e, "img.fill", "fill1");
    let r1 = e.revision();
    assert!(r1 > r0, "edit");
    e.set_live(fill, "colour", Some(&json!([0.0, 1.0, 0.0, 1.0])));
    e.cook(&[fill], 0.0).unwrap();
    assert_eq!(e.revision(), r1, "live values and cooks are not changes");
    e.undo().unwrap();
    let r2 = e.revision();
    assert!(r2 > r1, "undo");
    e.redo().unwrap();
    assert!(e.revision() > r2, "redo");
    let r3 = e.revision();
    e.load(e.network().clone()).unwrap();
    assert!(e.revision() > r3, "load");
}

/// IMG operators made on worker threads (audit R7,
/// `Engine::set_background_builds`).
mod background {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    use lsr_gpu::engine::CookMode;

    use super::*;

    const INVERT: &str = "let c = textureSample(in0, samp, uv); return vec4f(1.0 - c.rgb, c.a);";

    /// Holds factories back until the test opens it, and counts the
    /// operators made behind it that have been dropped since.
    #[derive(Clone, Default)]
    struct Gate(Arc<(Mutex<bool>, Condvar)>, Arc<AtomicUsize>);

    /// An Invert that tells its gate when it is dropped.
    struct Gated(Invert, Arc<AtomicUsize>);

    impl GpuOp for Gated {
        fn cook(&mut self, ctx: &mut CookCtx<'_>) -> Result<(), String> {
            self.0.cook(ctx)
        }
    }

    impl Drop for Gated {
        fn drop(&mut self) {
            self.1.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Gate {
        fn dropped(&self) -> usize {
            self.1.load(Ordering::SeqCst)
        }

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

    /// An engine that makes its operators in the background, with four
    /// more: `img.gated`, an Invert made once `gate` is open; `img.gated2`,
    /// the same with two image inputs; `img.counted`, an Invert that counts
    /// in `made` when it has been made; `img.panics`.
    fn engine(gate: &Gate, made: &Arc<AtomicUsize>) -> Option<Engine> {
        let mut e = super::engine()?;
        e.set_background_builds(true);
        let (gate, made) = (gate.clone(), made.clone());
        e.extend(|reg, lib| {
            for type_id in ["img.gated", "img.counted"] {
                reg.register(schema(type_id, vec![socket("in", false)], vec![], false))
                    .unwrap();
            }
            reg.register(schema("img.panics", vec![], vec![], false))
                .unwrap();
            let two = vec![socket("a", false), socket("b", false)];
            reg.register(schema("img.gated2", two, vec![], false))
                .unwrap();
            for type_id in ["img.gated", "img.gated2"] {
                let gate = gate.clone();
                lib.add(type_id, move |d, f| {
                    gate.pass();
                    let invert = Invert(FullscreenPass::new(d, "gated", f, 1, "", INVERT));
                    Box::new(Gated(invert, gate.1.clone()))
                });
            }
            lib.add("img.counted", move |d, f| {
                let op = Box::new(Invert(FullscreenPass::new(d, "counted", f, 1, "", INVERT)));
                made.fetch_add(1, Ordering::SeqCst);
                op
            });
            lib.add("img.panics", |_, _| panic!("no such shader"));
        });
        Some(e)
    }

    fn wait(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "never: {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Cooks `node`, a frame a millisecond, until `done`.
    fn cook_until(e: &mut Engine, node: NodeId, what: &str, done: impl Fn(&Engine) -> bool) {
        let start = Instant::now();
        loop {
            e.cook(&[node], start.elapsed().as_secs_f64()).unwrap();
            if done(e) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "never: {what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_node_shows_its_input_until_its_operator_is_made() {
        let gate = Gate::default();
        let Some(mut e) = engine(&gate, &Arc::default()) else {
            return no_gpu();
        };
        let fill = add(&mut e, "img.fill", "fill1");
        set_colour(&mut e, fill, [1.0, 0.0, 0.2, 1.0]);
        cook_until(&mut e, fill, "the fill is made", |e| !e.pending());
        assert_eq!(pixel(&e, fill), [255, 0, 51, 255]);
        let cooks = e.stat(fill).unwrap().cooks;

        // With no image input there is nothing to show meanwhile.
        let alone = add(&mut e, "img.gated", "alone");
        e.cook(&[alone], 1.0).unwrap();
        assert!(e.pending());
        assert_eq!(pixel(&e, alone), [0, 0, 0, 0]);

        // The cook does not wait for the operator (the gate is shut): the
        // node shows its input and asks to cook again.
        let gated = add(&mut e, "img.gated", "gated1");
        wire(&mut e, fill, gated, "in");
        for frame in 0..3 {
            e.cook(&[gated], 2.0 + f64::from(frame)).unwrap();
            assert!(e.pending());
            assert_eq!(e.error(gated), None);
            assert_eq!(pixel(&e, gated), [255, 0, 51, 255]);
        }
        assert_eq!(e.building(), 2);
        assert_eq!(
            e.stat(fill).unwrap().cooks,
            cooks,
            "its source is left alone"
        );

        gate.open();
        cook_until(&mut e, gated, "the operator is made", |e| !e.pending());
        assert_eq!(pixel(&e, gated), [0, 255, 204, 255]);
        cook_until(&mut e, alone, "both are made", |e| {
            e.building() == 0 && !e.pending()
        });
        assert_eq!(pixel(&e, alone), [255, 255, 255, 0]);
    }

    /// Which of several image inputs a node shows (a Stage layer's clip, a
    /// mixer's layers) only its operator knows: until it is made the node
    /// shows nothing and its inputs do not cook on its account.
    #[test]
    fn a_node_with_several_inputs_shows_nothing_until_its_operator_is_made() {
        let gate = Gate::default();
        let Some(mut e) = engine(&gate, &Arc::default()) else {
            return no_gpu();
        };
        let a = add(&mut e, "img.fill", "a");
        set_colour(&mut e, a, [1.0, 0.0, 0.2, 1.0]);
        let b = add(&mut e, "img.fill", "b");
        let mix = add(&mut e, "img.gated2", "mix");
        wire(&mut e, a, mix, "a");
        wire(&mut e, b, mix, "b");
        let cooks = |e: &Engine, n| e.stat(n).map_or(0, |s| s.cooks);
        for frame in 0..3 {
            e.cook(&[mix], f64::from(frame)).unwrap();
            assert!(e.pending());
            assert_eq!(pixel(&e, mix), [0, 0, 0, 0], "not its first input");
        }
        assert_eq!((cooks(&e, a), cooks(&e, b)), (0, 0), "inputs wait");

        gate.open();
        cook_until(&mut e, mix, "the operator is made", |e| {
            e.building() == 0 && !e.pending()
        });
        assert_eq!(pixel(&e, mix), [0, 255, 204, 255]);
        assert!(cooks(&e, a) > 0);
    }

    /// An operator still being made when a project is loaded is dropped
    /// where it is made: it does not wait in the engine with its pipelines
    /// until some later build is taken.
    #[test]
    fn an_operator_made_across_a_load_is_dropped() {
        let gate = Gate::default();
        let Some(mut e) = engine(&gate, &Arc::default()) else {
            return no_gpu();
        };
        let gated = add(&mut e, "img.gated", "gated1");
        assert_eq!(e.building(), 1);
        e.load(e.network().clone()).unwrap();
        assert_eq!(e.building(), 1, "asked for again");
        gate.open();
        // No cook in between: nothing takes it from the engine.
        wait("the first is dropped", || gate.dropped() == 1);
        cook_until(&mut e, gated, "the second is made", |e| {
            e.building() == 0 && !e.pending()
        });
        assert_eq!(pixel(&e, gated), [255, 255, 255, 0]);
        assert_eq!(gate.dropped(), 1);
    }

    /// A check wants its first frame to be the real one: it can wait for
    /// the operators, with a bound.
    #[test]
    fn a_check_can_wait_for_its_operators() {
        let gate = Gate::default();
        let Some(mut e) = engine(&gate, &Arc::default()) else {
            return no_gpu();
        };
        let gated = add(&mut e, "img.gated", "gated1");
        assert!(
            !e.finish_builds(Duration::from_millis(20)),
            "the gate is shut"
        );
        assert_eq!(e.building(), 1);
        gate.open();
        assert!(e.finish_builds(Duration::from_secs(10)));
        assert_eq!(e.building(), 0);
        e.cook(&[gated], 0.0).unwrap();
        assert!(!e.pending(), "the first cook is the real one");
        assert_eq!(pixel(&e, gated), [255, 255, 255, 0]);
    }

    /// A node's operator is asked for when the node appears (an edit, a
    /// load), so one that first cooks later, as a Stage clip does, cooks
    /// with it at once.
    #[test]
    fn an_operator_is_made_before_its_node_first_cooks() {
        let made = Arc::new(AtomicUsize::new(0));
        let Some(mut e) = engine(&Gate::default(), &made) else {
            return no_gpu();
        };
        let node = add(&mut e, "img.counted", "counted1");
        wait("made after the edit", || made.load(Ordering::SeqCst) == 1);
        e.cook(&[node], 0.0).unwrap();
        assert!(!e.pending(), "the first cook is the real one");
        assert_eq!(pixel(&e, node), [255, 255, 255, 0]);
        assert_eq!(e.building(), 0);

        e.load(e.network().clone()).unwrap();
        assert_eq!(e.building(), 1);
        wait("made after the load", || made.load(Ordering::SeqCst) == 2);
        e.cook(&[node], 1.0).unwrap();
        assert!(!e.pending());
        assert_eq!(pixel(&e, node), [255, 255, 255, 0]);
    }

    /// The operator of a node that was removed meanwhile is dropped, and
    /// the node that returns with its ID (an undo) gets one of its own.
    #[test]
    fn a_node_removed_while_its_operator_is_made_gets_none() {
        let gate = Gate::default();
        let Some(mut e) = engine(&gate, &Arc::default()) else {
            return no_gpu();
        };
        let gated = add(&mut e, "img.gated", "gated1");
        e.cook(&[gated], 0.0).unwrap();
        assert!(e.pending());
        e.edit("remove", [Edit::RemoveNode { id: gated }]).unwrap();
        assert_eq!(e.building(), 0);
        e.cook(&[], 1.0).unwrap();
        assert!(!e.pending());

        e.undo().unwrap();
        assert_eq!(e.building(), 1, "asked for again");
        gate.open();
        cook_until(&mut e, gated, "the operator is made", |e| {
            e.building() == 0 && !e.pending()
        });
        assert_eq!(pixel(&e, gated), [255, 255, 255, 0]);
    }

    #[test]
    fn an_operator_that_panics_while_it_is_made_is_its_nodes_error() {
        let Some(mut e) = engine(&Gate::default(), &Arc::default()) else {
            return no_gpu();
        };
        let node = add(&mut e, "img.panics", "panics1");
        cook_until(&mut e, node, "the failure is known", |e| {
            e.error(node).is_some()
        });
        assert!(e.error(node).unwrap().contains("no such shader"));
        assert!(!e.pending(), "not tried again every frame");
        // The workers go on.
        let fill = add(&mut e, "img.fill", "fill1");
        cook_until(&mut e, fill, "the fill is made", |e| !e.pending());
        assert_eq!(pixel(&e, fill), [0, 0, 0, 255]);
    }

    /// Offline every frame is a function of the project and the frame
    /// alone (FR-H1): operators are made in the cook.
    #[test]
    fn an_offline_render_makes_its_operators_in_the_cook() {
        let gate = Gate::default();
        gate.open();
        let Some(mut e) = engine(&gate, &Arc::default()) else {
            return no_gpu();
        };
        e.set_mode(CookMode::Offline { fps: 60.0 });
        let fill = add(&mut e, "img.fill", "fill1");
        let gated = add(&mut e, "img.gated", "gated1");
        wire(&mut e, fill, gated, "in");
        e.cook(&[gated], 0.0).unwrap();
        assert!(!e.pending());
        assert_eq!(e.building(), 0);
        assert_eq!(pixel(&e, gated), [255, 255, 255, 255]);
    }
}
