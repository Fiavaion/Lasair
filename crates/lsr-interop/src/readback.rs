//! Texture → CPU copy: the portable fallback for sharing and for tests.

use crate::InteropError;

/// Bytes per row for an RGBA8-class texture, padded to wgpu's copy alignment.
pub fn padded_bytes_per_row(width: u32) -> u32 {
    (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

/// Uploads tightly packed 4-byte pixels to the whole of `texture`.
pub fn write_rgba8(queue: &wgpu::Queue, texture: &wgpu::Texture, pixels: &[u8]) {
    let size = texture.size();
    assert_eq!(
        pixels.len(),
        (size.width * size.height * 4) as usize,
        "pixel buffer size"
    );
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(size.width * 4),
            rows_per_image: None,
        },
        size,
    );
}

/// Copies a texture to CPU memory as 8-bit RGBA, tightly packed. A
/// 4-byte-per-pixel texture is copied as it is; an `Rgba16Float` one (a
/// 16-bit project's images, PRD A112) is converted, each channel clamped
/// to 0 to 1 and rounded to the nearest of 256 steps, as the GPU writes an
/// 8-bit texture. Blocks until the GPU is done: not for the render thread.
pub fn read_rgba8(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
) -> Result<Vec<u8>, InteropError> {
    let size = texture.size();
    let half = texture.format() == wgpu::TextureFormat::Rgba16Float;
    let texel = if half { 8 } else { 4 };
    let padded = (size.width * texel).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("lsr-readback"),
        size: u64::from(padded) * u64::from(size.height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("lsr-readback"),
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: None,
            },
        },
        size,
    );
    queue.submit([encoder.finish()]);

    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .map_err(|e| InteropError::Gpu(e.to_string()))?;
    rx.recv()
        .map_err(|e| InteropError::Gpu(e.to_string()))?
        .map_err(|e| InteropError::Gpu(e.to_string()))?;

    let mapped = slice
        .get_mapped_range()
        .map_err(|e| InteropError::Gpu(e.to_string()))?;
    let row = (size.width * texel) as usize;
    let mut out = Vec::with_capacity(size.width as usize * 4 * size.height as usize);
    for chunk in mapped.chunks(padded as usize).take(size.height as usize) {
        if half {
            out.extend(
                chunk[..row]
                    .chunks_exact(2)
                    .map(|b| unit_to_u8(half_to_f32(u16::from_le_bytes([b[0], b[1]])))),
            );
        } else {
            out.extend_from_slice(&chunk[..row]);
        }
    }
    drop(mapped);
    buffer.unmap();
    Ok(out)
}

/// An IEEE 754 half-precision value as `f32`.
pub fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let frac = f32::from(h & 0x3ff);
    sign * match exp {
        0 => frac * 2f32.powi(-24),
        31 if frac == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        _ => (1.0 + frac / 1024.0) * 2f32.powi(exp - 15),
    }
}

/// A value clamped to 0 to 1 as one of 256 steps, rounded to the nearest
/// (NaN is 0).
fn unit_to_u8(v: f32) -> u8 {
    if v.is_nan() {
        0
    } else {
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}

/// A deterministic test pattern (each pixel unique for small images).
pub fn test_pattern(width: u32, height: u32, seed: u8) -> Vec<u8> {
    (0..width * height)
        .flat_map(|i| {
            let (x, y) = ((i % width) as u8, (i / width) as u8);
            [
                x.wrapping_mul(7).wrapping_add(seed),
                y.wrapping_mul(13),
                x ^ y,
                255,
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_padding() {
        assert_eq!(padded_bytes_per_row(1), 256);
        assert_eq!(padded_bytes_per_row(64), 256);
        assert_eq!(padded_bytes_per_row(65), 512);
    }

    #[test]
    fn halves_decode_and_round_to_eight_bits() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0x3800), 0.5);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(half_to_f32(0x7c00), f32::INFINITY);
        assert!(half_to_f32(0x7e00).is_nan());
        assert_eq!(unit_to_u8(0.5), 128);
        assert_eq!(unit_to_u8(2.0), 255);
        assert_eq!(unit_to_u8(-1.0), 0);
        assert_eq!(unit_to_u8(f32::NAN), 0);
    }

    #[test]
    fn pattern_size() {
        assert_eq!(test_pattern(3, 2, 0).len(), 24);
    }
}
