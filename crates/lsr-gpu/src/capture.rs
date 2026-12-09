//! Asynchronous texture readback: copies a texture of a fixed size into one
//! of a few mappable buffers and hands the pixels over on a later frame.
//! Nothing here waits for the GPU (rule 1): when every buffer is in flight
//! the frame is skipped and counted. Used by Record (FR-S10) and by AI nodes
//! sending frames to a host (FR-A1). Buffers are made once, so steady-state
//! use allocates nothing (rule 2).
//!
//! The pixels handed over are 8-bit RGBA unless asked otherwise. A texture of another format (a
//! 16-bit project's images, PRD A112) is first drawn into an 8-bit texture
//! of the capture's own on the GPU ([`Capture::from_format`]), clamped to
//! 0 to 1, or into a 16-bit float texture with a gain ([`Capture::half`]:
//! Record in a 16-bit project, whose encoder reads half floats), or
//! compressed into HAP's blocks first ([`Capture::blocks`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const IDLE: u8 = 0;
/// Copy recorded in a caller's encoder, not yet submitted.
const RECORDED: u8 = 1;
const MAPPING: u8 = 2;
const READY: u8 = 3;

struct Slot {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    /// Order of capture, to hand frames over in order.
    seq: u64,
}

/// Draws the texture into one of the capture's own before the copy:
/// clamped to 0 to 1, its RGB multiplied by `gain`.
struct Convert {
    pass: crate::fullscreen::FullscreenPass,
    target: wgpu::Texture,
    gain: [f32; 4],
    device: wgpu::Device,
    queue: wgpu::Queue,
}

/// A full-screen copy (the sizes match), clamped and scaled.
const COPY: &str =
    "return clamp(textureSample(in0, samp, uv), vec4f(0.0), vec4f(1.0)) * params.v[0];";

impl Convert {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        (width, height): (u32, u32),
        format: wgpu::TextureFormat,
        gain: f32,
    ) -> Self {
        Self {
            pass: crate::fullscreen::FullscreenPass::new(
                device,
                "lsr-capture",
                format,
                1,
                "",
                COPY,
            ),
            target: device.create_texture(&wgpu::TextureDescriptor {
                label: Some("lsr-capture"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            }),
            gain: [gain, gain, gain, 1.0],
            device: device.clone(),
            queue: queue.clone(),
        }
    }
}

/// Formats copied as they are: 4 bytes a pixel, RGBA order.
fn is_rgba8(format: wgpu::TextureFormat) -> bool {
    matches!(
        format,
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb
    )
}

/// Copies a texture of a fixed size to the CPU asynchronously as 8-bit
/// RGBA (or as 16-bit floats, [`Capture::half`]), a few frames in flight.
pub struct Capture {
    slots: Vec<Slot>,
    convert: Option<Convert>,
    /// [`Capture::half`]: it takes `Rgba16Float` textures.
    half: bool,
    /// [`Capture::blocks`]: the compressor, and the device it records with.
    compress: Option<(crate::bc_encode::BlockEncoder, wgpu::Device)>,
    /// Bytes a pixel of the rows handed over (images).
    texel: u32,
    width: u32,
    height: u32,
    /// Rows handed over, their bytes, and their stride in a slot.
    rows: u32,
    row: u32,
    padded: u32,
    seq: u64,
    /// Frames not captured because every buffer was in flight.
    pub skipped: u64,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Capture")
            .field("size", &(self.width, self.height))
            .field("skipped", &self.skipped)
            .finish_non_exhaustive()
    }
}

impl Capture {
    /// A capture of textures of `format`: an 8-bit RGBA format is copied
    /// as it is; any other is drawn into an 8-bit texture first, which
    /// needs the queue (the pass's uniforms) and compiles a small shader.
    pub fn from_format(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        slots: usize,
        format: wgpu::TextureFormat,
    ) -> Self {
        let mut capture = Self::new(device, width, height, slots);
        if !is_rgba8(format) {
            capture.convert = Some(Convert::new(
                device,
                queue,
                (width, height),
                wgpu::TextureFormat::Rgba8Unorm,
                1.0,
            ));
        }
        capture
    }

    /// A capture of `Rgba16Float` textures handed over as they are, rows
    /// of 8 bytes a pixel (little-endian halves), but clamped to 0 to 1
    /// and their RGB multiplied by `gain` on the GPU (Record in a 16-bit
    /// project: the recorder's `half_gain`).
    pub fn half(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        slots: usize,
        gain: f32,
    ) -> Self {
        let mut capture = Self::sized(device, width, height, slots, 8);
        capture.half = true;
        capture.convert = Some(Convert::new(
            device,
            queue,
            (width, height),
            wgpu::TextureFormat::Rgba16Float,
            gain,
        ));
        capture
    }

    /// A capture of `width` × `height` images of any float format,
    /// compressed on the GPU into `format`'s 4×4 blocks before the copy
    /// (HAP recording). The rows handed over are rows of blocks, top to
    /// bottom, as HAP stores them.
    pub fn blocks(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        slots: usize,
        format: crate::bc_encode::BlockFormat,
    ) -> Self {
        let compress = crate::bc_encode::BlockEncoder::new(device, queue, format, width, height);
        let (bx, by) = compress.blocks();
        let row = bx * format.block_bytes();
        let slots = (0..slots.max(1))
            .map(|_| Slot {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("lsr-capture-blocks"),
                    size: u64::from(row) * u64::from(by),
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }),
                state: Arc::new(AtomicU8::new(IDLE)),
                seq: 0,
            })
            .collect();
        Self {
            slots,
            convert: None,
            half: false,
            compress: Some((compress, device.clone())),
            texel: 4,
            width,
            height,
            rows: by,
            row,
            padded: row,
            seq: 0,
            skipped: 0,
        }
    }

    /// A capture of 8-bit RGBA textures ([`Self::from_format`] for others).
    pub fn new(device: &wgpu::Device, width: u32, height: u32, slots: usize) -> Self {
        Self::sized(device, width, height, slots, 4)
    }

    /// Bytes a pixel of the rows handed over.
    pub fn texel(&self) -> u32 {
        self.texel
    }

    fn sized(device: &wgpu::Device, width: u32, height: u32, slots: usize, texel: u32) -> Self {
        let padded = (width * texel).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let slots = (0..slots.max(1))
            .map(|_| Slot {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("lsr-capture"),
                    size: u64::from(padded) * u64::from(height),
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }),
                state: Arc::new(AtomicU8::new(IDLE)),
                seq: 0,
            })
            .collect();
        Self {
            slots,
            convert: None,
            half: false,
            compress: None,
            texel,
            width,
            height,
            rows: height,
            row: width * texel,
            padded,
            seq: 0,
            skipped: 0,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Rows a finished copy hands over: the image's height, or its rows of
    /// blocks ([`Self::blocks`]).
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Records a copy of `texture` into `encoder` using a free buffer, or
    /// skips the frame when none is free. Call [`Capture::after_submit`] once
    /// the encoder is submitted. Returns whether a copy was recorded.
    ///
    /// `texture` has the format (and for [`Self::blocks`] the size) the
    /// capture was made for, and can be sampled where the capture draws or
    /// compresses it: otherwise nothing is recorded and it returns false.
    pub fn record(&mut self, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) -> bool {
        // A pass that draws or compresses it samples it.
        let sampled = texture
            .usage()
            .contains(wgpu::TextureUsages::TEXTURE_BINDING);
        let fits = if self.compress.is_some() {
            sampled && (texture.width(), texture.height()) == (self.width, self.height)
        } else if self.half {
            sampled && texture.format() == wgpu::TextureFormat::Rgba16Float
        } else if self.convert.is_some() {
            sampled && !is_rgba8(texture.format())
        } else {
            is_rgba8(texture.format())
        };
        if !fits {
            return false;
        }
        let Some(slot) = self
            .slots
            .iter_mut()
            .find(|s| s.state.load(Ordering::Acquire) == IDLE)
        else {
            self.skipped += 1;
            return false;
        };
        if let Some((compress, device)) = &mut self.compress {
            compress.record(device, encoder, texture);
            let size = u64::from(self.row) * u64::from(self.rows);
            encoder.copy_buffer_to_buffer(compress.output(), 0, &slot.buffer, 0, size);
            slot.state.store(RECORDED, Ordering::Release);
            slot.seq = self.seq;
            self.seq += 1;
            return true;
        }
        let source = match &self.convert {
            Some(c) => {
                c.pass.draw(
                    &c.device,
                    &c.queue,
                    encoder,
                    &[texture],
                    &[c.gain],
                    &c.target,
                );
                &c.target
            }
            None => texture,
        };
        encoder.copy_texture_to_buffer(
            source.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &slot.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        slot.state.store(RECORDED, Ordering::Release);
        slot.seq = self.seq;
        self.seq += 1;
        true
    }

    /// Starts mapping every copy recorded since the last call; the encoder
    /// holding them must have been submitted.
    pub fn after_submit(&mut self) {
        for slot in &self.slots {
            if slot.state.load(Ordering::Acquire) != RECORDED {
                continue;
            }
            slot.state.store(MAPPING, Ordering::Release);
            let state = slot.state.clone();
            slot.buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |r| {
                    state.store(if r.is_ok() { READY } else { IDLE }, Ordering::Release);
                });
        }
    }

    /// Copies `texture` with its own submit; skips the frame when every
    /// buffer is busy.
    pub fn copy(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("lsr-capture"),
        });
        if self.record(&mut encoder, texture) {
            queue.submit([encoder.finish()]);
            self.after_submit();
        }
    }

    /// Hands every finished copy to `sink` as tightly packed rows
    /// (`sink(row, y)`), oldest first, without waiting.
    pub fn poll(&mut self, device: &wgpu::Device, mut sink: impl FnMut(&[u8], u32)) {
        let _ = device.poll(wgpu::PollType::Poll);
        loop {
            let next = self
                .slots
                .iter()
                .filter(|s| s.state.load(Ordering::Acquire) == READY)
                .min_by_key(|s| s.seq);
            let Some(slot) = next else { break };
            if let Ok(data) = slot.buffer.slice(..).get_mapped_range() {
                let row = self.row as usize;
                for (y, chunk) in data
                    .chunks(self.padded as usize)
                    .take(self.rows as usize)
                    .enumerate()
                {
                    sink(&chunk[..row], y as u32);
                }
            }
            slot.buffer.unmap();
            slot.state.store(IDLE, Ordering::Release);
        }
    }

    /// Whether a finished copy is waiting for [`Capture::poll`].
    pub fn ready(&self) -> bool {
        self.slots
            .iter()
            .any(|s| s.state.load(Ordering::Acquire) == READY)
    }

    /// Whether copies are still in flight.
    pub fn busy(&self) -> bool {
        self.slots
            .iter()
            .any(|s| s.state.load(Ordering::Acquire) != IDLE)
    }
}
