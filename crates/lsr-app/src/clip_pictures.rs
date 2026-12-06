//! The Stage's clip pictures (FR-S2, PRD A96): a small picture of every
//! clip of the deck the Stage shows, for the clip grid.
//!
//! The show draws them (A78), as it draws the viewed node's picture: a
//! clip that has cooked since its picture was drawn is drawn again, a few
//! clips a frame, from the image the cook left. A clip that plays is
//! therefore live. Clips not shown do not cook, so one that has not played
//! is cooked a few times for a still, one clip a frame; a clip that passes
//! through an AI node gets no still, because a request there costs time or
//! money. All of it only while the Stage tab asks ([`ClipPictures::want`]).
//!
//! Nothing here waits (rule 1), and a steady frame creates no GPU object
//! (rule 2): one pipeline for all, and each clip keeps the bind groups of
//! the few pooled textures its image cycles among.

use std::collections::BTreeSet;

use lsr_core::graph::{Network, NodeId};
use lsr_core::registry::{OpFamily, Registry};
use lsr_gpu::engine::Engine;
use lsr_stage::Deck;

use crate::viewer::Picture;

/// A picture's width in pixels (a grid cell at twice its points); the
/// height follows the image's shape.
const WIDTH: u32 = 192;
/// Pictures drawn in one frame at most.
const DRAWS: usize = 2;
/// Cooks a clip gets for its still: what it shows may arrive late (a
/// movie's first frame, a shader still compiling).
const TRIES: u8 = 3;
/// Seconds between two of them.
const BETWEEN: f64 = 0.5;
/// Bind groups kept per clip: a node's image cycles among a few pooled
/// textures.
const BINDS: usize = 4;
/// Seconds after its last draw at which a clip lets go of its bind
/// groups, so that it keeps no pooled texture alive.
const IDLE: f64 = 1.0;
/// Nodes looked at upstream of a clip for an AI node.
const MAX_UPSTREAM: usize = 4096;

/// Straight alpha over near-black. 16 taps over a pixel's footprint: the
/// picture is a tenth of the image's width, and one tap would shimmer.
const SHADER: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;

struct V {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> V {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return V(vec4f(p * 2.0 - 1.0, 0.0, 1.0), vec2f(p.x, 1.0 - p.y));
}

@fragment
fn fs(v: V) -> @location(0) vec4f {
    let d = vec2f(dpdx(v.uv).x, dpdy(v.uv).y);
    var c = vec4f(0.0);
    for (var y = 0; y < 4; y++) {
        for (var x = 0; x < 4; x++) {
            let o = (vec2f(f32(x), f32(y)) + 0.5) / 4.0 - 0.5;
            c += textureSampleLevel(src, samp, v.uv + o * d, 0.0);
        }
    }
    c /= 16.0;
    return vec4f(mix(vec3f(0.06), c.rgb, clamp(c.a, 0.0, 1.0)), 1.0);
}
"#;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

#[derive(Debug)]
struct Renderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl Renderer {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lsr-clip-picture"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lsr-clip-picture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lsr-clip-picture"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lsr-clip-picture"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                targets: &[Some(FORMAT.into())],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lsr-clip-picture"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            pipeline,
            layout,
            sampler,
        }
    }
}

/// One clip source of the deck.
#[derive(Debug)]
struct Entry {
    source: NodeId,
    /// It may be cooked for a still: nothing upstream is an AI node.
    still: bool,
    /// Stills asked for so far; [`TRIES`] when no more are needed.
    tries: u8,
    /// The show's time at the last one.
    tried_at: f64,
    /// The source's cook count at the last frame (`None`: it has not
    /// cooked).
    seen: Option<u64>,
    /// It cooked again at the last frame without being asked to: it
    /// plays, and needs no still.
    live: bool,
    /// The cook count the picture was drawn at.
    drawn: Option<u64>,
    drawn_at: f64,
    picture: Option<(Picture, wgpu::TextureView)>,
    /// (the image's texture, its bind group), most recently used last.
    binds: Vec<(wgpu::Texture, wgpu::BindGroup)>,
}

impl Entry {
    fn new(source: NodeId, still: bool) -> Self {
        Self {
            source,
            still,
            tries: 0,
            tried_at: 0.0,
            seen: None,
            live: false,
            drawn: None,
            drawn_at: 0.0,
            picture: None,
            binds: Vec::with_capacity(BINDS),
        }
    }
}

/// Whether `source` or anything upstream of it is an AI node.
fn through_ai(net: &Network, reg: &Registry, source: NodeId) -> bool {
    let mut seen = BTreeSet::from([source]);
    let mut todo = vec![source];
    while let Some(id) = todo.pop() {
        let Some(node) = net.node(id) else { continue };
        if reg
            .get(&node.type_id)
            .is_some_and(|s| s.family == OpFamily::Ai)
        {
            return true;
        }
        for (_, from) in net.inputs_of(id) {
            if seen.insert(from.node) {
                if seen.len() > MAX_UPSTREAM {
                    // Too much to look through: no still, to be safe.
                    return true;
                }
                todo.push(from.node);
            }
        }
    }
    false
}

/// The picture's size for an image of `width` x `height`.
fn size_for(width: u32, height: u32) -> (u32, u32) {
    let h = (u64::from(WIDTH) * u64::from(height.max(1)) / u64::from(width.max(1))) as u32;
    (WIDTH, h.clamp(1, WIDTH * 4))
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct ClipPictures {
    wanted: bool,
    renderer: Option<Renderer>,
    /// The engine revision and the deck the entries were read at.
    read: Option<(u64, NodeId)>,
    entries: Vec<Entry>,
    /// Where the next frame starts looking for a picture to draw, a still
    /// to ask for and bind groups to let go.
    next_draw: usize,
    next_still: usize,
    next_idle: usize,
    /// The entry cooked for a still this frame.
    asked: Option<usize>,
}

impl ClipPictures {
    /// Whether pictures are made: the Stage tab is shown.
    pub fn want(&mut self, wanted: bool) {
        self.wanted = wanted;
    }

    /// Another network was loaded: node IDs start again there, so no
    /// picture, cook count or still belongs to its clips.
    pub fn forget_network(&mut self) {
        self.read = None;
        self.entries.clear();
        (self.next_draw, self.next_still, self.next_idle) = (0, 0, 0);
        self.asked = None;
    }

    /// The cook count the picture of the clip whose source is `source` was
    /// last drawn at.
    #[cfg(test)]
    pub fn drawn(&self, source: NodeId) -> Option<u64> {
        self.entries.iter().find(|e| e.source == source)?.drawn
    }

    /// A clip still waits for a still: the show must not sleep.
    pub fn waiting(&self) -> bool {
        self.wanted
            && self
                .entries
                .iter()
                .any(|e| e.still && !e.live && e.tries < TRIES)
    }

    /// Reads the deck's clips again when the network or the deck changed.
    /// A clip that stays keeps its picture; after an edit it gets one more
    /// still, as the edit may have been to it.
    fn read(&mut self, engine: &Engine, deck: Option<&Deck>) {
        let now = deck.map(|d| (engine.revision(), d.mixer));
        if self.read == now {
            return;
        }
        self.read = now;
        let mut old = std::mem::take(&mut self.entries);
        for clip in deck.iter().flat_map(|d| &d.layers).flat_map(|l| &l.clips) {
            if self.entries.iter().any(|e| e.source == clip.source) {
                continue;
            }
            let still = !through_ai(engine.network(), engine.registry(), clip.source);
            let entry = match old.iter().position(|e| e.source == clip.source) {
                Some(i) => {
                    let mut e = old.swap_remove(i);
                    e.still = still;
                    e.tries = e.tries.min(TRIES - 1);
                    e
                }
                None => {
                    let mut e = Entry::new(clip.source, still);
                    // What it cooked before now is not it playing.
                    e.seen = engine.stat(clip.source).map(|s| s.cooks);
                    e
                }
            };
            self.entries.push(entry);
        }
        (self.next_draw, self.next_still, self.next_idle) = (0, 0, 0);
        self.asked = None;
    }

    /// Before the cook: the clip to cook this frame for a still, if any.
    /// `deck` is the deck the Stage shows, in the engine's network.
    pub fn still(&mut self, engine: &Engine, deck: Option<&Deck>, time: f64) -> Option<NodeId> {
        self.read(engine, deck);
        self.asked = None;
        if !self.wanted {
            return None;
        }
        let n = self.entries.len();
        for k in 0..n {
            let i = (self.next_still + k) % n;
            let e = &mut self.entries[i];
            if !e.still || e.live || e.tries >= TRIES {
                continue;
            }
            if e.tries > 0 && (time - e.tried_at).abs() < BETWEEN {
                continue;
            }
            e.tries += 1;
            e.tried_at = time;
            self.asked = Some(i);
            self.next_still = (i + 1) % n;
            return Some(e.source);
        }
        None
    }

    /// After the cook: draws the pictures of clips that have cooked since
    /// theirs was drawn, [`DRAWS`] at most, and refills `out` with every
    /// picture there is. Creates GPU objects only for a clip's first
    /// pictures and when its image changes size.
    pub fn frame(&mut self, engine: &Engine, time: f64, out: &mut Vec<(NodeId, Picture)>) {
        out.clear();
        let asked = self.asked.take();
        for (i, e) in self.entries.iter_mut().enumerate() {
            let cooks = engine.stat(e.source).map(|s| s.cooks);
            // A first cook is not playing: every clip cooks once when a
            // project opens, before its layer is there to say what it reads.
            e.live = e.seen.is_some() && cooks != e.seen && asked != Some(i);
            e.seen = cooks;
            if e.live {
                // What it shows is its picture: no still after it stops.
                e.tries = TRIES;
            }
        }
        if !self.wanted {
            // Nothing is drawn: no pooled texture is kept alive for it.
            for e in &mut self.entries {
                e.binds.clear();
            }
            return;
        }
        let (device, queue) = (engine.device(), engine.queue());
        let n = self.entries.len();
        let mut encoder: Option<wgpu::CommandEncoder> = None;
        let mut drawn = 0;
        for k in 0..n {
            let i = (self.next_draw + k) % n;
            let e = &mut self.entries[i];
            let Some(cooks) = e.seen else {
                continue;
            };
            if e.drawn == Some(cooks) {
                continue;
            }
            let Some(image) = engine.result(e.source) else {
                continue;
            };
            let renderer = self.renderer.get_or_insert_with(|| Renderer::new(device));
            let from = (image.width(), image.height(), image.format());
            let size = size_for(from.0, from.1);
            if e.picture
                .as_ref()
                .is_none_or(|(p, _)| (p.texture.width(), p.texture.height()) != size)
            {
                let texture = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("lsr-clip-picture"),
                    size: wgpu::Extent3d {
                        width: size.0,
                        height: size.1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let view = texture.create_view(&Default::default());
                let picture = Picture {
                    texture,
                    generation: crate::viewer::next_generation(),
                    source: from,
                };
                e.picture = Some((picture, view));
            }
            let (picture, view) = e.picture.as_mut().expect("made above");
            picture.source = from;
            match e.binds.iter().position(|(t, _)| t == image) {
                Some(at) => {
                    let hit = e.binds.remove(at);
                    e.binds.push(hit);
                }
                None => {
                    // An image of another size: the old ones are gone
                    // from the pool, and must not be kept alive here.
                    e.binds.retain(|(t, _)| t.size() == image.size());
                    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &renderer.layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(
                                    &image.create_view(&Default::default()),
                                ),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Sampler(&renderer.sampler),
                            },
                        ],
                    });
                    if e.binds.len() == BINDS {
                        e.binds.remove(0);
                    }
                    e.binds.push((image.clone(), bind));
                }
            }
            let encoder = encoder.get_or_insert_with(|| {
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("lsr-clip-pictures"),
                })
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("lsr-clip-picture"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&renderer.pipeline);
                pass.set_bind_group(0, &e.binds.last().expect("pushed").1, &[]);
                pass.draw(0..3, 0..1);
            }
            e.drawn = Some(cooks);
            e.drawn_at = time;
            drawn += 1;
            self.next_draw = (i + 1) % n;
            if drawn == DRAWS {
                break;
            }
        }
        if let Some(encoder) = encoder {
            queue.submit([encoder.finish()]);
        }
        // One clip a frame: one that has stopped cooking keeps no pooled
        // texture alive through its bind groups.
        if n > 0 {
            let e = &mut self.entries[self.next_idle % n];
            if !e.binds.is_empty() && (time - e.drawn_at).abs() > IDLE {
                e.binds.clear();
            }
            self.next_idle = (self.next_idle + 1) % n;
        }
        out.extend(
            self.entries
                .iter()
                .filter_map(|e| Some((e.source, e.picture.as_ref()?.0.clone()))),
        );
    }
}

/// A clip's picture as egui has it.
#[derive(Debug)]
struct Thumb {
    /// The clip's source in the cooked network.
    node: NodeId,
    /// The [`Picture::generation`] egui was given.
    generation: u64,
    id: egui::TextureId,
    size: egui::Vec2,
}

/// The editor's side: the clips' pictures as egui has them.
#[derive(Debug, Default)]
pub struct ClipThumbs {
    shown: Vec<Thumb>,
    /// Pictures that went at the last call: the frame drawn since may
    /// still have painted them, so egui gets them back one call later.
    gone: Vec<egui::TextureId>,
}

impl ClipThumbs {
    /// Hands the show's pictures to egui: each once, as the show draws
    /// into the same texture from then on. Pictures of clips that are gone
    /// are given back at the next call.
    pub fn follow(
        &mut self,
        device: &wgpu::Device,
        renderer: &mut eframe::egui_wgpu::Renderer,
        pictures: &[(NodeId, Picture)],
    ) {
        for id in self.gone.drain(..) {
            renderer.free_texture(&id);
        }
        // The steady case: the same pictures, nothing to do.
        if pictures.len() == self.shown.len()
            && pictures
                .iter()
                .zip(&self.shown)
                .all(|(p, s)| p.0 == s.node && p.1.generation == s.generation)
        {
            return;
        }
        let mut old = std::mem::take(&mut self.shown);
        for (node, picture) in pictures {
            let generation = picture.generation;
            let id = match old
                .iter()
                .position(|s| s.node == *node && s.generation == generation)
            {
                Some(i) => old.swap_remove(i).id,
                None => {
                    let view = picture.texture.create_view(&Default::default());
                    renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear)
                }
            };
            let texture = &picture.texture;
            self.shown.push(Thumb {
                node: *node,
                generation,
                id,
                size: egui::vec2(texture.width() as f32, texture.height() as f32),
            });
        }
        self.gone.extend(old.into_iter().map(|thumb| thumb.id));
    }

    /// The picture of the clip whose source is `node` in the cooked
    /// network, and its size in pixels.
    pub fn get(&self, node: NodeId) -> Option<(egui::TextureId, egui::Vec2)> {
        self.shown
            .iter()
            .find(|s| s.node == node)
            .map(|s| (s.id, s.size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_keeps_the_images_shape() {
        assert_eq!(size_for(1920, 1080), (192, 108));
        assert_eq!(size_for(1080, 1920), (192, 341));
        assert_eq!(size_for(4096, 16), (192, 1));
        assert_eq!(size_for(16, 4096), (192, 768));
        assert_eq!(size_for(0, 0), (192, 192));
    }
}
