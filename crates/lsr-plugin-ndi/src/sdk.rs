//! The part of the NDI C interface (version 6) this plugin calls, declared
//! here from its published description, and the runtime library opened at
//! run time. Checked against the runtime itself by the crate's ignored test.

use std::ffi::{c_char, c_void};
use std::path::Path;

/// The runtime library's file name.
pub const LIBRARY: &str = if cfg!(target_os = "macos") {
    "libndi.dylib"
} else if cfg!(windows) {
    "Processing.NDI.Lib.x64.dll"
} else {
    "libndi.so.6"
};

/// A finder, a sender or a receiver.
pub type Handle = *mut c_void;

const fn four_cc(c: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*c)
}
/// 8-bit pixels with alpha, not multiplied in, and with an unused byte.
pub const RGBA: u32 = four_cc(b"RGBA");
pub const RGBX: u32 = four_cc(b"RGBX");

/// `NDIlib_frame_type_e`.
pub const FRAME_VIDEO: i32 = 1;
pub const FRAME_STATUS: i32 = 100;
pub const FRAME_SOURCE: i32 = 101;
/// `NDIlib_recv_color_format_e`: RGBX, or RGBA for a source with alpha.
pub const COLOURS_RGBX_RGBA: i32 = 2;
/// `NDIlib_recv_bandwidth_e`.
pub const BANDWIDTH_LOWEST: i32 = 0;
pub const BANDWIDTH_HIGHEST: i32 = 100;
/// `NDIlib_frame_format_type_progressive`.
const PROGRESSIVE: i32 = 1;
/// `NDIlib_send_timecode_synthesize`: NDI stamps the frame.
const TIMECODE_NOW: i64 = i64::MAX;

/// `NDIlib_source_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Source {
    pub name: *const c_char,
    pub address: *const c_char,
}

/// `NDIlib_video_frame_v2_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VideoFrame {
    pub width: i32,
    pub height: i32,
    pub four_cc: u32,
    pub rate_n: i32,
    pub rate_d: i32,
    /// 0: square pixels.
    pub aspect: f32,
    pub format: i32,
    pub timecode: i64,
    pub pixels: *mut u8,
    pub stride: i32,
    pub metadata: *const c_char,
    pub timestamp: i64,
}

impl VideoFrame {
    pub fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            four_cc: 0,
            rate_n: 60,
            rate_d: 1,
            aspect: 0.0,
            format: PROGRESSIVE,
            timecode: TIMECODE_NOW,
            pixels: std::ptr::null_mut(),
            stride: 0,
            metadata: std::ptr::null(),
            timestamp: 0,
        }
    }
}

/// `NDIlib_send_create_t`.
#[repr(C)]
pub struct SendCreate {
    pub name: *const c_char,
    pub groups: *const c_char,
    pub clock_video: bool,
    pub clock_audio: bool,
}

/// `NDIlib_recv_create_v3_t`.
#[repr(C)]
pub struct RecvCreate {
    pub source: Source,
    pub colours: i32,
    pub bandwidth: i32,
    pub fields: bool,
    pub name: *const c_char,
}

// The layouts C gives them where pointers have 8 bytes.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Source>() == 16);
    assert!(size_of::<VideoFrame>() == 72);
    assert!(std::mem::offset_of!(VideoFrame, timecode) == 32);
    assert!(std::mem::offset_of!(VideoFrame, metadata) == 56);
    assert!(size_of::<SendCreate>() == 24);
    assert!(size_of::<RecvCreate>() == 40);
    assert!(std::mem::offset_of!(RecvCreate, name) == 32);
};

/// The runtime's functions, valid as long as its library is open.
pub struct Runtime {
    _lib: libloading::Library,
    pub version: unsafe extern "C" fn() -> *const c_char,
    pub find_create: unsafe extern "C" fn(*const c_void) -> Handle,
    pub find_destroy: unsafe extern "C" fn(Handle),
    pub find_sources: unsafe extern "C" fn(Handle, *mut u32) -> *const Source,
    pub send_create: unsafe extern "C" fn(*const SendCreate) -> Handle,
    pub send_destroy: unsafe extern "C" fn(Handle),
    pub send_video: unsafe extern "C" fn(Handle, *const VideoFrame),
    pub send_connections: unsafe extern "C" fn(Handle, u32) -> i32,
    pub send_name: unsafe extern "C" fn(Handle) -> *const Source,
    pub recv_create: unsafe extern "C" fn(*const RecvCreate) -> Handle,
    pub recv_destroy: unsafe extern "C" fn(Handle),
    pub recv_capture:
        unsafe extern "C" fn(Handle, *mut VideoFrame, *mut c_void, *mut c_void, u32) -> i32,
    pub recv_free_video: unsafe extern "C" fn(Handle, *const VideoFrame),
    pub recv_connections: unsafe extern "C" fn(Handle) -> i32,
}

impl Runtime {
    /// Opens and starts the runtime at `path`.
    pub fn open(path: &Path) -> Result<Self, String> {
        let shown = path.display();
        // SAFETY: opening a library runs its initialisers: this is NDI's
        // runtime, where its installer puts it or where the user said.
        let lib = unsafe { libloading::Library::new(path) }
            .map_err(|e| format!("{shown}: cannot load the NDI\u{ae} runtime: {e}"))?;
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: the type of the field it goes to is the one the
                // interface declares for this name.
                *unsafe { lib.get(concat!($name, "\0").as_bytes()) }
                    .map_err(|e| format!("{shown}: not an NDI\u{ae} 6 runtime: {e}"))?
            };
        }
        let initialize: unsafe extern "C" fn() -> bool = function!("NDIlib_initialize");
        let runtime = Self {
            version: function!("NDIlib_version"),
            find_create: function!("NDIlib_find_create_v2"),
            find_destroy: function!("NDIlib_find_destroy"),
            find_sources: function!("NDIlib_find_get_current_sources"),
            send_create: function!("NDIlib_send_create"),
            send_destroy: function!("NDIlib_send_destroy"),
            send_video: function!("NDIlib_send_send_video_v2"),
            send_connections: function!("NDIlib_send_get_no_connections"),
            send_name: function!("NDIlib_send_get_source_name"),
            recv_create: function!("NDIlib_recv_create_v3"),
            recv_destroy: function!("NDIlib_recv_destroy"),
            recv_capture: function!("NDIlib_recv_capture_v3"),
            recv_free_video: function!("NDIlib_recv_free_video_v2"),
            recv_connections: function!("NDIlib_recv_get_no_connections"),
            _lib: lib,
        };
        // SAFETY: the first call into the runtime, as it asks for.
        if unsafe { initialize() } {
            Ok(runtime)
        } else {
            Err(format!(
                "{shown}: the NDI\u{ae} runtime does not run on this computer's processor"
            ))
        }
    }
}
