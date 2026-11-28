//! Texture viewer (FR-P3): the viewed node's output drawn through a display
//! pass. Modes: RGBA over a checkerboard, RGB (alpha ignored), a single
//! channel (R, G, B or alpha) as grey. Exposure is in stops. Hovering shows
//! the pixel under the pointer.

use std::sync::atomic::{AtomicU64, Ordering};

use egui::Ui;
use lsr_core::graph::NodeId;
use lsr_gpu::fullscreen::FullscreenPass;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Rgba,
    Rgb,
    R,
    G,
    B,
    A,
}

impl Mode {
    const ALL: [(Mode, &'static str, &'static str); 6] = [
        (
            Mode::Rgba,
            "RGBA",
            "Colour over a checkerboard where transparent",
        ),
        (Mode::Rgb, "RGB", "Colour, ignoring alpha"),
        (Mode::R, "R", "Red channel as grey"),
        (Mode::G, "G", "Green channel as grey"),
        (Mode::B, "B", "Blue channel as grey"),
        (Mode::A, "A", "Alpha channel as grey"),
    ];

    fn index(self) -> f32 {
        Self::ALL
            .iter()
            .position(|(m, _, _)| *m == self)
            .unwrap_or(0) as f32
    }
}

const BODY: &str = r#"
    let c = textureSample(in0, samp, uv);
    let mode = i32(params.v[0].x + 0.5);
    let k = params.v[0].y;
    var rgb = c.rgb * k;
    var a = c.a;
    switch mode {
        case 1: { a = 1.0; }
        case 2: { rgb = vec3f(c.r * k); a = 1.0; }
        case 3: { rgb = vec3f(c.g * k); a = 1.0; }
        case 4: { rgb = vec3f(c.b * k); a = 1.0; }
        case 5: { rgb = vec3f(c.a); a = 1.0; }
        default: {}
    }
    let cell = floor(uv * params.v[1].xy / 12.0);
    let checker = select(0.32, 0.48, (i32(cell.x) + i32(cell.y)) % 2 == 0);
    return vec4f(mix(vec3f(checker), rgb, a), 1.0);
"#;

/// Numbers the display textures: each one made gets its own.
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// A node's image as the editor shows it: the show draws it into a
/// display texture and reports that (PRD A78), and the editor gives the
/// texture to egui.
#[derive(Debug, Clone)]
pub struct Picture {
    /// The display texture (8-bit RGBA), drawn again as the node cooks.
    pub texture: wgpu::Texture,
    /// Another number whenever `texture` is another texture.
    pub generation: u64,
    /// The node's own image: width, height and format.
    pub source: (u32, u32, wgpu::TextureFormat),
}

/// The show's side of a view: the display pass and its target.
#[derive(Debug, Default)]
pub struct Display {
    pass: Option<FullscreenPass>,
    picture: Option<Picture>,
    /// The node and settings the display was last drawn with.
    rendered: Option<(NodeId, Mode, f32)>,
}

impl Display {
    /// The picture of `node`, whose image is `source`: drawn again when
    /// something cooked (`cooked`) or when it is not what the display
    /// shows. Allocates only when the image changes size.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        node: NodeId,
        source: &wgpu::Texture,
        mode: Mode,
        ev: f32,
        cooked: bool,
    ) -> &Picture {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let pass = self
            .pass
            .get_or_insert_with(|| FullscreenPass::new(device, "lsr-viewer", format, 1, "", BODY));
        let from = (source.width(), source.height(), source.format());
        let resized = self
            .picture
            .as_ref()
            .is_none_or(|p| p.texture.width() != from.0 || p.texture.height() != from.1);
        if resized {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("lsr-viewer-display"),
                size: source.size(),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            self.picture = Some(Picture {
                texture,
                generation: GENERATION.fetch_add(1, Ordering::Relaxed),
                source: from,
            });
        }
        let picture = self.picture.as_mut().expect("made above");
        picture.source = from;
        if cooked || resized || self.rendered != Some((node, mode, ev)) {
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("lsr-viewer"),
            });
            pass.draw(
                device,
                queue,
                &mut encoder,
                &[source],
                &[
                    [mode.index(), 2f32.powf(ev), 0.0, 0.0],
                    [from.0 as f32, from.1 as f32, 0.0, 0.0],
                ],
                &picture.texture,
            );
            // The editor's own submit, outside eframe's painting.
            let submitting = lsr_gpu::gate::submitting();
            queue.submit([encoder.finish()]);
            drop(submitting);
            self.rendered = Some((node, mode, ev));
        }
        picture
    }
}

/// The editor's side of a view: the settings and the picture as egui has
/// it.
#[derive(Debug, Default)]
pub struct TextureViewer {
    pub mode: Mode,
    /// Exposure in stops (multiplies colour by 2^ev).
    pub ev: f32,
    pub texture_id: Option<egui::TextureId>,
    /// The [`Picture::generation`] egui was given.
    shown: Option<u64>,
}

impl TextureViewer {
    /// Hands `picture` to egui, if it is not the texture egui already has.
    /// The show draws into that texture from then on; nothing is copied.
    pub fn follow(
        &mut self,
        device: &wgpu::Device,
        renderer: &mut eframe::egui_wgpu::Renderer,
        picture: &Picture,
    ) {
        if self.shown == Some(picture.generation) {
            return;
        }
        let view = picture.texture.create_view(&Default::default());
        if let Some(old) = self.texture_id.take() {
            renderer.free_texture(&old);
        }
        self.texture_id =
            Some(renderer.register_native_texture(device, &view, wgpu::FilterMode::Linear));
        self.shown = Some(picture.generation);
    }

    /// The mode and exposure controls.
    pub fn toolbar(&mut self, ui: &mut Ui) {
        for (mode, label, help) in Mode::ALL {
            ui.selectable_value(&mut self.mode, mode, label)
                .on_hover_text(help);
        }
        ui.separator();
        ui.add(
            egui::DragValue::new(&mut self.ev)
                .speed(0.05)
                .range(-10.0..=10.0)
                .prefix("EV ")
                .fixed_decimals(1),
        )
        .on_hover_text("Exposure in stops; double-click to reset")
        .double_clicked()
        .then(|| self.ev = 0.0);
    }
}
