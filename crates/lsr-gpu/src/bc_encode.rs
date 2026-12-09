//! Block compression on the GPU for HAP recording (FR-S10, PRD A51): an
//! image into BC1 (HAP), BC3 (HAP Alpha) or scaled YCoCg in BC3 (HAP Q),
//! one compute invocation per 4×4 block, laid out as HAP stores them:
//! blocks left to right, rows of blocks top to bottom.
//!
//! The colour endpoints follow the block's principal axis, inset by a
//! sixteenth of their range, then one least-squares pass refits them to
//! the chosen indices and is kept where it lowers the error. Alpha (and HAP
//! Q's luma) uses the eight-value mode between the block's extremes.
//! Values are clamped to 0 to 1 first: HAP is an 8-bit codec.
//!
//! Nothing here allocates per frame once a texture has been seen (rule 2):
//! bind groups are kept for the last few textures, as pooled textures
//! cycle among a few.

/// What the blocks hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockFormat {
    /// RGB in BC1 (HAP): 8 bytes a block.
    Bc1,
    /// RGBA in BC3 (HAP Alpha): 16 bytes a block.
    Bc3,
    /// Scaled YCoCg in BC3 (HAP Q): 16 bytes a block.
    YCoCgBc3,
}

impl BlockFormat {
    /// The format of a HAP movie with this sample description fourcc
    /// (`Hap1`, `Hap5`, `HapY`), if this encoder writes it.
    pub fn from_fourcc(fourcc: [u8; 4]) -> Option<Self> {
        match &fourcc {
            b"Hap1" => Some(Self::Bc1),
            b"Hap5" => Some(Self::Bc3),
            b"HapY" => Some(Self::YCoCgBc3),
            _ => None,
        }
    }

    /// Bytes a 4×4 block.
    pub fn block_bytes(self) -> u32 {
        match self {
            Self::Bc1 => 8,
            Self::Bc3 | Self::YCoCgBc3 => 16,
        }
    }

    fn mode(self) -> u32 {
        match self {
            Self::Bc1 => 0,
            Self::Bc3 => 1,
            Self::YCoCgBc3 => 2,
        }
    }

    /// Bytes the blocks of a `width` × `height` image take.
    pub fn bytes(self, width: u32, height: u32) -> u64 {
        u64::from(width.div_ceil(4)) * u64::from(height.div_ceil(4)) * u64::from(self.block_bytes())
    }
}

const SHADER: &str = r"
struct Params { blocks_x: u32, blocks_y: u32, mode: u32, pad: u32 };
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> blocks: array<u32>;
@group(0) @binding(2) var<uniform> p: Params;

var<private> px: array<vec3f, 16>;
var<private> alpha: array<f32, 16>;

// A texel clamped to the image and to 0..1, in 0..255.
fn texel(x: i32, y: i32) -> vec4f {
    let size = vec2i(textureDimensions(src));
    let c = textureLoad(src, clamp(vec2i(x, y), vec2i(0), size - 1), 0);
    return clamp(c, vec4f(0.0), vec4f(1.0)) * 255.0;
}

fn to565(c: vec3f) -> u32 {
    let q = vec3u(round(clamp(c, vec3f(0.0), vec3f(255.0)) * vec3f(31.0, 63.0, 31.0) / 255.0));
    return (q.x << 11u) | (q.y << 5u) | q.z;
}

// As decoders expand 5:6:5 (bit replication).
fn from565(c: u32) -> vec3f {
    let r = (c >> 11u) & 31u;
    let g = (c >> 5u) & 63u;
    let b = c & 31u;
    return vec3f(f32((r << 3u) | (r >> 2u)), f32((g << 2u) | (g >> 4u)), f32((b << 3u) | (b >> 2u)));
}

// The four-colour palette as decoders build it (integer division).
fn palette(c0: u32, c1: u32) -> array<vec3f, 4> {
    let a = vec3u(from565(c0));
    let b = vec3u(from565(c1));
    return array<vec3f, 4>(
        vec3f(a), vec3f(b), vec3f((2u * a + b) / 3u), vec3f((a + 2u * b) / 3u));
}

fn dist(a: vec3f, b: vec3f) -> f32 {
    let d = a - b;
    return dot(d, d);
}

struct Fit { bits: u32, err: f32 };

// Indices for endpoints c0, c1 (16 × 2 bits) and the error they give.
fn indices(c0: u32, c1: u32) -> Fit {
    let pal = palette(c0, c1);
    var bits = 0u;
    var err = 0.0;
    for (var i = 0u; i < 16u; i++) {
        var best = 0u;
        var bd = dist(px[i], pal[0]);
        for (var k = 1u; k < 4u; k++) {
            let d = dist(px[i], pal[k]);
            if d < bd { bd = d; best = k; }
        }
        bits |= best << (2u * i);
        err += bd;
    }
    return Fit(bits, err);
}

// Endpoints refitted to `bits` by least squares (weights 1, 0, 2/3, 1/3
// of c0 for indices 0..3).
fn refit(bits: u32, c0: vec3f, c1: vec3f) -> array<vec3f, 2> {
    var aa = 0.0; var bb = 0.0; var ab = 0.0;
    var ax = vec3f(0.0); var bx = vec3f(0.0);
    for (var i = 0u; i < 16u; i++) {
        let k = (bits >> (2u * i)) & 3u;
        var w = 1.0;
        if k == 1u { w = 0.0; } else if k == 2u { w = 2.0 / 3.0; } else if k == 3u { w = 1.0 / 3.0; }
        let v = 1.0 - w;
        aa += w * w; bb += v * v; ab += w * v;
        ax += w * px[i]; bx += v * px[i];
    }
    let det = aa * bb - ab * ab;
    if abs(det) < 1e-6 { return array<vec3f, 2>(c0, c1); }
    let e0 = (ax * bb - bx * ab) / det;
    let e1 = (bx * aa - ax * ab) / det;
    return array<vec3f, 2>(clamp(e0, vec3f(0.0), vec3f(255.0)), clamp(e1, vec3f(0.0), vec3f(255.0)));
}

// The colour block of `px`: (c0 | c1 << 16, indices), four-colour mode
// (c0 > c1, or both equal with every index 0).
fn colour_block() -> vec2u {
    var mean = vec3f(0.0);
    var lo = vec3f(255.0); var hi = vec3f(0.0);
    for (var i = 0u; i < 16u; i++) { mean += px[i]; lo = min(lo, px[i]); hi = max(hi, px[i]); }
    mean /= 16.0;
    // Covariance, then the principal axis by power iteration.
    var cxx = 0.0; var cxy = 0.0; var cxz = 0.0; var cyy = 0.0; var cyz = 0.0; var czz = 0.0;
    for (var i = 0u; i < 16u; i++) {
        let d = px[i] - mean;
        cxx += d.x * d.x; cxy += d.x * d.y; cxz += d.x * d.z;
        cyy += d.y * d.y; cyz += d.y * d.z; czz += d.z * d.z;
    }
    var axis = hi - lo;
    if dot(axis, axis) < 1e-6 { axis = vec3f(1.0); }
    for (var k = 0; k < 8; k++) {
        let n = vec3f(
            cxx * axis.x + cxy * axis.y + cxz * axis.z,
            cxy * axis.x + cyy * axis.y + cyz * axis.z,
            cxz * axis.x + cyz * axis.y + czz * axis.z);
        let len = length(n);
        if len < 1e-6 { break; }
        axis = n / len;
    }
    axis = normalize(axis);
    var tmin = 1e9; var tmax = -1e9;
    for (var i = 0u; i < 16u; i++) {
        let t = dot(px[i] - mean, axis);
        tmin = min(tmin, t); tmax = max(tmax, t);
    }
    let inset = (tmax - tmin) / 16.0;
    var e0 = mean + axis * (tmax - inset);
    var e1 = mean + axis * (tmin + inset);
    var c0 = to565(e0); var c1 = to565(e1);
    var r = indices(c0, c1);
    // One least-squares refit, kept where it is better.
    let fit = refit(r.bits, e0, e1);
    let f0 = to565(fit[0]); let f1 = to565(fit[1]);
    let rf = indices(f0, f1);
    if rf.err < r.err { c0 = f0; c1 = f1; r = rf; }
    var bits = r.bits;
    if c0 == c1 {
        return vec2u(c0 | (c1 << 16u), 0u);
    }
    if c0 < c1 {
        // Swap the endpoints: index 0 <-> 1 and 2 <-> 3.
        let t = c0; c0 = c1; c1 = t;
        bits ^= 0x55555555u;
    }
    return vec2u(c0 | (c1 << 16u), bits);
}

// The eight-value alpha block of `alpha` (BC3's first half).
fn alpha_block() -> vec2u {
    var lo = 255.0; var hi = 0.0;
    for (var i = 0u; i < 16u; i++) { lo = min(lo, alpha[i]); hi = max(hi, alpha[i]); }
    let a0 = u32(round(hi));
    let a1 = u32(round(lo));
    var low = 0u; var high = 0u;
    if a0 > a1 {
        var pal: array<f32, 8>;
        pal[0] = f32(a0); pal[1] = f32(a1);
        for (var k = 1u; k < 7u; k++) { pal[k + 1u] = f32(((7u - k) * a0 + k * a1) / 7u); }
        for (var i = 0u; i < 16u; i++) {
            var best = 0u;
            var bd = abs(alpha[i] - pal[0]);
            for (var k = 1u; k < 8u; k++) {
                let d = abs(alpha[i] - pal[k]);
                if d < bd { bd = d; best = k; }
            }
            let at = 3u * i;
            if at < 32u { low |= best << at; }
            if at + 3u > 32u {
                if at >= 32u { high |= best << (at - 32u); } else { high |= best >> (32u - at); }
            }
        }
    }
    return vec2u(a0 | (a1 << 8u) | ((low & 0xffffu) << 16u), (low >> 16u) | (high << 16u));
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= p.blocks_x || id.y >= p.blocks_y { return; }
    let x0 = i32(id.x * 4u);
    let y0 = i32(id.y * 4u);
    var chroma = 0.0;
    for (var i = 0; i < 16; i++) {
        let c = texel(x0 + i % 4, y0 + i / 4);
        if p.mode == 2u {
            // Y, Co, Cg (offset by 128 when stored), in 0..255.
            let y = (c.r + 2.0 * c.g + c.b) / 4.0;
            let co = (c.r - c.b) / 2.0;
            let cg = (-c.r + 2.0 * c.g - c.b) / 4.0;
            px[i] = vec3f(co, cg, 0.0);
            alpha[i] = y;
            chroma = max(chroma, max(abs(co), abs(cg)));
        } else {
            px[i] = c.rgb;
            alpha[i] = c.a;
        }
    }
    if p.mode == 2u {
        // HAP Q's scale: chroma times 1, 2 or 4, stored in blue as
        // (scale - 1) × 8.
        var scale = 1.0;
        if chroma < 31.5 { scale = 4.0; } else if chroma < 63.5 { scale = 2.0; }
        for (var i = 0u; i < 16u; i++) {
            px[i] = vec3f(px[i].xy * scale + 128.0, (scale - 1.0) * 8.0);
        }
    }
    let block = id.y * p.blocks_x + id.x;
    let colour = colour_block();
    if p.mode == 0u {
        blocks[block * 2u] = colour.x;
        blocks[block * 2u + 1u] = colour.y;
    } else {
        let a = alpha_block();
        blocks[block * 4u] = a.x;
        blocks[block * 4u + 1u] = a.y;
        blocks[block * 4u + 2u] = colour.x;
        blocks[block * 4u + 3u] = colour.y;
    }
}
";

/// Bind groups kept, one per texture seen most recently: as many as a
/// full-screen pass keeps, since pooled textures cycle among a few.
const CACHE: usize = 8;

/// Compresses images of one size into blocks in a buffer of its own.
pub struct BlockEncoder {
    format: BlockFormat,
    blocks: (u32, u32),
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    out: wgpu::Buffer,
    params: wgpu::Buffer,
    binds: Vec<(wgpu::Texture, wgpu::BindGroup)>,
}

impl std::fmt::Debug for BlockEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockEncoder")
            .field("format", &self.format)
            .field("blocks", &self.blocks)
            .finish_non_exhaustive()
    }
}

impl BlockEncoder {
    /// For `width` × `height` images; compiles the shader.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: BlockFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lsr-bc-encode"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lsr-bc-encode"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lsr-bc-encode"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("lsr-bc-encode"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
        let blocks = (width.div_ceil(4).max(1), height.div_ceil(4).max(1));
        let out = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lsr-bc-encode"),
            size: format.bytes(width.max(1), height.max(1)),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lsr-bc-encode"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut bytes = [0u8; 16];
        for (i, v) in [blocks.0, blocks.1, format.mode(), 0].iter().enumerate() {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        queue.write_buffer(&params, 0, &bytes);
        Self {
            format,
            blocks,
            pipeline,
            layout,
            out,
            params,
            binds: Vec::with_capacity(CACHE),
        }
    }

    pub fn format(&self) -> BlockFormat {
        self.format
    }

    /// Blocks across and down.
    pub fn blocks(&self) -> (u32, u32) {
        self.blocks
    }

    /// The buffer the blocks are written to, [`BlockFormat::bytes`] long.
    pub fn output(&self) -> &wgpu::Buffer {
        &self.out
    }

    /// Records the compression of `texture` (of the size given at
    /// [`Self::new`]) into [`Self::output`].
    pub fn record(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
    ) {
        let at = match self.binds.iter().position(|(t, _)| t == texture) {
            Some(i) => i,
            None => {
                if self.binds.len() == CACHE {
                    self.binds.remove(0);
                }
                let view = texture.create_view(&Default::default());
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("lsr-bc-encode"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: self.out.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: self.params.as_entire_binding(),
                        },
                    ],
                });
                self.binds.push((texture.clone(), bind));
                self.binds.len() - 1
            }
        };
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("lsr-bc-encode"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binds[at].1, &[]);
        pass.dispatch_workgroups(self.blocks.0.div_ceil(8), self.blocks.1.div_ceil(8), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compressor_is_valid_wgsl() {
        let module = naga::front::wgsl::parse_str(SHADER)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(SHADER)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::default(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{e:?}"));
    }

    #[test]
    fn sizes_and_fourccs() {
        assert_eq!(BlockFormat::Bc1.bytes(1920, 1080), 480 * 270 * 8);
        assert_eq!(BlockFormat::YCoCgBc3.bytes(101, 57), 26 * 15 * 16);
        assert_eq!(BlockFormat::from_fourcc(*b"Hap1"), Some(BlockFormat::Bc1));
        assert_eq!(BlockFormat::from_fourcc(*b"Hap5"), Some(BlockFormat::Bc3));
        assert_eq!(
            BlockFormat::from_fourcc(*b"HapY"),
            Some(BlockFormat::YCoCgBc3)
        );
        assert_eq!(BlockFormat::from_fourcc(*b"Hap7"), None);
    }
}
