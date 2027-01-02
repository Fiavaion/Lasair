//! The show's side of the output windows (PRD A78, `output_windows.rs`):
//! after each cook it draws every window node's image, stretched over its
//! window, into the window's own surface and presents it. No editor frame
//! is involved, so the audience's picture keeps moving while the editor's
//! thread is busy.
//!
//! **Pacing.** The first window presents in step with its display (vsync)
//! and so paces the show: the frame that follows starts when that display
//! has taken the picture. A window on a slower display presents without
//! waiting, or its display would hold every frame back to its own rate.
//! One on a display as fast or faster presents in step too, which costs
//! no time (its display takes pictures as fast as they come) and keeps
//! the first window steady: measured on a 120 Hz display, a second window
//! presenting out of step pulled the first down to about 100 frames a
//! second, and in step both held 120. With no window, or while the first
//! is covered, the show keeps its beat by timer, at the main display's
//! rate.
//!
//! A window that nothing cooked for is not presented again: it keeps
//! showing its last picture, and an idle show stays idle.
//!
//! **Bit depth** (FR-S6, PRD A112). A window's surface follows its image:
//! 8 bits for an 8-bit project's, 10 bits for a 16-bit project's (values
//! clamped to 0 to 1, as in 8 bits, without the banding), and with the
//! Window node's HDR on, 16-bit float in extended sRGB, where values above
//! 1 are brighter than white on a display with headroom (EDR). Each falls
//! back to the nearest the surface offers ([`pick`]); the report says
//! what a window got.
//!
//! **HDR on Windows** (PRD A123). DirectX 12 offers extended sRGB only
//! with linear values (scRGB), and there 1 is a fixed 80 nits, not the
//! display's white. The window's shader undoes the sRGB curve and scales
//! by the white Windows uses for its other windows ([`white_of`]), so 1
//! looks as in SDR there too. The white is asked for when the surface is
//! configured and when the window is placed, not every frame: the system
//! walks all displays to answer.

use std::time::{Duration, Instant};

use lsr_core::graph::NodeId;
use lsr_gpu::engine::Engine;

use crate::output_windows::{OutputHub, Place, ToShow};

/// One output window as of the last frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputWindow {
    pub node: NodeId,
    /// How many pictures the show has presented to it.
    pub presents: u64,
    /// Its size in pixels.
    pub size: (u32, u32),
    /// What its surface holds.
    pub picture: Picture,
}

/// What a window's surface holds (PRD A112).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Picture {
    /// 8 bits a channel.
    #[default]
    Eight,
    /// 10 bits a channel (16 where the surface has no 10-bit format),
    /// 0 to 1.
    Ten,
    /// 16-bit float in extended sRGB (linear on Windows): above 1 is
    /// brighter than white on a display with headroom.
    Hdr,
}

impl Picture {
    /// For the Outputs tab.
    pub fn label(self) -> &'static str {
        match self {
            Self::Eight => "8-bit",
            Self::Ten => "10-bit",
            Self::Hdr => "HDR (16-bit float, extended sRGB)",
        }
    }
}

/// The picture a window wants for an image of `format` (`None`: no image
/// this frame, so what it has) and its node's HDR switch.
fn wanted(format: Option<wgpu::TextureFormat>, hdr: bool, now: Picture) -> Picture {
    match format {
        None => now,
        Some(wgpu::TextureFormat::Rgba16Float) if hdr => Picture::Hdr,
        Some(wgpu::TextureFormat::Rgba16Float) => Picture::Ten,
        Some(_) => Picture::Eight,
    }
}

/// The surface format and colour space nearest to `want` that the surface
/// offers, and the picture they give: HDR falls back to 10 bits, 10 bits
/// to 8.
fn pick(
    caps: &wgpu::SurfaceCapabilities,
    want: Picture,
) -> Option<(wgpu::TextureFormat, wgpu::SurfaceColorSpace, Picture)> {
    use wgpu::{SurfaceColorSpace as Space, SurfaceColorSpaces as Spaces, TextureFormat as F};
    let has = |format, space| caps.color_spaces(format).contains(space);
    if want == Picture::Hdr && has(F::Rgba16Float, Spaces::EXTENDED_SRGB) {
        return Some((F::Rgba16Float, Space::ExtendedSrgb, Picture::Hdr));
    }
    if want == Picture::Hdr && has(F::Rgba16Float, Spaces::EXTENDED_SRGB_LINEAR) {
        return Some((F::Rgba16Float, Space::ExtendedSrgbLinear, Picture::Hdr));
    }
    if want != Picture::Eight {
        for format in [F::Rgb10a2Unorm, F::Rgba16Float] {
            if has(format, Spaces::SRGB) {
                return Some((format, Space::Srgb, Picture::Ten));
            }
        }
    }
    pick_format(&caps.formats).map(|f| (f, Space::Auto, Picture::Eight))
}

/// What a linear surface's values are multiplied by, so that 1 is the
/// white of the display's other windows: 1 is 80 nits while the display is
/// in HDR mode, and its white already while it is not (or when the system
/// does not say).
fn white_of(display: &wgpu::DisplayHdrInfo) -> f32 {
    let hdr = display
        .coarse
        .as_ref()
        .and_then(|c| c.high_dynamic_range)
        .unwrap_or(false);
    let nits = display.luminance.as_ref().and_then(|l| l.sdr_white_nits);
    match nits {
        Some(nits) if hdr => nits / 80.0,
        _ => 1.0,
    }
}

/// The output windows as of the last frame.
#[derive(Debug, Default)]
pub struct OutputsReport {
    pub windows: Vec<OutputWindow>,
    /// The first window paced the frame by its display.
    pub paced: bool,
    /// The frame's wait for a picture to draw into, in milliseconds: the
    /// first window's (in step with its display, the wait that paces the
    /// show) and the other windows' together.
    pub acquire_first_ms: f32,
    pub acquire_rest_ms: f32,
    /// Drawing the windows' pictures (the commands and their submit) and
    /// handing them over, in milliseconds.
    pub draw_ms: f32,
    pub present_ms: f32,
    /// Waiting at the windows for the editor's thread: for the turn on
    /// the device after a display's wait, or to configure a surface
    /// (`lsr_gpu::gate`). Not part of the waits above.
    pub turn_ms: f32,
}

/// Where a frame's time at the windows went, in milliseconds.
#[derive(Default)]
struct Spent {
    acquire: f32,
    draw: f32,
    present: f32,
    turn: f32,
}

fn ms(from: Instant, to: Instant) -> f32 {
    ((to - from).as_secs_f64() * 1e3) as f32
}

impl OutputsReport {
    /// Pictures presented to all the windows together.
    pub fn presents(&self) -> u64 {
        self.windows.iter().map(|w| w.presents).sum()
    }
}

const SHADER: &str = r"
struct VsOut { @builtin(position) pos: vec4f, @location(0) uv: vec2f };

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    // One triangle covering the window; uv (0,0) is the top-left texel.
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    var out: VsOut;
    out.pos = vec4f(p * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
    out.uv = p;
    return out;
}

@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var image: texture_2d<f32>;
// x: see `white_of`. Only `fs_linear` reads it.
@group(0) @binding(2) var<uniform> white: vec4f;

// Projectors show colour only: alpha is ignored. Below 0 is black (an
// HDR surface would show it as colours outside sRGB); above 1 is kept for
// an HDR surface, and clamped by the others.
@fragment
fn fs(v: VsOut) -> @location(0) vec4f {
    return vec4f(max(textureSample(image, samp, v.uv).rgb, vec3f(0.0)), 1.0);
}

// For a surface with linear values: the sRGB curve undone, going on above
// 1 as extended sRGB does.
@fragment
fn fs_linear(v: VsOut) -> @location(0) vec4f {
    let c = max(textureSample(image, samp, v.uv).rgb, vec3f(0.0));
    let linear = select(pow((c + 0.055) / 1.055, vec3f(2.4)), c / 12.92, c <= vec3f(0.04045));
    return vec4f(linear * white.x, 1.0);
}
";

/// What every window's pass shares.
struct Blit {
    module: wgpu::ShaderModule,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl Blit {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lsr-output"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("lsr-output"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lsr-output"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            module,
            layout,
            sampler,
        }
    }

    /// A window's [`white_of`] for the shader, not written yet.
    fn white(&self, device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lsr-output"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn bind(
        &self,
        device: &wgpu::Device,
        image: &wgpu::Texture,
        white: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let view = image.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("lsr-output"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: white.as_entire_binding(),
                },
            ],
        })
    }

    fn pipeline(
        &self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        space: wgpu::SurfaceColorSpace,
    ) -> wgpu::RenderPipeline {
        let entry = match space {
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear => "fs_linear",
            _ => "fs",
        };
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lsr-output"),
            bind_group_layouts: &[Some(&self.layout)],
            immediate_size: 0,
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("lsr-output"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &self.module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        })
    }
}

/// The surface format for a window: 8 bits a channel without an sRGB
/// transfer, as the editor's own windows have, so a picture looks the same
/// in an output as in the viewer. Failing that, the surface's first.
fn pick_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat::{Bgra8Unorm, Rgba8Unorm};
    formats
        .iter()
        .copied()
        .find(|f| matches!(f, Bgra8Unorm | Rgba8Unorm))
        .or_else(|| formats.first().copied())
}

/// How a window that must not hold the frame up presents: the newest
/// picture at the display's next refresh if the surface can, else at once,
/// else in step after all.
fn no_wait_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    use wgpu::PresentMode::{Fifo, Immediate, Mailbox};
    [Mailbox, Immediate]
        .into_iter()
        .find(|m| modes.contains(m))
        .unwrap_or(Fifo)
}

/// How a window other than the first presents (see the module docs):
/// without waiting (`no_wait`) only if its display is slower than the
/// first window's by more than 1% (59.94 Hz beside 60 is the same rate).
/// A rate that is not known counts as the same.
fn follower_mode(
    no_wait: wgpu::PresentMode,
    own_mhz: Option<u32>,
    pacer_mhz: Option<u32>,
) -> wgpu::PresentMode {
    match (own_mhz, pacer_mhz) {
        (Some(own), Some(pacer)) if u64::from(own) * 100 < u64::from(pacer) * 99 => no_wait,
        _ => wgpu::PresentMode::Fifo,
    }
}

/// The timer's period for a display of `mhz` millihertz: its refresh
/// time, within 24 to 240 Hz; 60 Hz when the rate is not known.
fn period(mhz: Option<u32>) -> Duration {
    let hz = mhz.map_or(60.0, |m| (f64::from(m) / 1000.0).clamp(24.0, 240.0));
    Duration::from_secs_f64(1.0 / hz)
}

/// How long a surface that could not be configured is left alone.
const RETRY: Duration = Duration::from_millis(500);

/// How long a configure waits for the editor to finish painting a frame
/// before it is put off (`lsr_gpu::gate`). A frame of the editor's is
/// painted within one or two refreshes of its display.
const PATIENCE: Duration = Duration::from_millis(100);

/// What a window is to show this frame.
struct Shown<'a> {
    /// The node's image, if it has one.
    image: Option<&'a wgpu::Texture>,
    mode: wgpu::PresentMode,
    /// Something cooked: there is a new picture.
    cooked: bool,
}

/// One window's surface.
struct Out {
    node: NodeId,
    surface: wgpu::Surface<'static>,
    adapter: wgpu::Adapter,
    caps: wgpu::SurfaceCapabilities,
    format: wgpu::TextureFormat,
    space: wgpu::SurfaceColorSpace,
    /// The picture asked for, and the one the surface gives ([`pick`]).
    want: Picture,
    picture: Picture,
    /// See [`no_wait_mode`].
    no_wait: wgpu::PresentMode,
    pipeline: wgpu::RenderPipeline,
    /// The window's size in pixels and its display's rate.
    place: Place,
    /// The size and mode the surface is configured for.
    configured: Option<(u32, u32, wgpu::PresentMode)>,
    /// A configure failed: not again before this.
    retry: Option<Instant>,
    /// The image drawn last and its bind group.
    bind: Option<(wgpu::Texture, wgpu::BindGroup)>,
    /// A linear surface's [`white_of`], as written to `white_buffer` (0:
    /// not yet), and whether the display is to be asked again.
    white: f32,
    white_buffer: wgpu::Buffer,
    ask_white: bool,
    /// The window has no picture of its present state (new, resized, or
    /// the last one could not be shown): present though nothing cooked.
    stale: bool,
    presents: u64,
}

/// See the module docs.
#[derive(Default)]
pub struct Presenter {
    hub: Option<OutputHub>,
    /// Messages of this frame (reused).
    inbox: Vec<ToShow>,
    blit: Option<Blit>,
    /// In the order opened: the first paces the show.
    outs: Vec<Out>,
    /// The main display's rate, as last heard.
    display_mhz: Option<u32>,
}

impl std::fmt::Debug for Presenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Presenter")
            .field("windows", &self.outs.len())
            .finish_non_exhaustive()
    }
}

/// Writes what the shader multiplies linear values by.
fn write_white(queue: &wgpu::Queue, buffer: &wgpu::Buffer, white: f32) {
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&white.to_ne_bytes());
    queue.write_buffer(buffer, 0, &bytes);
}

/// Runs `f` and returns the GPU error it raised, if any: wgpu would
/// otherwise hand it to the app's handler as an error of the whole show.
fn scoped(device: &wgpu::Device, f: impl FnOnce()) -> Option<wgpu::Error> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    f();
    let internal = pollster::block_on(internal.pop());
    let validation = pollster::block_on(validation.pop());
    internal.or(validation)
}

impl Presenter {
    pub fn set_hub(&mut self, hub: OutputHub) {
        self.hub = Some(hub);
    }

    /// The time between two frames when no window paces them.
    pub fn period(&self) -> Duration {
        period(self.display_mhz)
    }

    /// The window nodes with a window open: they cook every frame.
    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.outs.iter().map(|o| o.node)
    }

    /// Takes in what the main thread did since the last frame: windows
    /// opened, resized and closing. Allocates nothing when there is no
    /// news.
    pub fn intake(&mut self, device: &wgpu::Device) {
        let Some(hub) = &self.hub else { return };
        self.display_mhz = hub.take_for_show(&mut self.inbox);
        for message in self.inbox.drain(..) {
            match message {
                ToShow::Open {
                    node,
                    surface,
                    place,
                } => {
                    let Some(adapter) = hub.adapter() else {
                        continue;
                    };
                    let caps = surface.get_capabilities(&adapter);
                    let Some((format, space, picture)) = pick(&caps, Picture::Eight) else {
                        log::error!("an output window's surface does not work with this GPU");
                        continue;
                    };
                    let blit = self.blit.get_or_insert_with(|| Blit::new(device));
                    self.outs.push(Out {
                        node,
                        surface,
                        adapter,
                        no_wait: no_wait_mode(&caps.present_modes),
                        caps,
                        format,
                        space,
                        want: Picture::Eight,
                        picture,
                        pipeline: blit.pipeline(device, format, space),
                        place,
                        configured: None,
                        retry: None,
                        bind: None,
                        white: 0.0,
                        white_buffer: blit.white(device),
                        ask_white: true,
                        stale: true,
                        presents: 0,
                    });
                }
                ToShow::Placed { node, place } => {
                    if let Some(out) = self.outs.iter_mut().find(|o| o.node == node) {
                        out.place = place;
                        out.ask_white = true;
                    }
                }
                ToShow::Close { node } => {
                    // The surface goes first, then the main thread drops
                    // the window it holds.
                    self.outs.retain(|o| o.node != node);
                    hub.dropped(node);
                }
            }
        }
    }

    /// After the cook: presents every window that has a new picture
    /// (all of them when something `cooked`), refills `out`, and returns
    /// whether the first window paced the frame by its display.
    pub fn frame(&mut self, engine: &Engine, cooked: bool, out: &mut OutputsReport) -> bool {
        let (device, queue) = (engine.device(), engine.queue());
        let mut paced = false;
        (out.acquire_first_ms, out.acquire_rest_ms) = (0.0, 0.0);
        (out.draw_ms, out.present_ms, out.turn_ms) = (0.0, 0.0, 0.0);
        if let Some(blit) = &self.blit {
            let pacer_mhz = self.outs.first().and_then(|o| o.place.display_mhz);
            for (i, o) in self.outs.iter_mut().enumerate() {
                let mode = match i {
                    0 => wgpu::PresentMode::Fifo,
                    _ => follower_mode(o.no_wait, o.place.display_mhz, pacer_mhz),
                };
                let image = engine.result(o.node);
                let hdr = engine
                    .network()
                    .node(o.node)
                    .and_then(|n| n.params.get("hdr"))
                    .and_then(|p| p.value.as_bool())
                    .unwrap_or(false);
                let want = wanted(image.map(wgpu::Texture::format), hdr, o.want);
                if want != o.want {
                    o.set_picture(device, blit, want);
                }
                let shown = Shown {
                    image,
                    mode,
                    cooked,
                };
                let mut spent = Spent::default();
                // Not by a mode that does not wait: a window that was a
                // follower until now, its change put off.
                let waits = |o: &Out| o.configured.is_some_and(|c| c.2 == wgpu::PresentMode::Fifo);
                if o.present(device, queue, blit, shown, &mut spent) && i == 0 && waits(o) {
                    paced = true;
                }
                match i {
                    0 => out.acquire_first_ms += spent.acquire,
                    _ => out.acquire_rest_ms += spent.acquire,
                }
                out.draw_ms += spent.draw;
                out.present_ms += spent.present;
                out.turn_ms += spent.turn;
            }
        }
        out.paced = paced;
        out.windows.clear();
        out.windows.extend(self.outs.iter().map(|o| OutputWindow {
            node: o.node,
            presents: o.presents,
            size: o.place.size,
            picture: o.picture,
        }));
        paced
    }
}

impl Out {
    /// Asks for `want`: a new format or colour space needs a pipeline and
    /// a configure, which happen only when the picture changes (a project
    /// of another depth opened, HDR switched).
    fn set_picture(&mut self, device: &wgpu::Device, blit: &Blit, want: Picture) {
        self.want = want;
        let Some((format, space, picture)) = pick(&self.caps, want) else {
            return;
        };
        if (format, space) != (self.format, self.space) {
            self.format = format;
            self.space = space;
            self.pipeline = blit.pipeline(device, format, space);
            self.configured = None;
            self.stale = true;
        }
        self.picture = picture;
    }

    /// Makes the surface fit the window and the present mode; `false` if
    /// it cannot be presented to now. While a configure is put off, a
    /// surface that has one goes on with it: the picture moves on at the
    /// window's old size, which the system scales.
    fn configure(&mut self, device: &wgpu::Device, mode: wgpu::PresentMode) -> bool {
        let (width, height) = self.place.size;
        if width == 0 || height == 0 {
            // Minimised.
            return false;
        }
        let want = (width, height, mode);
        if self.configured == Some(want) {
            return true;
        }
        if self.retry.is_some_and(|at| Instant::now() < at) {
            return self.configured.is_some();
        }
        // Only when something changed. A configure waits for the GPU both
        // threads share and fails if the editor submits meanwhile, so the
        // show takes the gate alone for it: that waits until the editor
        // is done with the part of its frame it is at, and holds the next
        // one back. The show's own frame, a section, goes on afterwards.
        let Some(_alone) = lsr_gpu::gate::configuring(PATIENCE) else {
            log::debug!("output window: the editor is busy on the GPU, configuring later");
            self.retry = Some(Instant::now() + RETRY);
            return self.configured.is_some();
        };
        // With its errors caught all the same: a thread outside the gate
        // can still submit.
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: self.format,
            color_space: self.space,
            width,
            height,
            present_mode: mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: Vec::new(),
        };
        let surface = &self.surface;
        match scoped(device, || surface.configure(device, &config)) {
            None => {
                self.configured = Some(want);
                self.retry = None;
                self.ask_white = true;
                self.stale = true;
                true
            }
            Some(e) => {
                log::warn!("output window: configuring its surface failed, trying again: {e}");
                self.configured = None;
                self.retry = Some(Instant::now() + RETRY);
                false
            }
        }
    }

    /// Asks the display for its white after a change, if the surface needs
    /// it.
    fn follow_white(&mut self, queue: &wgpu::Queue) {
        if !self.ask_white || self.space != wgpu::SurfaceColorSpace::ExtendedSrgbLinear {
            return;
        }
        self.ask_white = false;
        let white = white_of(&self.surface.display_hdr_info(&self.adapter));
        if white != self.white {
            self.white = white;
            write_white(queue, &self.white_buffer, white);
            self.stale = true;
        }
    }

    /// Draws the image (black without one) over the window and presents
    /// it; whether a picture was presented. `spent` gets the time of the
    /// wait for a picture to draw into, of the drawing and of the handing
    /// over, and of the waits for the editor's thread among them.
    fn present(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        blit: &Blit,
        shown: Shown<'_>,
        spent: &mut Spent,
    ) -> bool {
        let Shown {
            image,
            mode,
            cooked,
        } = shown;
        // The configure is timed with the wait for the picture. What
        // either waits for the editor's thread is timed apart.
        let (began, waited) = (Instant::now(), lsr_gpu::gate::waited());
        let acquired_at = |spent: &mut Spent| {
            let now = Instant::now();
            spent.turn = (lsr_gpu::gate::waited() - waited).as_secs_f32() * 1e3;
            spent.acquire = (ms(began, now) - spent.turn).max(0.0);
            now
        };
        let fits = self.configure(device, mode);
        if fits {
            self.follow_white(queue);
        }
        if !fits || !(cooked || self.stale) {
            acquired_at(spent);
            return false;
        }
        let acquired = {
            // In step with a display this waits for its next refresh,
            // which is no work on the device: the editor has its turn
            // meanwhile. The acquire itself is work on the device, so
            // where the wait can be made apart from it the show takes
            // its turn again in between.
            let aside = lsr_gpu::gate::aside();
            if lsr_interop::display::wait_for_picture(&self.surface) {
                drop(aside);
            }
            self.surface.get_current_texture()
        };
        let drawing = acquired_at(spent);
        let frame = match acquired {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                // Configured again at the next frame.
                self.configured = None;
                self.stale = true;
                return false;
            }
            // Covered, or the display did not answer: no picture is
            // wanted now. The next one is tried as usual.
            _ => {
                self.stale = true;
                return false;
            }
        };
        if let Some(image) = image
            && self.bind.as_ref().is_none_or(|(of, _)| of != image)
        {
            let bind = blit.bind(device, image, &self.white_buffer);
            self.bind = Some((image.clone(), bind));
        }
        let target = frame.texture.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("lsr-output"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lsr-output"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target,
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
            if let (Some(_), Some((_, bind))) = (image, &self.bind) {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        queue.submit([encoder.finish()]);
        let presenting = Instant::now();
        queue.present(frame);
        spent.draw = ms(drawing, presenting);
        spent.present = ms(presenting, Instant::now());
        self.presents += 1;
        self.stale = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_get_the_editors_kind_of_surface_format() {
        use wgpu::TextureFormat::{Bgra8Unorm, Bgra8UnormSrgb, Rgba8Unorm, Rgba16Float};
        assert_eq!(
            pick_format(&[Bgra8UnormSrgb, Bgra8Unorm, Rgba16Float]),
            Some(Bgra8Unorm)
        );
        assert_eq!(pick_format(&[Rgba16Float, Rgba8Unorm]), Some(Rgba8Unorm));
        assert_eq!(pick_format(&[Bgra8UnormSrgb]), Some(Bgra8UnormSrgb));
        assert_eq!(pick_format(&[]), None);
    }

    /// A surface as Metal offers it on Apple silicon: 8-bit formats, a
    /// half-float one with the extended colour spaces, and 10 bits.
    fn metal_caps(ten: bool) -> wgpu::SurfaceCapabilities {
        use wgpu::{SurfaceColorSpaces as S, TextureFormat as F};
        let plain = S::SRGB | S::DISPLAY_P3;
        let mut formats = vec![
            (F::Bgra8Unorm, plain),
            (F::Bgra8UnormSrgb, plain),
            (
                F::Rgba16Float,
                plain | S::EXTENDED_SRGB | S::EXTENDED_SRGB_LINEAR | S::EXTENDED_DISPLAY_P3,
            ),
        ];
        if ten {
            formats.push((F::Rgb10a2Unorm, plain | S::BT2100_PQ));
        }
        wgpu::SurfaceCapabilities {
            formats: formats.iter().map(|f| f.0).collect(),
            format_capabilities: formats
                .iter()
                .map(|&(format, color_spaces)| wgpu::SurfaceFormatCapabilities {
                    format,
                    color_spaces,
                })
                .collect(),
            present_modes: vec![wgpu::PresentMode::Fifo],
            alpha_modes: vec![wgpu::CompositeAlphaMode::Opaque],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
        }
    }

    #[test]
    fn a_window_takes_the_depth_of_its_image() {
        use wgpu::SurfaceColorSpace as Space;
        use wgpu::TextureFormat::{Bgra8Unorm, Rgb10a2Unorm, Rgba8Unorm, Rgba16Float};
        let caps = metal_caps(true);
        assert_eq!(
            pick(&caps, Picture::Eight),
            Some((Bgra8Unorm, Space::Auto, Picture::Eight))
        );
        assert_eq!(
            pick(&caps, Picture::Ten),
            Some((Rgb10a2Unorm, Space::Srgb, Picture::Ten))
        );
        assert_eq!(
            pick(&caps, Picture::Hdr),
            Some((Rgba16Float, Space::ExtendedSrgb, Picture::Hdr))
        );
        // Without a 10-bit format: half floats, clamped as sRGB.
        assert_eq!(
            pick(&metal_caps(false), Picture::Ten),
            Some((Rgba16Float, Space::Srgb, Picture::Ten))
        );
        // A surface with 8 bits only gives 8 bits, HDR asked or not.
        let mut eight = metal_caps(false);
        eight
            .format_capabilities
            .retain(|f| f.format != Rgba16Float);
        eight.formats.retain(|&f| f != Rgba16Float);
        assert_eq!(
            pick(&eight, Picture::Hdr).map(|p| p.2),
            Some(Picture::Eight)
        );

        // The image says the depth; HDR counts only at 16 bits.
        assert_eq!(wanted(Some(Rgba8Unorm), true, Picture::Hdr), Picture::Eight);
        assert_eq!(
            wanted(Some(Rgba16Float), false, Picture::Eight),
            Picture::Ten
        );
        assert_eq!(
            wanted(Some(Rgba16Float), true, Picture::Eight),
            Picture::Hdr
        );
        assert_eq!(wanted(None, false, Picture::Hdr), Picture::Hdr);
    }

    /// As DirectX 12 offers it: extended sRGB with linear values only.
    #[test]
    fn hdr_on_windows_takes_the_linear_surface() {
        use wgpu::{SurfaceColorSpace as Space, SurfaceColorSpaces as S, TextureFormat as F};
        let mut caps = metal_caps(true);
        for f in &mut caps.format_capabilities {
            f.color_spaces = match f.format {
                F::Rgba16Float => S::EXTENDED_SRGB_LINEAR,
                F::Rgb10a2Unorm => S::SRGB | S::BT2100_PQ,
                _ => S::SRGB,
            };
        }
        assert_eq!(
            pick(&caps, Picture::Hdr),
            Some((F::Rgba16Float, Space::ExtendedSrgbLinear, Picture::Hdr))
        );
        assert_eq!(
            pick(&caps, Picture::Ten),
            Some((F::Rgb10a2Unorm, Space::Srgb, Picture::Ten))
        );
    }

    #[test]
    fn white_is_the_displays_white_in_hdr_mode_only() {
        let display = |hdr, nits| wgpu::DisplayHdrInfo {
            luminance: Some(wgpu::DisplayLuminance {
                sdr_white_nits: nits,
                ..Default::default()
            }),
            coarse: Some(wgpu::DisplayCoarseRange {
                high_dynamic_range: Some(hdr),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(white_of(&display(true, Some(200.0))), 2.5);
        assert_eq!(white_of(&display(false, Some(200.0))), 1.0);
        assert_eq!(white_of(&display(true, None)), 1.0);
        assert_eq!(white_of(&wgpu::DisplayHdrInfo::default()), 1.0);
    }

    /// The linear surface's picture on the GPU: the sRGB curve undone, 1
    /// at the white given, values above 1 kept and those below 0 black.
    #[test]
    fn a_linear_surface_shows_one_as_white() {
        let instance = lsr_gpu::primary_instance();
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            assert!(
                !std::env::var("LSR_REQUIRE_GPU").is_ok_and(|v| !v.is_empty() && v != "0"),
                "LSR_REQUIRE_GPU is set but there is no GPU adapter"
            );
            return;
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let texture = |usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: 4,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage,
                view_formats: &[],
            })
        };
        use wgpu::TextureUsages as U;
        let image = texture(U::TEXTURE_BINDING | U::COPY_DST);
        // 0.5, 1, 2 and -1 as half floats, in all channels.
        let pixels: Vec<u8> = [0x3800_u16, 0x3c00, 0x4000, 0xbc00]
            .iter()
            .flat_map(|h| [*h; 4])
            .flat_map(u16::to_le_bytes)
            .collect();
        queue.write_texture(
            image.as_image_copy(),
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(32),
                rows_per_image: None,
            },
            image.size(),
        );
        let target = texture(U::RENDER_ATTACHMENT | U::COPY_SRC);
        let blit = Blit::new(&device);
        let pipeline = blit.pipeline(
            &device,
            target.format(),
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        );
        let white = blit.white(&device);
        write_white(&queue, &white, 2.5);
        let bind = blit.bind(&device, &image, &white);
        let view = target.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations::default(),
                })],
                ..Default::default()
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
        let raw = lsr_interop::readback::read_raw(&device, &queue, &target).unwrap();
        let red: Vec<f32> = raw
            .chunks(8)
            .map(|p| lsr_interop::readback::half_to_f32(u16::from_le_bytes([p[0], p[1]])))
            .collect();
        // 2 in extended sRGB is 4.954 linear.
        for (got, want) in red.iter().zip([0.2140 * 2.5, 2.5, 4.9538 * 2.5, 0.0]) {
            assert!((got - want).abs() <= 0.01 * want.max(0.1), "{red:?}");
        }
    }

    #[test]
    fn a_window_on_a_slower_display_does_not_hold_the_frame_up() {
        use wgpu::PresentMode::{Fifo, FifoRelaxed, Immediate, Mailbox};
        assert_eq!(no_wait_mode(&[Fifo, Immediate, Mailbox]), Mailbox);
        assert_eq!(no_wait_mode(&[Fifo, Immediate]), Immediate);
        assert_eq!(no_wait_mode(&[Fifo, FifoRelaxed]), Fifo);
        let mode = |own, pacer| follower_mode(Mailbox, own, pacer);
        // The same display, or one as fast or faster: in step.
        assert_eq!(mode(Some(120_000), Some(120_000)), Fifo);
        assert_eq!(mode(Some(120_000), Some(60_000)), Fifo);
        assert_eq!(mode(Some(59_940), Some(60_000)), Fifo);
        // A slower one: without waiting.
        assert_eq!(mode(Some(60_000), Some(120_000)), Mailbox);
        assert_eq!(mode(Some(50_000), Some(60_000)), Mailbox);
        // Not known: in step.
        assert_eq!(mode(None, Some(60_000)), Fifo);
        assert_eq!(mode(Some(60_000), None), Fifo);
    }

    #[test]
    fn the_timer_follows_the_main_display() {
        let hz = |mhz| (1.0 / period(mhz).as_secs_f64()).round() as u32;
        assert_eq!(hz(None), 60);
        assert_eq!(hz(Some(59_940)), 60);
        assert_eq!(hz(Some(120_000)), 120);
        assert_eq!(hz(Some(1_000)), 24);
        assert_eq!(hz(Some(500_000)), 240);
    }
}
