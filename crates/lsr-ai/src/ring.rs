//! Shared-memory frame ring: a memory-mapped file of fixed-size RGBA8 slots
//! shared by the app and an AI Host. This is the frame transport available on
//! every OS; zero-copy GPU handles (CUDA IPC on Windows + NVIDIA) are an
//! optional faster transport negotiated through `Capabilities::transports`.
//!
//! The ring does no locking: ownership of a slot is handed over by control
//! messages (`frame.submit` gives the host the input slot and lends it the
//! output slot; the response hands the output slot back). Each slot carries
//! the sequence ID of the frame it holds, so a reader can reject stale data.
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! 0   magic "LSRRING1"        8 bytes
//! 8   version      u32        = 1
//! 12  slot_count   u32
//! 16  slot_bytes   u64        payload capacity per slot (multiple of 64)
//! 24  width        u32
//! 28  height       u32
//! 32  format       u32        1 = RGBA8 unorm
//! 36  reserved                up to 64
//! 64  slot 0: seq u64 · len u64 · reserved to 64 · payload[slot_bytes]
//!     slot 1 ...
//! ```

use std::fs::{File, OpenOptions};
use std::io;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};

use memmap2::MmapMut;

pub const MAGIC: &[u8; 8] = b"LSRRING1";
pub const VERSION: u32 = 1;
pub const FORMAT_RGBA8: u32 = 1;
const HEADER: usize = 64;
const SLOT_HEADER: usize = 64;

/// Geometry of a ring of RGBA8 frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingLayout {
    pub slot_count: u32,
    pub width: u32,
    pub height: u32,
}

impl RingLayout {
    pub const fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    const fn slot_bytes(&self) -> usize {
        self.frame_bytes().next_multiple_of(64)
    }

    const fn slot_stride(&self) -> usize {
        SLOT_HEADER + self.slot_bytes()
    }

    pub const fn file_len(&self) -> usize {
        HEADER + self.slot_count as usize * self.slot_stride()
    }
}

/// A mapped frame ring. The creator owns the backing file (owner-only on
/// Unix) and deletes it on drop.
#[derive(Debug)]
pub struct FrameRing {
    /// Dropped by hand before the file is removed (Windows will not
    /// delete a mapped file).
    map: ManuallyDrop<MmapMut>,
    layout: RingLayout,
    path: PathBuf,
    owner: bool,
}

/// A fresh path for a ring file that nobody can predict (128 random bits):
/// `/dev/shm` on Linux (RAM-backed), the temp directory elsewhere (on
/// Windows that is the user's own).
pub fn default_ring_path() -> PathBuf {
    let dir = if cfg!(target_os = "linux") && Path::new("/dev/shm").is_dir() {
        PathBuf::from("/dev/shm")
    } else {
        std::env::temp_dir()
    };
    let suffix = crate::hmac::nonce().expect("the operating system's random source failed");
    dir.join(format!("lasair-ring-{}", crate::hmac::to_hex(&suffix)))
}

/// Opens a new file at `path` for reading and writing: fails if anything
/// exists there, a link included (it is never followed), and on Unix only
/// the owner may read or write it from the start.
fn create_new(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

impl FrameRing {
    /// Creates the ring file and writes its header. The file must not exist
    /// yet (see [`default_ring_path`]); it is removed on drop.
    pub fn create(path: impl Into<PathBuf>, layout: RingLayout) -> io::Result<Self> {
        let path = path.into();
        let file = create_new(&path)?;
        let mapped = file.set_len(layout.file_len() as u64).and_then(|()| {
            // SAFETY: the file was just created at the right size. Other
            // processes may map it concurrently; slot ownership is coordinated
            // by the control protocol, so no byte is written by one side while
            // the other reads it.
            unsafe { MmapMut::map_mut(&file) }
        });
        let mut map = match mapped {
            Ok(map) => map,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        };
        map[0..8].copy_from_slice(MAGIC);
        map[8..12].copy_from_slice(&VERSION.to_le_bytes());
        map[12..16].copy_from_slice(&layout.slot_count.to_le_bytes());
        map[16..24].copy_from_slice(&(layout.slot_bytes() as u64).to_le_bytes());
        map[24..28].copy_from_slice(&layout.width.to_le_bytes());
        map[28..32].copy_from_slice(&layout.height.to_le_bytes());
        map[32..36].copy_from_slice(&FORMAT_RGBA8.to_le_bytes());
        Ok(Self {
            map: ManuallyDrop::new(map),
            layout,
            path,
            owner: true,
        })
    }

    /// Maps an existing ring created by another process.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        // SAFETY: see `create`.
        let map = unsafe { MmapMut::map_mut(&file)? };
        let bad = |msg: &str| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {msg}", path.display()),
            )
        };
        if map.len() < HEADER || &map[0..8] != MAGIC {
            return Err(bad("not a Lasair frame ring"));
        }
        let u32_at = |o: usize| u32::from_le_bytes(map[o..o + 4].try_into().expect("4 bytes"));
        if u32_at(8) != VERSION || u32_at(32) != FORMAT_RGBA8 {
            return Err(bad("unsupported ring version or format"));
        }
        let layout = RingLayout {
            slot_count: u32_at(12),
            width: u32_at(24),
            height: u32_at(28),
        };
        if map.len() < layout.file_len() {
            return Err(bad("file shorter than its header declares"));
        }
        Ok(Self {
            map: ManuallyDrop::new(map),
            layout,
            path,
            owner: false,
        })
    }

    /// Takes the file's name away once every process that needs it has it
    /// mapped (Unix; the maps stay): nothing is left behind however this
    /// process ends. Elsewhere the file goes on drop.
    pub fn unlink(&mut self) {
        if cfg!(unix) && self.owner && std::fs::remove_file(&self.path).is_ok() {
            self.owner = false;
        }
    }

    pub fn layout(&self) -> RingLayout {
        self.layout
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn slot_offset(&self, slot: u32) -> usize {
        assert!(slot < self.layout.slot_count, "slot {slot} out of range");
        HEADER + slot as usize * self.layout.slot_stride()
    }

    /// Sequence ID currently stored in `slot`.
    pub fn seq(&self, slot: u32) -> u64 {
        let o = self.slot_offset(slot);
        u64::from_le_bytes(self.map[o..o + 8].try_into().expect("8 bytes"))
    }

    /// The frame pixels in `slot` (RGBA8, `width * height * 4` bytes).
    pub fn frame(&self, slot: u32) -> &[u8] {
        let o = self.slot_offset(slot) + SLOT_HEADER;
        &self.map[o..o + self.layout.frame_bytes()]
    }

    /// Writable pixels of `slot`, for filling a frame in place without a copy.
    pub fn frame_mut(&mut self, slot: u32) -> &mut [u8] {
        let o = self.slot_offset(slot) + SLOT_HEADER;
        let len = self.layout.frame_bytes();
        &mut self.map[o..o + len]
    }

    /// Stamps `slot` with the sequence ID of the frame it now holds.
    pub fn set_seq(&mut self, slot: u32, seq: u64) {
        let o = self.slot_offset(slot);
        let len = self.layout.frame_bytes() as u64;
        self.map[o..o + 8].copy_from_slice(&seq.to_le_bytes());
        self.map[o + 8..o + 16].copy_from_slice(&len.to_le_bytes());
    }
}

impl Drop for FrameRing {
    fn drop(&mut self) {
        // SAFETY: `map` is not used again; this is the only place it is dropped.
        unsafe { ManuallyDrop::drop(&mut self.map) };
        if self.owner {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: RingLayout = RingLayout {
        slot_count: 3,
        width: 5,
        height: 3,
    };

    #[test]
    fn layout_is_aligned() {
        assert_eq!(LAYOUT.frame_bytes(), 60);
        assert_eq!(LAYOUT.slot_bytes(), 64);
        assert_eq!(LAYOUT.file_len(), 64 + 3 * 128);
    }

    #[test]
    fn create_write_open_read() {
        let path = default_ring_path();
        let mut ring = FrameRing::create(&path, LAYOUT).unwrap();
        ring.frame_mut(2)
            .iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = i as u8);
        ring.set_seq(2, 42);

        let other = FrameRing::open(&path).unwrap();
        assert_eq!(other.layout(), LAYOUT);
        assert_eq!(other.seq(2), 42);
        assert_eq!(other.frame(2)[59], 59);
        assert_eq!(other.seq(0), 0);

        drop(other);
        drop(ring);
        assert!(!path.exists(), "owner removes the ring file");
    }

    #[test]
    fn open_rejects_foreign_file() {
        let path = default_ring_path();
        std::fs::write(&path, vec![0u8; 256]).unwrap();
        let err = FrameRing::open(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn ring_paths_are_unpredictable() {
        let (a, b) = (default_ring_path(), default_ring_path());
        assert_ne!(a, b);
        let name = a.file_name().unwrap().to_str().unwrap();
        let suffix = name.strip_prefix("lasair-ring-").unwrap();
        assert_eq!(suffix.len(), 32, "{name}");
        assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
    }

    #[test]
    fn create_refuses_an_existing_file_and_leaves_it_alone() {
        let path = default_ring_path();
        std::fs::write(&path, b"someone else's").unwrap();
        let err = FrameRing::create(&path, LAYOUT).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"someone else's");
        std::fs::remove_file(&path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn create_never_follows_a_link() {
        let target = default_ring_path();
        std::fs::write(&target, b"target").unwrap();
        let link = default_ring_path();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = FrameRing::create(&link, LAYOUT).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&target).unwrap(), b"target");
        // A dangling link is refused too, and nothing appears at its target.
        std::fs::remove_file(&target).unwrap();
        assert!(FrameRing::create(&link, LAYOUT).is_err());
        assert!(!target.exists());
        std::fs::remove_file(&link).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_may_read_the_ring() {
        use std::os::unix::fs::PermissionsExt;
        let ring = FrameRing::create(default_ring_path(), LAYOUT).unwrap();
        let mode = std::fs::metadata(ring.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "mode {mode:o}");
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn slot_bounds_checked() {
        let ring = FrameRing::create(default_ring_path(), LAYOUT).unwrap();
        let _ = ring.frame(3);
    }
}
