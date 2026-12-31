//! Recording through FFmpeg (FR-S10, PRD A51): 30 frames of a known
//! pattern encoded with each LGPL encoder this machine has, decoded back
//! with the FFmpeg decoder and compared. Runs with `--features lsr-io/ffmpeg`.
#![cfg(feature = "ffmpeg")]

use std::path::PathBuf;

use lsr_io::half;
use lsr_io::video::ffmpeg::Decoder;
use lsr_io::video::record::{Codec, Recorder, Settings, encoder_for};

const W: u32 = 128;
const H: u32 = 64;
const FRAMES: u32 = 30;

/// Smooth gradients that change every frame (lossy codecs keep them well),
/// alpha falling from left to right.
fn pattern(i: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            v.push((x * 255 / (W - 1)) as u8);
            v.push((y * 255 / (H - 1)) as u8);
            v.push((40 + i * 6) as u8);
            v.push(255 - (x * 255 / (W - 1)) as u8);
        }
    }
    v
}

fn out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lsr-record-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// (mean, max) absolute difference over the colour channels.
fn diff(a: &[u8], b: &[u8], alpha: bool) -> (f64, u8) {
    let (mut sum, mut max, mut n) = (0u64, 0u8, 0u64);
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        for c in 0..if alpha { 4 } else { 3 } {
            let d = pa[c].abs_diff(pb[c]);
            sum += u64::from(d);
            max = max.max(d);
            n += 1;
        }
    }
    (sum as f64 / n as f64, max)
}

/// Encodes, decodes and compares; `None` when this machine has no
/// encoder for the codec.
fn round_trip(codec: Codec, file: &str) -> Option<(String, f64, u8)> {
    round_trip_as(codec, file, false)
}

/// [`round_trip`], with `halves` the frames sent as RGBA 16-bit floats (a
/// 16-bit project, PRD A112).
fn round_trip_as(codec: Codec, file: &str, halves: bool) -> Option<(String, f64, u8)> {
    let encoder = match encoder_for(codec) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("skipping {}: {e}", codec.name());
            return None;
        }
    };
    let path = out(file);
    let mut rec = Recorder::start(Settings {
        path: path.clone(),
        width: W,
        height: H,
        fps: (30, 1),
        codec,
        bitrate: Some(8_000_000),
        half: halves,
    })
    .unwrap();
    if let Err(e) = rec.wait_open() {
        // A hardware encoder FFmpeg knows but this machine lacks.
        eprintln!("skipping {} ({encoder}): {e}", codec.name());
        return None;
    }
    for i in 0..FRAMES {
        if halves {
            let frame: Vec<u8> = pattern(i)
                .iter()
                .flat_map(|&b| half::from_f32(f32::from(b) / 255.0).to_le_bytes())
                .collect();
            rec.push_wait(&frame).unwrap();
        } else {
            rec.push_wait(&pattern(i)).unwrap();
        }
    }
    let stats = rec.finish().unwrap();
    assert_eq!((stats.frames, stats.dropped), (u64::from(FRAMES), 0));

    let mut d = Decoder::open(&path, false, false).unwrap();
    assert_eq!((d.width, d.height), (W, H), "{file}");
    assert_eq!(d.frames(), FRAMES as usize, "{file}: every frame");
    for (i, t) in d.times.iter().enumerate() {
        assert!(
            (t - i as f64 / 30.0).abs() < 1e-3,
            "{file}: frame {i} at {t}"
        );
    }
    let alpha = codec == Codec::ProRes4444;
    let (mut mean, mut max) = (0.0f64, 0u8);
    let mut rgba = Vec::new();
    for i in 0..FRAMES {
        d.frame(i as usize, &mut rgba).unwrap();
        let (m, x) = diff(&rgba, &pattern(i), alpha);
        mean = mean.max(m);
        max = max.max(x);
    }
    eprintln!(
        "{} via {encoder} ({}): worst frame mean |diff| {mean:.2}, max {max}",
        codec.name(),
        d.codec
    );
    // Decoded to half floats (10-bit codecs) it is the same picture.
    let mut deep = Decoder::open(&path, false, true).unwrap();
    if deep.deep {
        for i in 0..FRAMES {
            deep.frame(i as usize, &mut rgba).unwrap();
            let eight: Vec<u8> = rgba
                .chunks_exact(2)
                .map(|h| half::to_f32(u16::from_le_bytes([h[0], h[1]])))
                .map(|v| (v * 255.0).round() as u8)
                .collect();
            let (m, x) = diff(&eight, &pattern(i), alpha);
            assert!(m < 2.5 && x <= 8, "{file} as halves: mean {m}, max {x}");
        }
    }
    let _ = std::fs::remove_file(&path);
    Some((encoder.to_owned(), mean, max))
}

#[test]
fn prores_round_trips_within_tolerance() {
    // prores_ks is part of every FFmpeg build.
    let (_, mean, max) = round_trip(Codec::ProRes422, "prores.mov").expect("prores_ks");
    // 10-bit 4:2:2 decoded to 8 bits: the FFmpeg CLI round trip of the
    // same frames gives mean 1.7, max 5.
    assert!(mean < 2.5 && max <= 8, "ProRes 422: mean {mean}, max {max}");
    let (_, mean, max) = round_trip(Codec::ProRes4444, "prores4444.mov").expect("prores_ks");
    assert!(
        mean < 2.5 && max <= 8,
        "ProRes 4444 (with alpha): mean {mean}, max {max}"
    );
}

/// A 16-bit project's frames (PRD A112) go to the encoder as half floats
/// and come back as the same picture.
#[test]
fn prores_takes_half_floats() {
    let Some((_, mean, max)) = round_trip_as(Codec::ProRes422Hq, "prores16.mov", true) else {
        return;
    };
    assert!(
        mean < 2.5 && max <= 8,
        "ProRes 422 HQ from halves: mean {mean}, max {max}"
    );
    let (_, mean, max) = round_trip_as(Codec::ProRes4444, "prores4444-16.mov", true).unwrap();
    assert!(
        mean < 2.5 && max <= 8,
        "ProRes 4444 from halves: mean {mean}, max {max}"
    );
}

/// An HDR recording holds PQ at 203 cd/m² for 1 and keeps what is above
/// it; the file says so, in its tags and its 10 bits.
#[test]
fn hdr_recordings_keep_light_above_white() {
    use lsr_io::video::Transfer;
    use lsr_io::video::hdr::pq;
    for (codec, file) in [
        (Codec::ProRes422HqHdr, "hdr.mov"),
        (Codec::H265Hdr, "hdr.mp4"),
    ] {
        let path = out(file);
        let settings = Settings {
            path: path.clone(),
            width: W,
            height: H,
            fps: (30, 1),
            codec,
            bitrate: Some(8_000_000),
            half: true,
        };
        // An 8-bit project has no HDR to record.
        let eight = Settings {
            half: false,
            ..settings.clone()
        };
        let Ok(encoder) = encoder_for(codec) else {
            continue;
        };
        assert!(Recorder::start(eight).unwrap_err().contains("depth = 16"));
        let mut rec = Recorder::start(settings).unwrap();
        if let Err(e) = rec.wait_open() {
            eprintln!("skipping {} ({encoder}): {e}", codec.name());
            continue;
        }
        // Halves: white, then sRGB-encoded greys of 0, 2 and 4 times its light.
        let quarter = W as usize / 4;
        let values = [1.0f32, 0.0, 1.353_3, 1.824_8];
        let mut frame = Vec::new();
        for _ in 0..H {
            for x in 0..W as usize {
                let v = half::from_f32(values[(x / quarter).min(3)]).to_le_bytes();
                for c in [v, v, v, half::from_f32(1.0).to_le_bytes()] {
                    frame.extend_from_slice(&c);
                }
            }
        }
        for _ in 0..4 {
            rec.push_wait(&frame).unwrap();
        }
        rec.finish().unwrap();
        let mut d = Decoder::open(&path, false, false).unwrap();
        assert_eq!(d.transfer, Transfer::Pq, "{file}");
        assert!(d.deep, "{file}: 10 bits");
        let mut px = Vec::new();
        d.frame(2, &mut px).unwrap();
        let row = &px[(H / 2 * W * 8) as usize..];
        for (i, light) in [1.0, 0.0, 2.0, 4.0].into_iter().enumerate() {
            for c in row[(i * quarter + quarter / 2) * 8..][..6].chunks(2) {
                let v = half::to_f32(u16::from_le_bytes([c[0], c[1]]));
                let want = pq(light);
                assert!(
                    (v - want).abs() < 0.006,
                    "{file}: patch {i}: {v}, not {want}"
                );
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// White from a 16-bit project lands on legal white, as from an 8-bit one:
/// FFmpeg 9's swscale converts 16-bit RGB with a gain of 256/255 (Y 943
/// in 10 bits), which the recorder's measured gain takes out.
#[test]
fn half_float_white_is_legal_white() {
    let gain = lsr_io::video::ffmpeg::half_gain("prores_ks", 3, false);
    assert!((0.99..=1.0).contains(&gain), "gain {gain}");
    eprintln!("half gain for prores_ks: {gain}");
    for halves in [false, true] {
        let path = out(if halves { "white16.mov" } else { "white8.mov" });
        let mut rec = Recorder::start(Settings {
            path: path.clone(),
            width: W,
            height: H,
            fps: (30, 1),
            codec: Codec::ProRes422Hq,
            bitrate: None,
            half: halves,
        })
        .unwrap();
        rec.wait_open().unwrap();
        let frame: Vec<u8> = if halves {
            [0x00, 0x3c].repeat((W * H * 4) as usize)
        } else {
            vec![255; (W * H * 4) as usize]
        };
        rec.push_wait(&frame).unwrap();
        rec.finish().unwrap();
        // The luma FFmpeg's decoder reads, as 10-bit samples.
        let y = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args([
                "-frames:v",
                "1",
                "-pix_fmt",
                "yuv422p10le",
                "-f",
                "rawvideo",
                "-",
            ])
            .output();
        let _ = std::fs::remove_file(&path);
        let Ok(y) = y else {
            eprintln!("skipping the luma check: no ffmpeg command");
            return;
        };
        let luma = u16::from_le_bytes([y.stdout[0], y.stdout[1]]);
        assert_eq!(luma, 940, "white from {} bits", if halves { 16 } else { 8 });
    }
}

#[test]
fn hardware_h264_and_h265_round_trip_within_tolerance() {
    // VideoToolbox on macOS; NVENC or Media Foundation on Windows where
    // present. Lossy at 8 Mbit/s: smooth gradients stay close.
    let mut ran = 0;
    for (codec, file) in [(Codec::H264, "h264.mp4"), (Codec::H265, "h265.mov")] {
        if let Some((_, mean, max)) = round_trip(codec, file) {
            assert!(
                mean < 3.0 && max <= 24,
                "{}: mean {mean}, max {max}",
                codec.name()
            );
            ran += 1;
        }
    }
    if cfg!(target_os = "macos") {
        assert_eq!(
            ran, 2,
            "VideoToolbox H.264 and H.265 are always there on macOS"
        );
    }
}

#[test]
fn bad_settings_fail_with_messages() {
    let odd = Recorder::start(Settings {
        path: out("odd.mov"),
        width: 63,
        height: 32,
        fps: (30, 1),
        codec: Codec::ProRes422,
        bitrate: None,
        half: false,
    })
    .unwrap_err();
    assert!(odd.contains("even width and height"), "{odd}");
    // ProRes cannot go in MP4.
    let mut rec = Recorder::start(Settings {
        path: out("prores.mp4"),
        width: 64,
        height: 32,
        fps: (30, 1),
        codec: Codec::ProRes422,
        bitrate: None,
        half: false,
    })
    .unwrap();
    let e = rec.wait_open().unwrap_err();
    assert!(e.contains("use .mov"), "{e}");
    // A folder that does not exist.
    let mut rec = Recorder::start(Settings {
        path: out("missing/x.mov"),
        width: 64,
        height: 32,
        fps: (30, 1),
        codec: Codec::ProRes422,
        bitrate: None,
        half: false,
    })
    .unwrap();
    assert!(rec.wait_open().is_err());
}

/// A recording cut short (a crash, a power cut) still plays, up to its
/// last second or so (audit R13): the file as it is on disk in the middle
/// of a recording opens and decodes. Finished the usual way it is a whole
/// movie.
#[test]
fn a_recording_cut_short_still_plays() {
    const LONG: u32 = 120;
    // The muxer's `hybrid_fragmented` came with FFmpeg 7.1 (libavcodec
    // 61.19); an older FFmpeg (Ubuntu 24.04 has 6.1) writes as before, so
    // a file cut short does not open. What Lasair ships is newer.
    if lsr_io::video::ffmpeg::avcodec_version() < (61, 19, 0) {
        eprintln!(
            "skipping: FFmpeg before 7.1 ({:?}) cannot write a recoverable file",
            lsr_io::video::ffmpeg::avcodec_version()
        );
        return;
    }
    for (codec, file) in [(Codec::ProRes422, "cut.mov"), (Codec::H264, "cut.mp4")] {
        if let Err(e) = encoder_for(codec) {
            eprintln!("skipping {}: {e}", codec.name());
            continue;
        }
        let path = out(file);
        let mut rec = Recorder::start(Settings {
            path: path.clone(),
            width: W,
            height: H,
            fps: (30, 1),
            codec,
            bitrate: Some(8_000_000),
            half: false,
        })
        .unwrap();
        if let Err(e) = rec.wait_open() {
            eprintln!("skipping {}: {e}", codec.name());
            continue;
        }
        // Four seconds, then a moment for the encoder's thread to write
        // what it was given.
        for i in 0..LONG {
            rec.push_wait(&pattern(i % FRAMES)).unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        let cut = out(&format!("as-on-disk-{file}"));
        std::fs::copy(&path, &cut).unwrap();
        let mut d = Decoder::open(&cut, false, false)
            .unwrap_or_else(|e| panic!("{file}: the cut file does not open: {e}"));
        let frames = d.frames();
        assert!(
            frames >= 60 && frames <= LONG as usize,
            "{file}: {frames} frames in the cut file"
        );
        let mut rgba = Vec::new();
        d.frame(frames - 1, &mut rgba).unwrap();
        let (mean, _) = diff(&rgba, &pattern((frames as u32 - 1) % FRAMES), false);
        assert!(mean < 8.0, "{file}: the last frame is off by {mean}");
        drop(d);

        let stats = rec.finish().unwrap();
        assert_eq!((stats.frames, stats.dropped), (u64::from(LONG), 0));
        let d = Decoder::open(&path, false, false).unwrap();
        assert_eq!(d.frames(), LONG as usize, "{file}: every frame");
        for (i, t) in d.times.iter().enumerate() {
            assert!(
                (t - i as f64 / 30.0).abs() < 1e-3,
                "{file}: frame {i} at {t}"
            );
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&cut);
    }
}

/// HAP (PRD A51): blocks handed to the recorder come back from the file,
/// through Movie In's own reader (the QuickTime index and the HAP frame),
/// in order, one frame a tick; FFmpeg's decoder reads the file too.
#[test]
fn hap_files_hold_the_blocks_they_were_given() {
    use lsr_io::video::{hap, mov};
    for (codec, fourcc, format) in [
        (Codec::Hap, "Hap1", hap::HapFormat::Bc1),
        (Codec::HapAlpha, "Hap5", hap::HapFormat::Bc3),
        (Codec::HapQ, "HapY", hap::HapFormat::YCoCgBc3),
    ] {
        let path = out(&format!("{}.mov", codec.name()));
        let settings = Settings {
            path: path.clone(),
            width: W,
            height: H,
            fps: (30, 1),
            codec,
            bitrate: None,
            half: false,
        };
        let len = settings.frame_len();
        assert_eq!(len, ((W / 4) * (H / 4)) as usize * format.block_bytes());
        let mut rec = Recorder::start(settings).unwrap();
        rec.wait_open().unwrap();
        let frames: Vec<Vec<u8>> = (0..FRAMES)
            .map(|i| (0..len).map(|b| ((b / 8) as u32 * 7 + i) as u8).collect())
            .collect();
        for f in &frames {
            rec.push_wait(f).unwrap();
        }
        let stats = rec.finish().unwrap();
        assert_eq!(stats.frames, u64::from(FRAMES));

        let track = mov::open(&path).unwrap();
        assert_eq!(track.codec_str(), fourcc);
        assert_eq!(track.samples.len(), FRAMES as usize);
        let mut reader = mov::FrameReader::open(&path).unwrap();
        let (mut buf, mut out) = (
            Vec::new(),
            hap::HapFrame {
                format: hap::HapFormat::Bc1,
                data: Vec::new(),
            },
        );
        for (i, sample) in track.samples.iter().enumerate() {
            reader.read(sample, &mut buf).unwrap();
            hap::decode(&buf, W, H, &mut out).unwrap();
            assert_eq!(out.format, format);
            assert!(out.data == frames[i], "{fourcc} frame {i}");
        }
        assert!((track.duration_secs() - f64::from(FRAMES) / 30.0).abs() < 1e-3);
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(&path)
            .args(["-f", "null", "-"])
            .status();
        if let Ok(status) = ok {
            assert!(status.success(), "FFmpeg decodes {fourcc}");
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// A HAP recording cut short plays up to about its last second, as the
/// other codecs' do (audit R13): FFmpeg reads the file as it is on disk
/// mid-recording. (Movie In's own reader needs the finished file; the
/// manual's `ffmpeg -c copy` turns a cut one into that.)
#[test]
fn a_hap_recording_cut_short_still_plays() {
    const LONG: u32 = 120;
    if lsr_io::video::ffmpeg::avcodec_version() < (61, 19, 0) {
        eprintln!("skipping: FFmpeg before 7.1 cannot write a recoverable file");
        return;
    }
    let path = out("cut-hap.mov");
    let settings = Settings {
        path: path.clone(),
        width: W,
        height: H,
        fps: (30, 1),
        codec: Codec::Hap,
        bitrate: None,
        half: false,
    };
    let len = settings.frame_len();
    let mut rec = Recorder::start(settings).unwrap();
    rec.wait_open().unwrap();
    for i in 0..LONG {
        rec.push_wait(&vec![i as u8; len]).unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(500));
    let cut = out("as-on-disk-cut-hap.mov");
    std::fs::copy(&path, &cut).unwrap();
    let probe = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-count_packets", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=nb_read_packets", "-of", "csv=p=0"])
        .arg(&cut)
        .output();
    rec.finish().unwrap();
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&cut);
    let Ok(probe) = probe else {
        eprintln!("skipping: no ffprobe command");
        return;
    };
    let packets: u32 = String::from_utf8_lossy(&probe.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    assert!(
        (60..=LONG).contains(&packets),
        "{packets} frames in the cut HAP file"
    );
}

/// Movies of real sizes stay inside their frame and look the same decoded
/// in hardware and in software. The conversion works in slices, one per
/// core, and FFmpeg's fast path for the hardware's NV12 frames on ARM writes
/// two rows at a time: a slice of odd height wrote past the end of the frame
/// and crashed. Which size does it depends on the number of cores.
#[test]
fn movies_of_real_sizes_stay_inside_their_frame() {
    const GUARD: usize = 1 << 16;
    if let Err(e) = encoder_for(Codec::H264) {
        eprintln!("skipping: {e}");
        return;
    }
    for (width, height) in [
        (640u32, 360u32),
        (1280, 720),
        (1920, 1080),
        (1920, 1200),
        (2560, 1440),
        (3840, 2160),
    ] {
        let path = out(&format!("size-{height}-{width}.mp4"));
        let mut rec = Recorder::start(Settings {
            path: path.clone(),
            width,
            height,
            fps: (30, 1),
            codec: Codec::H264,
            bitrate: Some(40_000_000),
            half: false,
        })
        .unwrap();
        if let Err(e) = rec.wait_open() {
            eprintln!("skipping: {e}");
            return;
        }
        let frame: Vec<u8> = (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    let (r, g) = (x * 255 / (width - 1), y * 255 / (height - 1));
                    [r as u8, g as u8, 90, 255]
                })
            })
            .collect();
        for _ in 0..3 {
            rec.push_wait(&frame).unwrap();
        }
        rec.finish().unwrap();

        let decoded = [false, true].map(|hardware| {
            let mut d = Decoder::open(&path, hardware, false).unwrap();
            // Room for a guard after the frame, already written.
            let mut rgba = vec![0xA5; frame.len() + GUARD];
            d.frame(1, &mut rgba).unwrap();
            assert_eq!(rgba.len(), frame.len());
            assert!(rgba.capacity() >= frame.len() + GUARD);
            // SAFETY: inside the capacity, and written above.
            let guard =
                unsafe { std::slice::from_raw_parts(rgba.as_ptr().add(frame.len()), GUARD) };
            assert!(
                guard.iter().all(|b| *b == 0xA5),
                "{width}x{height} (hardware {hardware}): wrote past the frame"
            );
            rgba
        });
        std::fs::remove_file(&path).unwrap();
        let (_, max) = diff(&decoded[0], &decoded[1], false);
        assert!(max <= 8, "{width}x{height}: hardware differs by {max}");
        let (mean, _) = diff(&decoded[1], &frame, false);
        assert!(mean < 3.0, "{width}x{height}: off by {mean}");
    }
}
