//! Sorting on the GPU and what is built on it: the Sort operator and the
//! grid hash the neighbour operators search (Normals, Smooth, Connect).
//!
//! [`Sorter`] sorts (key, index) pairs by key, and equal keys keep their
//! order, so the result is the order by key, then index: unique, the same
//! on every run and every backend. It is a radix sort, four key bits per
//! pass, least significant first. Each pass is three dispatches:
//!
//! - **count**: each tile of 1024 pairs counts its pairs per digit;
//! - **scan**: one workgroup turns the counts (digit by digit, tile by
//!   tile) into where each tile's run of each digit starts;
//! - **scatter**: each pair goes to its run's start plus the number of
//!   pairs before it in the tile with the same digit.
//!
//! Every position is computed from counts and workgroup scans, with no
//! atomics (design §4.3, A29). The passes' parameters sit in one uniform
//! buffer read at a dynamic offset, so a frame binds no new groups (rule 2).
//! A sort of all 32 key bits is 8 passes (24 dispatches); the grid hash
//! sorts only the bits its keys use. Cost is linear in the count (the
//! bitonic sort it replaced was n log² n): bench `pnt.normals_1m` measures
//! it inside a Normals cook.

use lsr_core::geo::{AttrClass, AttrType, header, names};
use lsr_core::registry::{OperatorSchema, ParamSchema};
use lsr_gpu::engine::{GeoCtx, GeoOp};
use lsr_gpu::geo::kernels::{Bind, Gather, GatherMap, Kernel, Packer, Work, pass};

use crate::kit::{self, PointKernel, menu_index, typed_access, unit, vec3};
use crate::select::{MAX_ATTRS, drop_prims};

/// Most points a sort handles: `2^23` (8192 tiles, one dispatch row).
pub const MAX_SORT: u32 = 1 << 23;

/// Pairs per tile: 256 threads with 4 each.
const TILE: u32 = 1024;

/// Most passes (32 key bits, 4 per pass).
const MAX_PASSES: u32 = 8;

/// The three kernels of a pass. A thread's counts per digit are packed two
/// to a word (16 bits each; a tile holds at most 1024 of a digit), so a
/// workgroup sums or scans 8 words per thread for all 16 digits at once.
const RADIX: &str = "struct Pass { shift: u32, len: u32, tiles: u32, pad: u32 };
@group(0) @binding(0) var<storage, read> kin: array<u32>;
@group(0) @binding(1) var<storage, read> vin: array<u32>;
@group(0) @binding(2) var<storage, read_write> kout: array<u32>;
@group(0) @binding(3) var<storage, read_write> vout: array<u32>;
@group(0) @binding(4) var<storage, read_write> hist: array<u32>;
@group(1) @binding(0) var<uniform> ps: Pass;
var<workgroup> sums: array<array<u32, 8>, 256>;
var<workgroup> part: array<u32, 256>;

fn digit(k: u32) -> u32 { return (k >> ps.shift) & 15u; }

// hist[d * tiles + tile]: how many of the tile's pairs have digit d.
@compute @workgroup_size(256)
fn count(@builtin(local_invocation_index) t: u32, @builtin(workgroup_id) wg: vec3u) {
    var c: array<u32, 8>;
    let base = wg.x * 1024u;
    for (var e = 0u; e < 4u; e += 1u) {
        let i = base + e * 256u + t;
        if (i < ps.len) {
            let d = digit(kin[i]);
            c[d >> 1u] += 1u << ((d & 1u) * 16u);
        }
    }
    sums[t] = c;
    workgroupBarrier();
    for (var s = 128u; s > 0u; s >>= 1u) {
        if (t < s) {
            for (var w = 0u; w < 8u; w += 1u) { sums[t][w] += sums[t + s][w]; }
        }
        workgroupBarrier();
    }
    if (t < 16u) {
        hist[t * ps.tiles + wg.x] = (sums[0][t >> 1u] >> ((t & 1u) * 16u)) & 0xffffu;
    }
}

// An exclusive scan of hist in place, by one workgroup: each thread sums a
// run of entries, the workgroup scans the 256 sums, each thread writes its
// run's prefixes.
@compute @workgroup_size(256)
fn scan(@builtin(local_invocation_index) t: u32) {
    let total = ps.tiles * 16u;
    let chunk = (total + 255u) / 256u;
    let lo = min(t * chunk, total);
    let hi = min(lo + chunk, total);
    var s = 0u;
    for (var i = lo; i < hi; i += 1u) { s += hist[i]; }
    part[t] = s;
    workgroupBarrier();
    for (var o = 1u; o < 256u; o <<= 1u) {
        var v = part[t];
        if (t >= o) { v += part[t - o]; }
        workgroupBarrier();
        part[t] = v;
        workgroupBarrier();
    }
    var run = part[t] - s;
    for (var i = lo; i < hi; i += 1u) {
        let h = hist[i];
        hist[i] = run;
        run += h;
    }
}

// Thread t holds the tile's pairs 4t..4t+3, so the tile's order is (thread,
// pair): a pair's place in its digit's run is the count of that digit in
// earlier threads (a workgroup scan) plus earlier pairs of this thread.
@compute @workgroup_size(256)
fn scatter(@builtin(local_invocation_index) t: u32, @builtin(workgroup_id) wg: vec3u) {
    let base = wg.x * 1024u + t * 4u;
    var c: array<u32, 8>;
    var key: array<u32, 4>;
    var rank: array<u32, 4>;
    for (var e = 0u; e < 4u; e += 1u) {
        let i = base + e;
        if (i < ps.len) {
            let k = kin[i];
            key[e] = k;
            let d = digit(k);
            let sh = (d & 1u) * 16u;
            rank[e] = (c[d >> 1u] >> sh) & 0xffffu;
            c[d >> 1u] += 1u << sh;
        }
    }
    sums[t] = c;
    workgroupBarrier();
    for (var o = 1u; o < 256u; o <<= 1u) {
        var v = sums[t];
        if (t >= o) {
            let u = sums[t - o];
            for (var w = 0u; w < 8u; w += 1u) { v[w] += u[w]; }
        }
        workgroupBarrier();
        sums[t] = v;
        workgroupBarrier();
    }
    let upto = sums[t];
    for (var e = 0u; e < 4u; e += 1u) {
        let i = base + e;
        if (i < ps.len) {
            let d = digit(key[e]);
            let w = d >> 1u;
            let before = ((upto[w] - c[w]) >> ((d & 1u) * 16u)) & 0xffffu;
            let at = hist[d * ps.tiles + wg.x] + before + rank[e];
            kout[at] = key[e];
            vout[at] = vin[i];
        }
    }
}
";

/// Buffers and bind groups for one padded size.
struct Sized {
    n2: u32,
    /// The pairs sorted (`size`'s `n`); the rest of the padded buffers stays
    /// where it is.
    len: u32,
    keys: wgpu::Buffer,
    vals: wgpu::Buffer,
    /// From the caller's buffers to the spare pair, and back.
    there: wgpu::BindGroup,
    back: wgpu::BindGroup,
    stage_buffer: wgpu::Buffer,
    stage_bind: wgpu::BindGroup,
    stride: u32,
}

/// A stable radix sort of `u32` keys with their indices (see the module
/// docs).
pub struct Sorter {
    count: wgpu::ComputePipeline,
    scan: wgpu::ComputePipeline,
    scatter: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    stage_layout: wgpu::BindGroupLayout,
    sized: Option<Sized>,
}

impl Sorter {
    pub fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pnt.sort.radix"),
            source: wgpu::ShaderSource::Wgsl(RADIX.into()),
        });
        use Bind::*;
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pnt.sort.data"),
            entries: &lsr_gpu::geo::kernels::layout_entries(
                &[Read, Read, ReadWrite, ReadWrite, ReadWrite],
                wgpu::ShaderStages::COMPUTE,
            ),
        });
        let stage_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pnt.sort.stage"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: std::num::NonZeroU64::new(16),
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pnt.sort"),
            bind_group_layouts: &[Some(&layout), Some(&stage_layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(&format!("pnt.sort.{entry}")),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Self {
            count: pipeline("count"),
            scan: pipeline("scan"),
            scatter: pipeline("scatter"),
            layout,
            stage_layout,
            sized: None,
        }
    }

    /// The padded size for `n` elements.
    pub fn padded(n: u32) -> u32 {
        n.max(2).next_power_of_two()
    }

    /// Makes the buffers for `n` elements (when the padded size changes, an
    /// edit) and returns the key and index buffers (`Self::padded(n)` each).
    /// The first `n` pairs are sorted; the rest stay where they are, so
    /// padding written as key `u32::MAX`, index `i` stays last.
    pub fn size(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        n: u32,
    ) -> (wgpu::Buffer, wgpu::Buffer) {
        let n2 = Self::padded(n);
        if self.sized.as_ref().is_none_or(|s| s.n2 != n2) {
            let buffer = |label: &str, words: u32| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: u64::from(words) * 4,
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_DST
                        | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                })
            };
            let keys = buffer("pnt.sort.keys", n2);
            let vals = buffer("pnt.sort.vals", n2);
            let keys2 = buffer("pnt.sort.keys2", n2);
            let vals2 = buffer("pnt.sort.vals2", n2);
            let hist = buffer("pnt.sort.hist", n2.div_ceil(TILE) * 16);
            let bind = |label: &str, from: [&wgpu::Buffer; 2], to: [&wgpu::Buffer; 2]| {
                let entries: Vec<_> = [from[0], from[1], to[0], to[1], &hist]
                    .iter()
                    .enumerate()
                    .map(|(k, b)| wgpu::BindGroupEntry {
                        binding: k as u32,
                        resource: b.as_entire_binding(),
                    })
                    .collect();
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(label),
                    layout: &self.layout,
                    entries: &entries,
                })
            };
            let there = bind("pnt.sort.there", [&keys, &vals], [&keys2, &vals2]);
            let back = bind("pnt.sort.back", [&keys2, &vals2], [&keys, &vals]);
            let stride = device.limits().min_uniform_buffer_offset_alignment.max(16);
            let stage_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pnt.sort.stages"),
                size: u64::from(stride * MAX_PASSES),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let stage_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pnt.sort.stage"),
                layout: &self.stage_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &stage_buffer,
                        offset: 0,
                        size: std::num::NonZeroU64::new(16),
                    }),
                }],
            });
            self.sized = Some(Sized {
                n2,
                // Written below.
                len: u32::MAX,
                keys,
                vals,
                there,
                back,
                stage_buffer,
                stage_bind,
                stride,
            });
        }
        let s = self.sized.as_mut().expect("sized above");
        if s.len != n {
            // Every pass at its own aligned offset; written only when the
            // count changes, 16 bytes each (no allocation, rule 2).
            s.len = n;
            for p in 0..MAX_PASSES {
                queue.write_buffer(
                    &s.stage_buffer,
                    u64::from(p * s.stride),
                    &lsr_gpu::geo::kernels::words([p * 4, n, n.div_ceil(TILE), 0]),
                );
            }
        }
        (s.keys.clone(), s.vals.clone())
    }

    /// Records the sort (after the keys and indices were written), by the
    /// low `bits` of each key rounded up to a multiple of 8 (the passes are
    /// even, so the result is in the buffers `size` returned): keys that
    /// differ only above those bits keep their index order.
    pub fn record(&self, pass: &mut wgpu::ComputePass<'_>, bits: u32) {
        let s = self.sized.as_ref().expect("size() first");
        let tiles = s.len.div_ceil(TILE);
        if tiles == 0 {
            return;
        }
        let passes = bits.div_ceil(4).clamp(1, MAX_PASSES).next_multiple_of(2);
        for p in 0..passes {
            pass.set_bind_group(0, if p % 2 == 0 { &s.there } else { &s.back }, &[]);
            pass.set_bind_group(1, &s.stage_bind, &[p * s.stride]);
            pass.set_pipeline(&self.count);
            pass.dispatch_workgroups(tiles, 1, 1);
            pass.set_pipeline(&self.scan);
            pass.dispatch_workgroups(1, 1, 1);
            pass.set_pipeline(&self.scatter);
            pass.dispatch_workgroups(tiles, 1, 1);
        }
    }

    /// The padded size the buffers have.
    pub fn n2(&self) -> u32 {
        self.sized.as_ref().map_or(0, |s| s.n2)
    }
}

/// WGSL: an order-preserving map from `f32` to `u32`.
pub const FKEY: &str = "fn lsr_fkey(f: f32) -> u32 {
    let b = bitcast<u32>(f);
    if ((b & 0x80000000u) != 0u) { return ~b; }
    return b | 0x80000000u;
}
";

/// Copies a header with `mapped = count` (for a gather of every point).
const MAPPED: &str = "@group(0) @binding(0) var<storage, read> src: GeoHeader;
@group(0) @binding(1) var<storage, read_write> hdr: GeoHeader;
@compute @workgroup_size(1)
fn main() {
    hdr = src;
    hdr.mapped = src.count;
}
";

/// A one-thread kernel giving a copy of a header whose `mapped` is its
/// count.
pub fn mapped_kernel(device: &wgpu::Device) -> Kernel {
    Kernel::new(
        device,
        "pnt.mapped_header",
        &format!("{}{MAPPED}", header::WGSL),
        "main",
        &[Bind::Read, Bind::ReadWrite],
    )
}

// --------------------------------------------------------------------- Sort

const KEYS: &[&str] = &["axis", "distance", "attribute", "random", "reverse"];

pub fn schema() -> OperatorSchema {
    crate::pnt(
        "sort",
        "Sort",
        "Reorders points: along an axis, by distance from a point (far first suits Render Points' `over` blending), by an attribute, randomly (seeded) or reversed. Equal keys keep their order, so the result is the same on every run. Every attribute follows; a few milliseconds for millions of points (not a per-frame step at that size).",
        &[("in", false)],
        vec![
            ParamSchema::menu("key", "Key", KEYS, "axis").help(
                "axis: position along Axis; distance: from Point; attribute: a component of Attribute; random: a seeded shuffle (by `id` when the points have one); reverse: the order backwards.",
            ),
            ParamSchema::vec("axis", "Axis", &[0.0, 0.0, 1.0]).help("axis: the direction sorted along."),
            ParamSchema::vec("point", "Point", &[0.0, 0.0, 5.0]).help("distance: the point distances are measured from."),
            ParamSchema::string("attribute", "Attribute", "age").help("attribute: the point attribute."),
            ParamSchema::int("component", "Component", 0, Some(0), Some(3)).help("attribute: which component."),
            ParamSchema::toggle("descending", "Descending", false).help("Largest first (for distance: farthest first)."),
            ParamSchema::int("seed", "Seed", 0, Some(0), None).help("random: selects a different order."),
        ],
        2000,
    )
}

const SORT_KEYS: &str = "struct Params {
    axis: vec4f,
    point: vec4f,
    d: vec4u,
    key: u32,
    comp: u32,
    seed: u32,
    // bit 0: descending; 1: an `id` is bound
    flags: u32,
    n2: u32,
    pad0: u32,
    pad1: u32,
    pad2: u32,
};
@group(0) @binding(2) var<storage, read_write> keys: array<u32>;
@group(0) @binding(3) var<storage, read_write> vals: array<u32>;
@group(0) @binding(4) var<storage, read> P: array<vec4f>;
@group(0) @binding(5) var<storage, read> X: array<u32>;
@group(0) @binding(6) var<storage, read> ID: array<u32>;
";

const SORT_MAIN: &str = "if (i < params.n2) {
        var k = 0xffffffffu;
        if (i < hdr.count) {
            switch params.key {
                case 0u: { k = lsr_fkey(dot(P[i].xyz, params.axis.xyz)); }
                case 1u: { k = lsr_fkey(length(P[i].xyz - params.point.xyz)); }
                case 2u: { k = lsr_fkey(ld_X(i)[min(params.comp, 3u)]); }
                case 3u: {
                    var s = i;
                    if ((params.flags & 2u) != 0u) { s = ID[i]; }
                    k = lsr_hash(s ^ lsr_hash(params.seed));
                }
                default: { k = ~i; }
            }
            if ((params.flags & 1u) != 0u) { k = ~k; }
        }
        keys[i] = k;
        vals[i] = i;
    }";

pub struct Sort {
    keys: PointKernel,
    sorter: Sorter,
    mapped: Kernel,
    gather: Gather,
    dummy: wgpu::Buffer,
    /// Bound by the kernels; copied into the pooled output header.
    work: wgpu::Buffer,
}

pub fn create(device: &wgpu::Device) -> Box<dyn GeoOp> {
    use Bind::*;
    Box::new(Sort {
        keys: PointKernel::with_main(
            device,
            "pnt.sort.keys",
            &format!("{SORT_KEYS}{FKEY}{}", typed_access("X", "params.d", true)),
            &[ReadWrite, ReadWrite, Read, Read, Read],
            80,
            SORT_MAIN,
        ),
        sorter: Sorter::new(device),
        mapped: mapped_kernel(device),
        gather: Gather::new(device),
        dummy: device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pnt.sort.unused"),
            size: 256,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        }),
        work: kit::work_header(device),
    })
}

impl GeoOp for Sort {
    fn cook(&mut self, ctx: &mut GeoCtx<'_>) -> Result<(), String> {
        let Some(mut g) = ctx.take_input(0) else {
            ctx.output.clear();
            return Ok(());
        };
        if g.points() == 0 {
            *ctx.output = g;
            return Ok(());
        }
        if g.points() > MAX_SORT {
            return Err(format!("Sort handles at most {MAX_SORT} points"));
        }
        let p = ctx.params;
        let key = menu_index(KEYS, p.str("key"));
        let hdr_in = kit::header_of(&g)?;
        let pos = if key <= 1 {
            kit::readable(ctx, &g, names::P, AttrType::VEC3)?
        } else {
            self.dummy.clone()
        };
        let (x, d) = if key == 2 {
            let (b, ty) = kit::readable_any(ctx, &g, p.str("attribute"))?;
            (b, kit::desc(ty))
        } else {
            (self.dummy.clone(), [1, 1, 0, 0])
        };
        let id = g
            .point_typed(names::ID, AttrType::U32)
            .map(|a| a.ensure_gpu(ctx.queue, ctx.buffers).clone());
        let n = g.points();
        let (keys, vals) = self.sorter.size(ctx.device, ctx.queue, n);
        let mut u = Packer::<80>::new();
        u.vec4(unit(&p, "axis")).vec4(vec3(&p, "point"));
        for w in d {
            u.u32(w);
        }
        let flags = u32::from(p.bool("descending")) | (u32::from(id.is_some()) << 1);
        u.u32(key)
            .u32(p.i64("component").clamp(0, 3) as u32)
            .u32(kit::seed(&p))
            .u32(flags)
            .u32(self.sorter.n2());
        self.keys.write(ctx.queue, u.bytes());
        // The reordered attributes.
        let count = g.attrs(AttrClass::Point).len();
        if count > MAX_ATTRS {
            return Err(format!("more than {MAX_ATTRS} point attributes"));
        }
        let mut moves: [Option<(wgpu::Buffer, wgpu::Buffer, u32)>; MAX_ATTRS] = Default::default();
        for (k, slot) in moves.iter_mut().enumerate().take(count) {
            let a = g.attrs(AttrClass::Point)[k].clone();
            let src = a.ensure_gpu(ctx.queue, ctx.buffers).clone();
            let out = ctx.alloc(a.name_arc().clone(), a.ty(), n);
            *slot = Some((
                src,
                out.gpu_buffer().expect("on the GPU").clone(),
                a.ty().stride(),
            ));
            g.set_point(out);
        }
        let header = kit::new_header(ctx);
        let hdr = self.work.clone();
        let d = &self.dummy;
        let id_b = id.as_ref().unwrap_or(d);
        let device = ctx.device;
        let mut ps = pass(ctx.encoder);
        self.keys.dispatch_in(
            device,
            &mut ps,
            &hdr_in,
            &[&keys, &vals, &pos, &x, id_b],
            Work::Elements(self.sorter.n2()),
        );
        self.sorter.record(&mut ps, 32);
        self.mapped
            .dispatch_in(device, &mut ps, &[&hdr_in, &hdr], Work::Groups(1));
        let m = GatherMap {
            header: &hdr,
            map: &vals,
        };
        for (src, dst, stride) in moves.iter().flatten() {
            self.gather.record(device, &mut ps, m, *stride, src, dst);
        }
        drop(ps);
        ctx.encoder
            .copy_buffer_to_buffer(&hdr, 0, header.buffer(), 0, header::BYTES);
        if g.is_gpu_counted() {
            g.set_gpu_counted(n, header);
        } else {
            g.set_points(n, Some(header));
        }
        drop_prims(&mut g);
        *ctx.output = g;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_radix_kernels_are_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(RADIX)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(RADIX)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{e:?}"));
    }

    /// Sorts `keys` (padded with `u32::MAX`, index `i`) by their low `bits`
    /// on the GPU; returns the padded keys and indices.
    fn gpu_sort(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        sorter: &mut Sorter,
        keys: &[u32],
        bits: u32,
    ) -> (Vec<u32>, Vec<u32>) {
        let n = keys.len() as u32;
        let (kb, vb) = sorter.size(device, queue, n);
        let n2 = sorter.n2();
        let mut k = keys.to_vec();
        k.resize(n2 as usize, u32::MAX);
        let v: Vec<u32> = (0..n2).collect();
        let bytes = |w: &[u32]| w.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        queue.write_buffer(&kb, 0, &bytes(&k));
        queue.write_buffer(&vb, 0, &bytes(&v));
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut ps = pass(&mut encoder);
            sorter.record(&mut ps, bits);
        }
        queue.submit([encoder.finish()]);
        let read = |b: &wgpu::Buffer| -> Vec<u32> {
            let bytes =
                lsr_gpu::geo::readback::read_buffer_blocking(device, queue, b, u64::from(n2) * 4)
                    .expect("readback");
            bytes
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect()
        };
        (read(&kb), read(&vb))
    }

    /// The order the sort promises: by the low `bits` of the key (rounded
    /// up to a multiple of 8), then by index (padding included).
    fn cpu_sort(keys: &[u32], bits: u32) -> (Vec<u32>, Vec<u32>) {
        let n2 = Sorter::padded(keys.len() as u32) as usize;
        let mut k = keys.to_vec();
        k.resize(n2, u32::MAX);
        let bits = bits.clamp(1, 32).next_multiple_of(8);
        let mask = if bits >= 32 {
            u32::MAX
        } else {
            (1 << bits) - 1
        };
        let len = keys.len();
        let mut idx: Vec<u32> = (0..len as u32).collect();
        idx.sort_by_key(|&i| (k[i as usize] & mask, i));
        let mut vals = idx;
        vals.extend(len as u32..n2 as u32);
        let keys = vals.iter().map(|&i| k[i as usize]).collect();
        (keys, vals)
    }

    #[test]
    fn the_sort_orders_by_key_then_index() {
        let instance = lsr_gpu::primary_instance();
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        else {
            eprintln!("skipping: no GPU adapter");
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: lsr_gpu::required_limits(&adapter),
            ..Default::default()
        }))
        .expect("device");
        let mut sorter = Sorter::new(&device);
        let mut seed = 0x9e37_79b9u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        // Lengths around the tile, few distinct keys (long equal runs), all
        // bits, and keys above the sorted bits.
        for (len, spread, bits) in [
            (1usize, u32::MAX, 32),
            (5, 3, 32),
            (1000, 7, 32),
            (1024, u32::MAX, 32),
            (1025, 100, 32),
            (5000, u32::MAX, 32),
            (70_000, 1000, 32),
            (70_000, u32::MAX, 32),
            (70_000, u32::MAX, 17),
            (3000, u32::MAX, 4),
            // The scan at 2048 tiles (runs of 128 counts per thread).
            (2_000_000, u32::MAX, 32),
        ] {
            let mut keys: Vec<u32> = (0..len)
                .map(|_| {
                    if spread == u32::MAX {
                        next()
                    } else {
                        next() % spread
                    }
                })
                .collect();
            // Some real keys equal to the padding's.
            keys[len / 2] = u32::MAX;
            let gpu = gpu_sort(&device, &queue, &mut sorter, &keys, bits);
            compare(
                &gpu,
                &cpu_sort(&keys, bits),
                &format!("spread {spread}, {bits} bits"),
            );
        }
        // The grid's keys: hashes below the padded count, padding inside
        // `n` (a GPU-counted cloud whose count is below its capacity), only
        // log2(n2) bits sorted. The order must be the full 32-bit one.
        for n in [3000u32, 4096, 70_000] {
            let n2 = Sorter::padded(n);
            let mut keys: Vec<u32> = (0..n).map(|_| next() % n2).collect();
            keys[n as usize / 3] = n2 - 1;
            for k in &mut keys[n as usize * 9 / 10..] {
                *k = u32::MAX;
            }
            let gpu = gpu_sort(&device, &queue, &mut sorter, &keys, n2.trailing_zeros());
            compare(&gpu, &cpu_sort(&keys, 32), "grid keys");
        }
    }

    type Pairs = (Vec<u32>, Vec<u32>);

    fn compare(gpu: &Pairs, cpu: &Pairs, what: &str) {
        let len = cpu.0.len();
        let bad = (0..len).find(|&i| gpu.0[i] != cpu.0[i] || gpu.1[i] != cpu.1[i]);
        assert!(
            bad.is_none(),
            "{bad:?}: gpu {:?} cpu {:?}; {len} padded keys, {what}",
            bad.map(|i| (gpu.0[i], gpu.1[i])),
            bad.map(|i| (cpu.0[i], cpu.1[i])),
        );
    }
}
