//! Video through FFmpeg (PRD A23, A51), with the `ffmpeg` feature.
//!
//! The C shims (`ffmpeg_shim.c`, `ffmpeg_encode.c`) are compiled against
//! the installed FFmpeg headers and linked to its shared libraries, so no
//! FFmpeg struct is described by hand here. A [`Decoder`] addresses frames
//! by index in display order and decodes them to RGBA8, or to RGBA half
//! floats where the video has more ([`Decoder::deep`]); hardware decoding
//! is used when the platform supports the codec, with software as the
//! fallback. An [`Encoder`] writes RGBA8 frames to a `.mov` or `.mp4` with
//! an encoder named by the caller (only LGPL ones: [`super::record`]).

use std::ffi::{CStr, c_char, c_int, c_uint};
use std::path::Path;
use std::ptr::NonNull;

#[repr(C)]
struct RawVideo {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn lsr_video_open(
        path: *const c_char,
        hardware: c_int,
        deep: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut RawVideo;
    fn lsr_video_close(v: *mut RawVideo);
    fn lsr_video_info(
        v: *const RawVideo,
        width: *mut c_int,
        height: *mut c_int,
        frames: *mut i64,
        times: *mut *const f64,
        codec: *mut *const c_char,
        hw: *mut *const c_char,
        deep: *mut c_int,
        transfer: *mut c_int,
    );
    fn lsr_video_frame(
        v: *mut RawVideo,
        index: i64,
        rgba: *mut u8,
        err: *mut c_char,
        errlen: c_int,
    ) -> c_int;
    fn lsr_video_white(v: *const RawVideo) -> c_int;
    fn lsr_video_avcodec_version() -> c_uint;
}

/// The linked libavcodec's version (major, minor, micro).
pub fn avcodec_version() -> (u32, u32, u32) {
    // SAFETY: a plain call into FFmpeg with no arguments.
    let v = unsafe { lsr_video_avcodec_version() };
    (v >> 16, (v >> 8) & 0xff, v & 0xff)
}

/// One video stream, decoded on the calling thread.
#[derive(Debug)]
pub struct Decoder {
    raw: NonNull<RawVideo>,
    pub width: u32,
    pub height: u32,
    /// Start time of each frame in seconds, in display order.
    pub times: Vec<f64>,
    pub codec: String,
    /// The hardware decoder in use (`videotoolbox`, `d3d11va`, …), if any.
    pub hardware: Option<String>,
    /// Frames come out as half floats, 8 bytes a pixel (else RGBA8).
    pub deep: bool,
    /// The curve its values are encoded with.
    pub transfer: super::Transfer,
    /// Deep frames' samples to halves, made at the first one.
    halves: Option<crate::half::Unorm16>,
}

// SAFETY: the handle is used from one thread at a time (`&mut self`), which
// is all FFmpeg requires of a format and codec context.
unsafe impl Send for Decoder {}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: `raw` came from `lsr_video_open` and is closed once.
        unsafe { lsr_video_close(self.raw.as_ptr()) };
    }
}

fn message(buf: &[c_char]) -> String {
    // SAFETY: the shim always writes a NUL-terminated string into `buf`
    // (it was zeroed, and snprintf terminates).
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// Whether FFmpeg would read `text` as a URL (`http://…`, `concat:…`,
/// `file:…`) rather than a file path: it starts with a scheme of two or
/// more characters and a colon, or a scheme with options after a comma
/// (`subfile,,start,0,end,0,,:…`). (Every FFmpeg protocol name is longer
/// than one letter, so `C:\…` stays a path.)
fn looks_like_url(text: &str) -> bool {
    let len = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
        .unwrap_or(text.len());
    let rest = &text[len..];
    len >= 2
        && text.starts_with(|c: char| c.is_ascii_alphabetic())
        && (rest.starts_with(':') || (rest.starts_with(',') && rest.contains(':')))
}

/// Refuses a path FFmpeg would read as a URL.
fn file_only(text: &str, what: &str) -> Result<(), String> {
    if looks_like_url(text) {
        return Err(format!("{text}: not a file ({what})"));
    }
    Ok(())
}

impl Decoder {
    /// Opens `path`, scanning its video packets for frame times. `hardware`
    /// allows a hardware decoder. Only local files are opened: a URL is
    /// refused here, and the shim allows FFmpeg only its `file` protocol.
    /// With `deep` a video of more than 8 bits a channel is decoded to half
    /// floats; an HDR one of more than 8 bits always is.
    pub fn open(path: &Path, hardware: bool, deep: bool) -> Result<Self, String> {
        // FFmpeg takes UTF-8 paths (converting to wide strings on Windows).
        let text = path
            .to_str()
            .ok_or_else(|| format!("{}: the path is not valid UTF-8", path.display()))?;
        file_only(text, "movies are read from files only")?;
        Self::open_text(text, hardware, deep)
    }

    /// [`Self::open`] without the URL check: the shim's whitelist alone.
    fn open_text(text: &str, hardware: bool, deep: bool) -> Result<Self, String> {
        let c_path = std::ffi::CString::new(text).map_err(|_| "a NUL in the path".to_owned())?;
        let mut err = [0 as c_char; 512];
        // SAFETY: valid NUL-terminated path; `err` is writable for its length.
        let raw = unsafe {
            lsr_video_open(
                c_path.as_ptr(),
                c_int::from(hardware),
                c_int::from(deep),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        let raw = NonNull::new(raw).ok_or_else(|| message(&err))?;
        let (mut w, mut h, mut n) = (0, 0, 0i64);
        let (mut deep, mut transfer) = (0, 0);
        let (mut times, mut codec, mut hw) = (std::ptr::null(), std::ptr::null(), std::ptr::null());
        // SAFETY: `raw` is open; the out-pointers are valid.
        unsafe {
            lsr_video_info(
                raw.as_ptr(),
                &mut w,
                &mut h,
                &mut n,
                &mut times,
                &mut codec,
                &mut hw,
                &mut deep,
                &mut transfer,
            );
        }
        let count = usize::try_from(n).unwrap_or(0);
        // SAFETY: `times` holds `n` doubles owned by the handle; `codec` and
        // `hw` are NUL-terminated strings owned by the handle.
        let (times, codec, hw) = unsafe {
            (
                std::slice::from_raw_parts(times, count).to_vec(),
                CStr::from_ptr(codec).to_string_lossy().into_owned(),
                CStr::from_ptr(hw).to_string_lossy().into_owned(),
            )
        };
        Ok(Self {
            raw,
            width: w as u32,
            height: h as u32,
            times,
            codec,
            hardware: (!hw.is_empty()).then_some(hw),
            deep: deep != 0,
            transfer: match transfer {
                1 => super::Transfer::Pq,
                2 => super::Transfer::Hlg,
                _ => super::Transfer::Sdr,
            },
            halves: None,
        })
    }

    pub fn frames(&self) -> usize {
        self.times.len()
    }

    /// Decodes frame `index` into `rgba`, resized to width × height × 4
    /// bytes, or × 8 for the half floats of a [`Self::deep`] one.
    pub fn frame(&mut self, index: usize, rgba: &mut Vec<u8>) -> Result<(), String> {
        let texel = if self.deep { 8 } else { 4 };
        let len = self.width as usize * self.height as usize * texel;
        rgba.resize(len, 0);
        let mut err = [0 as c_char; 512];
        // SAFETY: `rgba` holds width × height × texel bytes, the size the shim
        // writes (it fixes the output size and depth at open); `err` is writable.
        let r = unsafe {
            lsr_video_frame(
                self.raw.as_ptr(),
                index as i64,
                rgba.as_mut_ptr(),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if r != 0 {
            return Err(message(&err));
        }
        if self.deep {
            // SAFETY: a plain read of the open handle.
            let white = unsafe { lsr_video_white(self.raw.as_ptr()) };
            let white = u16::try_from(white).unwrap_or(u16::MAX);
            if self.halves.as_ref().is_none_or(|t| t.white() != white) {
                self.halves = Some(crate::half::Unorm16::new(white));
            }
            self.halves.as_ref().expect("made above").convert(rgba);
        }
        Ok(())
    }
}

#[repr(C)]
struct RawEncoder {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn lsr_encoder_available(name: *const c_char) -> c_int;
    fn lsr_encoder_open(
        path: *const c_char,
        name: *const c_char,
        width: c_int,
        height: c_int,
        fps_num: c_int,
        fps_den: c_int,
        profile: c_int,
        bitrate: i64,
        half: c_int,
        hdr: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut RawEncoder;
    fn lsr_encoder_half_gain(name: *const c_char, profile: c_int, hdr: c_int) -> f64;
    fn lsr_encoder_push(
        e: *mut RawEncoder,
        rgba: *const u8,
        err: *mut c_char,
        errlen: c_int,
    ) -> c_int;
    fn lsr_encoder_finish(e: *mut RawEncoder, err: *mut c_char, errlen: c_int) -> c_int;
    fn lsr_encoder_free(e: *mut RawEncoder);
    fn lsr_packets_open(
        path: *const c_char,
        tag: u32,
        width: c_int,
        height: c_int,
        fps_num: c_int,
        fps_den: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> *mut RawEncoder;
    fn lsr_packets_write(
        e: *mut RawEncoder,
        data: *const u8,
        len: c_int,
        err: *mut c_char,
        errlen: c_int,
    ) -> c_int;
}

/// Whether the linked FFmpeg has an encoder called `name`.
pub fn encoder_available(name: &str) -> bool {
    let Ok(c) = std::ffi::CString::new(name) else {
        return false;
    };
    // SAFETY: a NUL-terminated name; the shim only looks it up.
    unsafe { lsr_encoder_available(c.as_ptr()) != 0 }
}

/// What a 16-bit float frame's RGB must be multiplied by so the FFmpeg
/// encoder `encoder` (with ProRes `profile`) receives it at the levels of
/// an 8-bit frame: measured through swscale, which in FFmpeg 9 converts
/// 16-bit RGB with a gain of 256/255. 1 when there is nothing to correct
/// or it cannot be measured.
pub fn half_gain(encoder: &str, profile: i32, hdr: bool) -> f64 {
    let Ok(c) = std::ffi::CString::new(encoder) else {
        return 1.0;
    };
    // SAFETY: a NUL-terminated name; the shim allocates and frees its own.
    unsafe { lsr_encoder_half_gain(c.as_ptr(), profile, c_int::from(hdr)) }
}

/// One video stream written to a file, on the calling thread. Dropping it
/// without [`Encoder::finish`] leaves the file without its trailer.
#[derive(Debug)]
pub struct Encoder {
    raw: Option<NonNull<RawEncoder>>,
    // Private: the length check before each push reads them, and the shim
    // was opened with them.
    width: u32,
    height: u32,
    /// The FFmpeg encoder's name.
    pub encoder: String,
    /// The frames are RGBA 16-bit floats, 8 bytes a pixel (else RGBA8).
    half: bool,
}

// SAFETY: the handle is used from one thread at a time (`&mut self`),
// which is all FFmpeg requires of a format and codec context.
unsafe impl Send for Encoder {}

impl Drop for Encoder {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: `raw` came from `lsr_encoder_open` and is freed once.
            unsafe { lsr_encoder_free(raw.as_ptr()) };
        }
    }
}

impl Encoder {
    /// Opens `path` (`.mov` or `.mp4`) for `width` × `height` RGBA frames
    /// at `fps.0 / fps.1` frames per second with the FFmpeg encoder
    /// `encoder`. `profile` is the ProRes profile for `prores_ks` (2
    /// standard, 3 HQ, 4 4444); `bitrate` (bit/s) is for H.264 and H.265.
    /// With `half` the frames are RGBA 16-bit floats (little-endian, 8
    /// bytes a pixel; a 16-bit project, PRD A112), else RGBA8. With `hdr`
    /// they hold PQ values of BT.2020 primaries ([`super::hdr`]), and the
    /// file is 10-bit and says so.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        path: &Path,
        encoder: &str,
        (width, height): (u32, u32),
        fps: (u32, u32),
        profile: i32,
        bitrate: u64,
        half: bool,
        hdr: bool,
    ) -> Result<Self, String> {
        let text = path
            .to_str()
            .ok_or_else(|| format!("{}: the path is not valid UTF-8", path.display()))?;
        file_only(text, "recordings are written to files only")?;
        let c_path = std::ffi::CString::new(text).map_err(|_| "a NUL in the path".to_owned())?;
        let c_name =
            std::ffi::CString::new(encoder).map_err(|_| "a NUL in the encoder name".to_owned())?;
        let int = |v: u32| c_int::try_from(v).map_err(|_| format!("{v} is too large"));
        let mut err = [0 as c_char; 512];
        // SAFETY: valid NUL-terminated strings; `err` is writable for its length.
        let raw = unsafe {
            lsr_encoder_open(
                c_path.as_ptr(),
                c_name.as_ptr(),
                int(width)?,
                int(height)?,
                int(fps.0)?,
                int(fps.1)?,
                profile,
                i64::try_from(bitrate).unwrap_or(i64::MAX),
                c_int::from(half),
                c_int::from(hdr),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        let raw = NonNull::new(raw).ok_or_else(|| format!("{encoder}: {}", message(&err)))?;
        Ok(Self {
            raw: Some(raw),
            width,
            height,
            encoder: encoder.to_owned(),
            half,
        })
    }

    /// The frame size it was opened for.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Encodes one tightly packed frame of the opened size and format.
    pub fn push(&mut self, rgba: &[u8]) -> Result<(), String> {
        let texel = if self.half { 8 } else { 4 };
        let len = self.width as usize * self.height as usize * texel;
        if rgba.len() != len {
            return Err(format!("a frame of {} bytes, expected {len}", rgba.len()));
        }
        let raw = self.raw.ok_or("the encoder is finished")?;
        let mut err = [0 as c_char; 512];
        // SAFETY: `rgba` holds width × height × 4 bytes, the size the shim
        // reads; `err` is writable.
        let r = unsafe {
            lsr_encoder_push(
                raw.as_ptr(),
                rgba.as_ptr(),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if r == 0 { Ok(()) } else { Err(message(&err)) }
    }

    /// Flushes the encoder and writes the file's trailer.
    pub fn finish(mut self) -> Result<(), String> {
        let raw = self.raw.take().ok_or("the encoder is finished")?;
        let mut err = [0 as c_char; 512];
        // SAFETY: `raw` is open; the shim frees it whatever the result.
        let r = unsafe { lsr_encoder_finish(raw.as_ptr(), err.as_mut_ptr(), err.len() as c_int) };
        if r == 0 { Ok(()) } else { Err(message(&err)) }
    }
}

/// A stream of frames encoded by the caller (HAP, PRD A51), written to a
/// `.mov` by FFmpeg's muxer: in fragments, so a file cut short still
/// plays, as the encoders' files do. Dropping it without
/// [`PacketWriter::finish`] leaves the file without its trailer.
#[derive(Debug)]
pub struct PacketWriter {
    raw: Option<NonNull<RawEncoder>>,
}

// SAFETY: as for `Encoder`, used from one thread at a time.
unsafe impl Send for PacketWriter {}

impl Drop for PacketWriter {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: `raw` came from `lsr_packets_open` and is freed once.
            unsafe { lsr_encoder_free(raw.as_ptr()) };
        }
    }
}

impl PacketWriter {
    /// Opens `path` for `width` × `height` frames whose sample
    /// description is `fourcc` (`Hap1`, `Hap5`, `HapY`), at `fps.0 /
    /// fps.1` frames a second.
    pub fn open(
        path: &Path,
        fourcc: [u8; 4],
        (width, height): (u32, u32),
        fps: (u32, u32),
    ) -> Result<Self, String> {
        let text = path
            .to_str()
            .ok_or_else(|| format!("{}: the path is not valid UTF-8", path.display()))?;
        file_only(text, "recordings are written to files only")?;
        let c_path = std::ffi::CString::new(text).map_err(|_| "a NUL in the path".to_owned())?;
        let int = |v: u32| c_int::try_from(v).map_err(|_| format!("{v} is too large"));
        let mut err = [0 as c_char; 512];
        // SAFETY: a valid NUL-terminated path; `err` is writable for its length.
        let raw = unsafe {
            lsr_packets_open(
                c_path.as_ptr(),
                u32::from_le_bytes(fourcc),
                int(width)?,
                int(height)?,
                int(fps.0)?,
                int(fps.1)?,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        let raw = NonNull::new(raw).ok_or_else(|| message(&err))?;
        Ok(Self { raw: Some(raw) })
    }

    /// Writes one frame, a keyframe.
    pub fn write(&mut self, frame: &[u8]) -> Result<(), String> {
        let raw = self.raw.ok_or("the writer is finished")?;
        let len = c_int::try_from(frame.len()).map_err(|_| "a frame over 2 GB".to_owned())?;
        let mut err = [0 as c_char; 512];
        // SAFETY: `frame` holds `len` bytes, which the shim copies; `err`
        // is writable.
        let r = unsafe {
            lsr_packets_write(
                raw.as_ptr(),
                frame.as_ptr(),
                len,
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if r == 0 { Ok(()) } else { Err(message(&err)) }
    }

    /// Writes the file's trailer.
    pub fn finish(mut self) -> Result<(), String> {
        let raw = self.raw.take().ok_or("the writer is finished")?;
        let mut err = [0 as c_char; 512];
        // SAFETY: `raw` is open; the shim frees it whatever the result.
        let r = unsafe { lsr_encoder_finish(raw.as_ptr(), err.as_mut_ptr(), err.len() as c_int) };
        if r == 0 { Ok(()) } else { Err(message(&err)) }
    }
}

#[cfg(test)]
mod tests {
    use super::{Decoder, Encoder, looks_like_url};

    #[test]
    fn urls_are_told_from_paths() {
        for url in [
            "http://x/a.mp4",
            "concat:a|b",
            "subfile:,,:a",
            "subfile,,start,0,end,0,,:/x.mp4",
            "file:a.mp4",
            "rtmp://h",
            "a+b.c-d:x",
        ] {
            assert!(looks_like_url(url), "{url}");
        }
        for path in [
            "clip.mp4",
            "/movies/a:b.mp4",
            "C:\\movies\\clip.mp4",
            "c:/movies/clip.mp4",
            "./http://x",
            "media/clip:1.mp4",
            "1http:x",
            "clip,1.mp4",
            "",
        ] {
            assert!(!looks_like_url(path), "{path}");
        }
    }

    fn sample() -> String {
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/h264.mp4").to_owned()
    }

    /// Past the Rust check, the shim's whitelist still keeps FFmpeg to its
    /// `file` protocol: these open the sample through another protocol,
    /// which works without the whitelist.
    #[test]
    fn the_shim_allows_only_the_file_protocol() {
        let local = sample();
        for url in [
            format!("subfile,,start,0,end,0,,:{local}"),
            format!("subfile:,,start,0,end,0,,:{local}"),
            format!("concat:{local}"),
        ] {
            assert!(Decoder::open_text(&url, false, false).is_err(), "{url}");
            assert!(Decoder::open(std::path::Path::new(&url), false, false).is_err());
        }
        Decoder::open_text(&local, false, false).unwrap();
        Decoder::open_text(&format!("file:{local}"), false, false).unwrap();
    }

    #[test]
    fn recordings_are_not_sent_to_urls() {
        for url in [
            "http://127.0.0.1:9/out.mov",
            "tcp://127.0.0.1:9",
            "file:out.mov",
        ] {
            let e = Encoder::open(
                std::path::Path::new(url),
                "prores_ks",
                (64, 32),
                (30, 1),
                2,
                0,
                false,
                false,
            )
            .unwrap_err();
            assert!(e.contains("not a file"), "{url}: {e}");
        }
    }
}
