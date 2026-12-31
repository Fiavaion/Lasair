//! HAP frames (the open Vidvox codec): section headers, snappy and
//! chunked ("complex") compression, down to block-compressed texture data
//! ready for the GPU (BC1/BC3/BC4/BC7). No pixel work happens on the CPU
//! unless the device lacks BC textures ([`super::bc`]).
//!
//! [`Encoder`] makes frames from blocks compressed elsewhere (on the GPU
//! when recording, `lsr_gpu::bc_encode`): snappy, in chunks that a player
//! can decompress on several threads, a chunk stored as it is where snappy
//! does not make it smaller.

/// Texture format of a HAP frame's data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HapFormat {
    /// HAP: RGB in BC1 (DXT1).
    Bc1,
    /// HAP Alpha: RGBA in BC3 (DXT5).
    Bc3,
    /// HAP Q: scaled YCoCg in BC3; convert to RGB when sampling.
    YCoCgBc3,
    /// HAP R: RGBA in BC7.
    Bc7,
    /// HAP Alpha-only: one channel in BC4.
    Bc4,
    /// Uncompressed straight RGBA8 (still images).
    Rgba8,
    /// Uncompressed straight RGBA in half floats (little-endian): stills
    /// and movies of more than 8 bits a channel.
    Rgba16F,
}

impl HapFormat {
    /// Bytes per 4×4 block.
    pub fn block_bytes(self) -> usize {
        match self {
            Self::Bc1 | Self::Bc4 => 8,
            Self::Bc3 | Self::YCoCgBc3 | Self::Bc7 => 16,
            Self::Rgba8 => 64,
            Self::Rgba16F => 128,
        }
    }

    fn from_type(t: u8) -> Option<Self> {
        Some(match t & 0x0F {
            0xB => Self::Bc1,
            0xE => Self::Bc3,
            0xF => Self::YCoCgBc3,
            0xC => Self::Bc7,
            0x1 => Self::Bc4,
            _ => return None,
        })
    }
}

/// A decoded frame: block-compressed texture data for a texture whose size
/// is the movie size rounded up to whole 4×4 blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HapFrame {
    pub format: HapFormat,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HapError {
    #[error("truncated HAP frame")]
    Truncated,
    #[error("unsupported HAP section type 0x{0:02x}")]
    Unsupported(u8),
    #[error("snappy: {0}")]
    Snappy(String),
    #[error("HAP multi-image sections nest more than {MAX_NESTED} deep")]
    TooDeep,
    #[error("frame holds {got} bytes of texture data, {want} expected for {w}×{h}")]
    Size {
        got: usize,
        want: usize,
        w: u32,
        h: u32,
    },
}

/// Reads one section header: `(type, body, rest)`.
fn section(data: &[u8]) -> Result<(u8, &[u8], &[u8]), HapError> {
    let head = data.get(..4).ok_or(HapError::Truncated)?;
    let mut size = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
    let kind = head[3];
    let mut at = 4;
    if size == 0 {
        let s = data.get(4..8).ok_or(HapError::Truncated)?;
        size = u32::from_le_bytes(s.try_into().expect("4 bytes")) as usize;
        at = 8;
    }
    let body = data.get(at..at + size).ok_or(HapError::Truncated)?;
    Ok((kind, body, &data[at + size..]))
}

/// Decompresses into `out`, refusing to grow it past `limit` bytes (the
/// frame's known size), whatever the stream claims.
fn snappy(src: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<(), HapError> {
    let len = snap::raw::decompress_len(src).map_err(|e| HapError::Snappy(e.to_string()))?;
    if out.len() + len > limit {
        return Err(HapError::Snappy(format!(
            "stream claims {len} bytes, more than the frame holds"
        )));
    }
    let start = out.len();
    out.resize(start + len, 0);
    snap::raw::Decoder::new()
        .decompress(src, &mut out[start..])
        .map_err(|e| HapError::Snappy(e.to_string()))?;
    Ok(())
}

/// Most multi-image (`0x0D`) sections unwrapped around an image. The format
/// uses one; frames are untrusted, so deeper nesting is an error.
const MAX_NESTED: usize = 4;

/// Decodes a HAP frame for a `width`×`height` movie. `out` is reused.
pub fn decode(frame: &[u8], width: u32, height: u32, out: &mut HapFrame) -> Result<(), HapError> {
    let (mut kind, mut body, _) = section(frame)?;
    let mut nested = 0;
    // Multiple images (HAP Q Alpha): use the first (the colour image).
    while kind & 0x0F == 0x0D {
        nested += 1;
        if nested > MAX_NESTED {
            return Err(HapError::TooDeep);
        }
        (kind, body, _) = section(body)?;
    }
    let format = HapFormat::from_type(kind).ok_or(HapError::Unsupported(kind))?;
    out.format = format;
    out.data.clear();
    let want = width.div_ceil(4) as usize * height.div_ceil(4) as usize * format.block_bytes();
    match kind >> 4 {
        0xA => out.data.extend_from_slice(body),
        0xB => snappy(body, &mut out.data, want)?,
        0xC => decode_chunks(body, &mut out.data, want)?,
        _ => return Err(HapError::Unsupported(kind)),
    }
    if out.data.len() != want {
        return Err(HapError::Size {
            got: out.data.len(),
            want,
            w: width,
            h: height,
        });
    }
    Ok(())
}

/// "Complex" compression: decode instructions, then chunks.
fn decode_chunks(body: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<(), HapError> {
    let (kind, instructions, data) = section(body)?;
    if kind != 0x01 {
        return Err(HapError::Unsupported(kind));
    }
    let (mut compressors, mut sizes, mut offsets): (&[u8], Vec<usize>, Option<Vec<usize>>) =
        (&[], Vec::new(), None);
    let mut rest = instructions;
    while !rest.is_empty() {
        let (t, b, r) = section(rest)?;
        let u32s = || -> Vec<usize> {
            b.chunks_exact(4)
                .map(|c| u32::from_le_bytes(c.try_into().expect("4 bytes")) as usize)
                .collect()
        };
        match t {
            0x02 => compressors = b,
            0x03 => sizes = u32s(),
            0x04 => offsets = Some(u32s()),
            _ => {}
        }
        rest = r;
    }
    if compressors.len() != sizes.len() {
        return Err(HapError::Truncated);
    }
    let mut at = 0usize;
    for (i, (&c, &size)) in compressors.iter().zip(&sizes).enumerate() {
        let start = offsets
            .as_ref()
            .map_or(at, |o| o.get(i).copied().unwrap_or(at));
        let chunk = data.get(start..start + size).ok_or(HapError::Truncated)?;
        match c {
            0x0A if out.len() + chunk.len() <= limit => out.extend_from_slice(chunk),
            0x0A => return Err(HapError::Truncated),
            0x0B => snappy(chunk, out, limit)?,
            other => return Err(HapError::Unsupported(other)),
        }
        at = start + size;
    }
    Ok(())
}

impl HapFormat {
    /// The section type's low nibble for this format, if HAP can hold it.
    fn type_code(self) -> Option<u8> {
        Some(match self {
            Self::Bc1 => 0xB,
            Self::Bc3 => 0xE,
            Self::YCoCgBc3 => 0xF,
            Self::Bc7 => 0xC,
            Self::Bc4 => 0x1,
            Self::Rgba8 | Self::Rgba16F => return None,
        })
    }

    /// The QuickTime sample description fourcc of a movie of this format.
    pub fn fourcc(self) -> Option<[u8; 4]> {
        Some(match self {
            Self::Bc1 => *b"Hap1",
            Self::Bc3 => *b"Hap5",
            Self::YCoCgBc3 => *b"HapY",
            Self::Bc7 => *b"Hap7",
            Self::Bc4 => *b"HapA",
            Self::Rgba8 | Self::Rgba16F => return None,
        })
    }
}

/// Frames of block data at least this large go in chunks.
const CHUNK_FROM: usize = 1 << 20;
/// Target bytes a chunk, and the most chunks a frame.
const CHUNK_BYTES: usize = 256 << 10;
const MAX_CHUNKS: usize = 64;

/// Makes HAP frames; its buffers are reused from frame to frame.
pub struct Encoder {
    snappy: snap::raw::Encoder,
    scratch: Vec<u8>,
    compressed: Vec<u8>,
}

impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("hap::Encoder").finish_non_exhaustive()
    }
}

/// Appends a section header for `size` bytes of `kind`.
fn put_header(out: &mut Vec<u8>, size: usize, kind: u8) {
    if size < 1 << 24 {
        out.extend_from_slice(&(size as u32).to_le_bytes()[..3]);
        out.push(kind);
    } else {
        out.extend_from_slice(&[0, 0, 0, kind]);
        out.extend_from_slice(&(size as u32).to_le_bytes());
    }
}

/// The bytes a section header for `size` takes.
fn header_len(size: usize) -> usize {
    if size < 1 << 24 { 4 } else { 8 }
}

impl Default for Encoder {
    fn default() -> Self {
        Self {
            snappy: snap::raw::Encoder::new(),
            scratch: Vec::new(),
            compressed: Vec::new(),
        }
    }
}

impl Encoder {
    /// Writes into `out` (cleared first) the frame holding `blocks`, the
    /// whole image's blocks in `format`, rows of blocks top to bottom.
    /// `blocks` must be a whole number of blocks.
    pub fn encode(
        &mut self,
        format: HapFormat,
        blocks: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), HapError> {
        let code = format.type_code().ok_or(HapError::Unsupported(0))?;
        let block = format.block_bytes();
        if !blocks.len().is_multiple_of(block) || blocks.len() > u32::MAX as usize {
            return Err(HapError::Truncated);
        }
        out.clear();
        if blocks.len() < CHUNK_FROM {
            let compressed = self.compress(blocks)?;
            match compressed {
                Some(c) => {
                    put_header(out, c, 0xB0 | code);
                    out.extend_from_slice(&self.compressed[..c]);
                }
                None => {
                    put_header(out, blocks.len(), 0xA0 | code);
                    out.extend_from_slice(blocks);
                }
            }
            return Ok(());
        }
        // Chunks on block boundaries, about CHUNK_BYTES each.
        let count = blocks.len().div_ceil(CHUNK_BYTES).clamp(1, MAX_CHUNKS);
        let per = blocks.len().div_ceil(count).div_ceil(block) * block;
        let mut compressors = [0u8; MAX_CHUNKS];
        let mut sizes = [0u32; MAX_CHUNKS];
        self.scratch.clear();
        let mut n = 0;
        for chunk in blocks.chunks(per) {
            match self.compress(chunk)? {
                Some(c) => {
                    compressors[n] = 0x0B;
                    sizes[n] = c as u32;
                    self.scratch.extend_from_slice(&self.compressed[..c]);
                }
                None => {
                    compressors[n] = 0x0A;
                    sizes[n] = chunk.len() as u32;
                    self.scratch.extend_from_slice(chunk);
                }
            }
            n += 1;
        }
        // Decode instructions: the compressor table and the chunk sizes.
        let table = header_len(n) + n;
        let size_table = header_len(4 * n) + 4 * n;
        let instructions = table + size_table;
        let body = header_len(instructions) + instructions + self.scratch.len();
        put_header(out, body, 0xC0 | code);
        put_header(out, instructions, 0x01);
        put_header(out, n, 0x02);
        out.extend_from_slice(&compressors[..n]);
        put_header(out, 4 * n, 0x03);
        for s in &sizes[..n] {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out.extend_from_slice(&self.scratch);
        Ok(())
    }

    /// Snappy into `self.compressed`: its length, or `None` where it is
    /// not smaller.
    fn compress(&mut self, data: &[u8]) -> Result<Option<usize>, HapError> {
        let max = snap::raw::max_compress_len(data.len());
        if self.compressed.len() < max {
            self.compressed.resize(max, 0);
        }
        let n = self
            .snappy
            .compress(data, &mut self.compressed)
            .map_err(|e| HapError::Snappy(e.to_string()))?;
        Ok((n < data.len()).then_some(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_headers_short_and_long() {
        let mut short = vec![3, 0, 0, 0xAB, 1, 2, 3, 9];
        let (t, b, r) = section(&short).unwrap();
        assert_eq!((t, b, r), (0xAB, &[1u8, 2, 3][..], &[9u8][..]));
        short.truncate(5);
        assert_eq!(section(&short), Err(HapError::Truncated));
        let long = [0, 0, 0, 0xBE, 2, 0, 0, 0, 7, 8];
        assert_eq!(section(&long).unwrap(), (0xBE, &[7u8, 8][..], &[][..]));
    }

    #[test]
    fn uncompressed_frame_size_is_checked() {
        let w = 8;
        let h = 4;
        let mut frame = vec![16, 0, 0, 0xAB];
        frame.extend([0u8; 16]);
        let mut out = HapFrame {
            format: HapFormat::Bc1,
            data: Vec::new(),
        };
        decode(&frame, w, h, &mut out).unwrap();
        assert_eq!(out.data.len(), 16);
        assert!(matches!(
            decode(&frame, 16, 4, &mut out),
            Err(HapError::Size { want: 32, .. })
        ));
        assert_eq!(
            decode(&[1, 0, 0, 0x55, 0], 4, 4, &mut out),
            Err(HapError::Unsupported(0x55))
        );
    }

    /// Frames made by [`Encoder`] decode to the blocks they hold: small
    /// (one snappy section), large (chunks), and data snappy cannot shrink.
    #[test]
    fn encoded_frames_decode_to_their_blocks() {
        let mut enc = Encoder::default();
        let mut frame = Vec::new();
        let mut out = HapFrame {
            format: HapFormat::Bc1,
            data: Vec::new(),
        };
        // 64×32 of a repeating block, and 1920×1080 of a pattern.
        let small: Vec<u8> = [1u8, 2, 3, 4, 5, 6, 7, 8].repeat(16 * 8);
        enc.encode(HapFormat::Bc1, &small, &mut frame).unwrap();
        assert_eq!(frame[3], 0xBB, "snappy, BC1");
        decode(&frame, 64, 32, &mut out).unwrap();
        assert_eq!(out.data, small);

        let (w, h) = (1920u32, 1080u32);
        let n = (w / 4 * h / 4 * 16) as usize;
        let mut x = 1u32;
        let big: Vec<u8> = (0..n)
            .map(|i| {
                if i % 64 < 32 {
                    (i / 64) as u8
                } else {
                    x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (x >> 24) as u8
                }
            })
            .collect();
        enc.encode(HapFormat::YCoCgBc3, &big, &mut frame).unwrap();
        assert_eq!(frame[3] & 0xF0, 0xC0, "chunks");
        decode(&frame, w, h, &mut out).unwrap();
        assert_eq!(out.format, HapFormat::YCoCgBc3);
        assert!(out.data == big, "chunked frame round trip");

        // Noise snappy cannot shrink is stored as it is.
        let noise: Vec<u8> = (0..4096u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        enc.encode(HapFormat::Bc3, &noise, &mut frame).unwrap();
        decode(&frame, 64, 64, &mut out).unwrap();
        assert_eq!(out.data, noise);
        assert!(enc.encode(HapFormat::Bc1, &[0; 7], &mut frame).is_err());
    }

    /// A section of 2^24 bytes or more takes the 8-byte header, which
    /// [`decode`] reads back.
    #[test]
    fn large_sections_take_the_long_header() {
        let size = 1usize << 24;
        let mut out = Vec::new();
        put_header(&mut out, size, 0xAB);
        assert_eq!(out, [0, 0, 0, 0xAB, 0, 0, 0, 1]);
        assert_eq!(header_len(size), 8);
        assert_eq!(header_len(size - 1), 4);
        out.resize(8 + size, 7);
        let (kind, body, rest) = section(&out).unwrap();
        assert_eq!((kind, body.len(), rest.len()), (0xAB, size, 0));
    }
}
