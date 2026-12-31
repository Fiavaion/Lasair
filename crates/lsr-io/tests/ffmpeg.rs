//! Video through FFmpeg (PRD A23): frames by index, in and out of order,
//! with and without hardware decoding, against FFmpeg's own decode of the
//! same clips. Runs with `--features lsr-io/ffmpeg`.
#![cfg(feature = "ffmpeg")]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lsr_io::video::ffmpeg::{Decoder, avcodec_version};
use lsr_io::video::{MoviePlayer, Transfer, hap::HapFormat};

fn data(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// Reference frames 0, 5, 11 and 15, decoded by the FFmpeg CLI to RGBA.
fn reference(stem: &str) -> Vec<(usize, Vec<u8>)> {
    let raw = std::fs::read(data(&format!("{stem}.f0-5-11-15.rgba"))).unwrap();
    let size = 64 * 32 * 4;
    [0, 5, 11, 15]
        .into_iter()
        .zip(raw.chunks_exact(size))
        .map(|(i, f)| (i, f.to_vec()))
        .collect()
}

fn worst(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

const CLIPS: [(&str, &str); 3] = [
    ("h264.mp4", "h264"),
    ("vp9.webm", "vp9"),
    ("prores.mov", "prores"),
];

#[test]
fn frames_by_index_match_ffmpeg_in_any_order() {
    let (major, minor, _) = avcodec_version();
    eprintln!("libavcodec {major}.{minor}");
    for hardware in [false, true] {
        for (file, stem) in CLIPS {
            let mut d = Decoder::open(&data(file), hardware, false).unwrap();
            eprintln!(
                "{file}: {} via {}",
                d.codec,
                d.hardware.as_deref().unwrap_or("software")
            );
            assert_eq!((d.width, d.height, d.frames()), (64, 32, 16), "{file}");
            for (i, t) in d.times.iter().enumerate() {
                assert!(
                    (t - i as f64 / 8.0).abs() < 1e-6,
                    "{file}: frame {i} at {t}"
                );
            }
            let refs = reference(stem);
            let mut rgba = Vec::new();
            // Out of order: seeks backwards and forwards across keyframes.
            for &k in &[2usize, 0, 3, 1] {
                let (i, want) = &refs[k];
                d.frame(*i, &mut rgba).unwrap();
                let w = worst(&rgba, want);
                assert!(w <= 8, "{file} (hw {hardware}): frame {i} differs by {w}");
            }
            // In order, every frame; the references are among them.
            for i in 0..16 {
                d.frame(i, &mut rgba).unwrap();
                if let Some((_, want)) = refs.iter().find(|(r, _)| *r == i) {
                    let w = worst(&rgba, want);
                    assert!(w <= 8, "{file}: sequential frame {i} differs by {w}");
                }
            }
            assert!(d.frame(16, &mut rgba).is_err());
        }
    }
}

#[test]
fn movie_player_plays_other_codecs() {
    let player = MoviePlayer::open(data("h264.mp4"), false);
    let start = Instant::now();
    let refs = reference("h264");
    for (i, want) in &refs {
        player.request(*i);
        let frame = loop {
            if let Some(f) = player.frame(*i) {
                break f;
            }
            assert!(player.error().is_none(), "{:?}", player.error());
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "frame {i} decoded"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(frame.format, HapFormat::Rgba8);
        assert!(worst(&frame.data, want) <= 8);
    }
    let info = player.info().unwrap();
    assert!(info.codec.contains("H.264"), "{}", info.codec);
    assert!((info.duration - 2.0).abs() < 1e-6, "{}", info.duration);
}

/// The red of every pixel of the middle row of a deep frame.
fn middle_row(halves: &[u8], width: usize, height: usize) -> Vec<f32> {
    let row = &halves[height / 2 * width * 8..][..width * 8];
    row.chunks(8)
        .map(|p| lsr_io::half::to_f32(u16::from_le_bytes([p[0], p[1]])))
        .collect()
}

#[test]
fn ten_bit_movies_keep_their_steps() {
    for hardware in [false, true] {
        let mut d = Decoder::open(&data("deep.mov"), hardware, true).unwrap();
        assert!(d.deep && d.transfer == Transfer::Sdr);
        let mut px = Vec::new();
        d.frame(1, &mut px).unwrap();
        assert_eq!(px.len(), 64 * 32 * 8);
        let row = middle_row(&px, 64, 32);
        for (x, v) in row.iter().enumerate() {
            let want = x as f32 / 876.0;
            assert!(
                (v - want).abs() < 1.5 / 876.0,
                "column {x}: {v}, not {want}"
            );
        }
        let mut steps = row.clone();
        steps.dedup();
        assert!(steps.len() > 40, "{} levels in 64 columns", steps.len());
        // Not asked for: 8 bits, as before.
        let mut d = Decoder::open(&data("deep.mov"), hardware, false).unwrap();
        assert!(!d.deep);
        d.frame(1, &mut px).unwrap();
        assert_eq!(px.len(), 64 * 32 * 4);
    }
    // 8-bit movies stay 8-bit, asked or not.
    assert!(!Decoder::open(&data("h264.mp4"), true, true).unwrap().deep);
}

#[test]
fn hdr_movies_say_their_curve_and_come_deep() {
    for (file, transfer, patches) in [
        ("hlg.mov", Transfer::Hlg, [0.0, 0.5, 0.75, 1.0]),
        ("pq.mov", Transfer::Pq, [0.0, 0.3, 0.5807, 0.7518]),
    ] {
        let mut d = Decoder::open(&data(file), true, false).unwrap();
        assert!(d.deep, "{file}");
        assert_eq!(d.transfer, transfer);
        let mut px = Vec::new();
        d.frame(0, &mut px).unwrap();
        let row = middle_row(&px, 64, 32);
        for (i, want) in patches.iter().enumerate() {
            let v = row[i * 16 + 8];
            assert!((v - want).abs() < 0.002, "{file}: {v}, not {want}");
        }
    }
}

#[test]
fn damaged_files_are_errors() {
    let dir = std::env::temp_dir().join(format!("lsr-ffmpeg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let full = std::fs::read(data("h264.mp4")).unwrap();
    let mut seed = 0x9e37_79b9_u64;
    for round in 0..200 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let mut bytes = full.clone();
        if round % 2 == 0 {
            bytes.truncate((seed as usize) % bytes.len());
        } else {
            for k in 0..8 {
                let i = (seed as usize).wrapping_add(k * 977) % bytes.len();
                bytes[i] = (seed >> (k * 8)) as u8;
            }
        }
        let path = dir.join(format!("damaged{round}.mp4"));
        std::fs::write(&path, &bytes).unwrap();
        if let Ok(mut d) = Decoder::open(&path, false, false) {
            let mut rgba = Vec::new();
            for i in 0..d.frames() {
                let _ = d.frame(i, &mut rgba);
            }
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    assert!(Decoder::open(&data("missing.mp4"), true, false).is_err());
}

/// A movie path from a project names a local file: FFmpeg must not fetch a
/// URL or read through `concat:`/`subfile:` for it.
#[test]
fn urls_are_not_opened() {
    let local = data("h264.mp4");
    let local = local.to_str().unwrap();
    for url in [
        "http://127.0.0.1:9/clip.mp4".to_owned(),
        "https://example.invalid/clip.mp4".to_owned(),
        format!("file:{local}"),
        format!("concat:{local}|{local}"),
        format!("subfile:,,start,0,end,0,,:{local}"),
        "tcp://127.0.0.1:9".to_owned(),
        "pipe:0".to_owned(),
        "data:video/mp4;base64,AAAA".to_owned(),
    ] {
        let e = Decoder::open(std::path::Path::new(&url), false, false).unwrap_err();
        assert!(e.contains("not a file"), "{url}: {e}");
    }
    // A plain path still opens (the shim allows FFmpeg's `file` protocol).
    Decoder::open(&data("h264.mp4"), false, false).unwrap();
}
