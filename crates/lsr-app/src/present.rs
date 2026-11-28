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

// Projectors show colour only: alpha is ignored.
@fragment
fn fs(v: VsOut) -> @location(0) vec4f {
    return vec4f(textureSample(image, samp, v.uv).rgb, 1.0);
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

    fn pipeline(&self, device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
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
                entry_point: Some("fs"),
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
    format: wgpu::TextureFormat,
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
                    let Some(format) = pick_format(&caps.formats) else {
                        log::error!("an output window's surface does not work with this GPU");
                        continue;
                    };
                    let blit = self.blit.get_or_insert_with(|| Blit::new(device));
                    self.outs.push(Out {
                        node,
                        surface,
                        format,
                        no_wait: no_wait_mode(&caps.present_modes),
                        pipeline: blit.pipeline(device, format),
                        place,
                        configured: None,
                        retry: None,
                        bind: None,
                        stale: true,
                        presents: 0,
                    });
                }
                ToShow::Placed { node, place } => {
                    if let Some(out) = self.outs.iter_mut().find(|o| o.node == node) {
                        out.place = place;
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
                let shown = Shown {
                    image,
                    mode,
                    cooked,
                };
                let mut spent = Spent::default();
                if o.present(device, queue, blit, shown, &mut spent) && i == 0 {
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
        }));
        paced
    }
}

impl Out {
    /// Makes the surface fit the window and the present mode; `false` if
    /// it cannot be presented to now.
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
            return false;
        }
        // Only when something changed. A configure waits for the GPU both
        // threads share and fails if the editor submits meanwhile, so the
        // show takes the gate alone for it: that waits until the editor
        // is done with the part of its frame it is at, and holds the next
        // one back. The show's own frame, a section, goes on afterwards.
        let Some(_alone) = lsr_gpu::gate::configuring(PATIENCE) else {
            log::debug!("output window: the editor is busy on the GPU, configuring later");
            self.retry = Some(Instant::now() + RETRY);
            return false;
        };
        // With its errors caught all the same: a thread outside the gate
        // can still submit.
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: self.format,
            color_space: wgpu::SurfaceColorSpace::Auto,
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
            let view = image.create_view(&Default::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lsr-output"),
                layout: &blit.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&blit.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                ],
            });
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
