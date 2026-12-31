//! The neighbour operators at scale (audit R14): Normals over random points
//! re-cooked every frame, so the grid is built and searched every cook.

use anyhow::Context as _;
use lsr_core::graph::{Edit, Endpoint, Node, NodeId, Param, Wire};
use lsr_gpu::GpuContext;
use lsr_gpu::engine::{Engine, EngineConfig, OpLibrary};
use serde_json::json;

use super::{Case, Status};

/// `pnt.normals` over `points` random points in a unit box (radius 0.02,
/// about 33 neighbours each at 1M), cooked every frame.
/// Reports the frame time with Normals (p50, GPU completion included), the
/// same chain without it, and a hash of `N` so a change to the search can
/// be shown to give the same bytes.
pub fn normals_1m(gpu: &GpuContext) -> anyhow::Result<Case> {
    let (device, queue) = pollster::block_on(gpu.adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("lsr-bench-neighbours"),
        required_features: lsr_gpu::optional_features(&gpu.adapter),
        required_limits: lsr_gpu::required_limits(&gpu.adapter),
        ..Default::default()
    }))
    .context("creating the neighbours device")?;
    let software = gpu.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
    let sizes: &[u32] = if software {
        &[20_000]
    } else {
        &[250_000, 1_000_000]
    };
    let frames = if software { 3 } else { 48 };
    let build = |points: u32, normals: bool| -> anyhow::Result<(Engine, NodeId)> {
        let mut library = OpLibrary::default();
        lsr_ops_pnt::library(&mut library);
        let mut e = Engine::new(
            device.clone(),
            queue.clone(),
            crate::builtin_registry(),
            library,
            EngineConfig::default(),
        );
        let set = |node, param: &str, value| Edit::SetParam {
            node,
            param: param.into(),
            value: Some(value),
        };
        let cloud = e.alloc_id();
        let turn = e.alloc_id();
        let mut edits = vec![
            Edit::AddNode {
                node: Node::new(cloud, "pnt.points", "cloud"),
            },
            set(cloud, "shape", Param::constant(json!("random"))),
            set(cloud, "count", Param::constant(json!(points))),
            set(cloud, "size", Param::constant(json!([1.0, 1.0, 1.0]))),
            Edit::AddNode {
                node: Node::new(turn, "pnt.transform", "turn"),
            },
            // Cooks every frame (an expression of time), so Normals does too.
            set(
                turn,
                "uniform_scale",
                Param {
                    value: json!(1.0),
                    expr: Some("1 + 0 * time".into()),
                    bind: None,
                },
            ),
            Edit::Connect {
                wire: Wire::new(Endpoint::new(cloud, "out"), Endpoint::new(turn, "in")),
            },
        ];
        let mut end = turn;
        if normals {
            end = e.alloc_id();
            edits.extend([
                Edit::AddNode {
                    node: Node::new(end, "pnt.normals", "normals"),
                },
                set(end, "radius", Param::constant(json!(0.02))),
                Edit::Connect {
                    wire: Wire::new(Endpoint::new(turn, "out"), Endpoint::new(end, "in")),
                },
            ]);
        }
        e.edit("neighbours", edits)
            .context("building the network")?;
        Ok((e, end))
    };
    let wait = |e: &Engine| {
        let _ = e.device().poll(wgpu::PollType::wait_indefinitely());
    };
    let measure = |points: u32, normals: bool| -> anyhow::Result<(f64, Option<u64>)> {
        let (mut e, end) = build(points, normals)?;
        let mut t = 0.0;
        for k in 0.. {
            e.cook(&[end], t)?;
            wait(&e);
            t += 1.0 / 60.0;
            if k >= 5 && !e.pending() {
                break;
            }
            anyhow::ensure!(k < 5000, "the operators never arrived");
        }
        let mut ms = Vec::with_capacity(frames);
        for _ in 0..frames {
            let start = std::time::Instant::now();
            e.cook(&[end], t)?;
            wait(&e);
            ms.push(start.elapsed().as_secs_f64() * 1e3);
            t += 1.0 / 60.0;
        }
        ms.sort_by(f64::total_cmp);
        let hash = if normals {
            // One more cook at a fixed time, so two builds hash the same frame.
            e.cook(&[end], 100.0)?;
            let n = e
                .geometry(end)
                .and_then(|g| g.point("N"))
                .context("Normals' N")?;
            let bytes =
                lsr_gpu::geo::readback::read_blocking(e.device(), e.queue(), e.buffer_pool(), n)
                    .map_err(anyhow::Error::msg)?;
            Some(fnv(&bytes))
        } else {
            None
        };
        Ok((ms[ms.len() / 2], hash))
    };
    let mut parts = Vec::new();
    let mut last = 0.0;
    let mut hash = 0;
    for &points in sizes {
        let (base, _) = measure(points, false)?;
        let (with, h) = measure(points, true)?;
        parts.push(format!(
            "{points} points: {with:.2} ms with Normals, {base:.2} ms without"
        ));
        last = with;
        hash = h.unwrap_or_default();
    }
    Ok(Case {
        id: "pnt.normals_1m",
        status: Status::Ok,
        ms: Some(last),
        note: Some(format!(
            "pnt.normals, radius 0.02, random points in a unit box cooked every frame, frame time p50 over {frames} frames including GPU completion: {}; N hash {hash:016x}{}",
            parts.join("; "),
            if software { " (software adapter)" } else { "" }
        )),
    })
}

/// FNV-1a, 64 bits: enough to tell two results apart.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}
