//! Crafted movies and HAP frames: sizes that overflow, atoms that move
//! backwards, sample tables that would take hours, and nesting that would
//! overflow the stack must all be ordinary errors, returned quickly.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lsr_io::video::hap::{self, HapError, HapFormat, HapFrame};
use lsr_io::video::mov::{self, MovError};

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut a = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    a.extend_from_slice(kind);
    a.extend_from_slice(body);
    a
}

/// An atom with the 64-bit size form (size field 1) claiming `size`.
fn large_atom(kind: &[u8; 4], size: u64) -> Vec<u8> {
    let mut a = 1u32.to_be_bytes().to_vec();
    a.extend_from_slice(kind);
    a.extend_from_slice(&size.to_be_bytes());
    a
}

fn ftyp() -> Vec<u8> {
    // 16 bytes, so the next atom starts at 16.
    atom(b"ftyp", b"qt  \0\0\0\0")
}

fn open(name: &str, bytes: &[u8]) -> (Result<mov::Track, MovError>, Duration) {
    let dir = std::env::temp_dir().join(format!("lsr-mov-limits-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path: PathBuf = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    let start = Instant::now();
    let r = mov::open(&path);
    let took = start.elapsed();
    std::fs::remove_file(&path).ok();
    (r, took)
}

fn assert_format_error(name: &str, bytes: &[u8]) {
    let (r, took) = open(name, bytes);
    assert!(
        matches!(r, Err(MovError::Format(_))),
        "{name}: {:?}",
        r.map(|t| t.samples.len())
    );
    assert!(took < Duration::from_secs(1), "{name}: took {took:?}");
}

#[test]
fn a_64_bit_size_that_wraps_is_an_error() {
    // Top level: 16 + 0xFFFF_FFFF_FFFF_FFF0 wraps to 0.
    let mut top = ftyp();
    top.extend(large_atom(b"free", 0xFFFF_FFFF_FFFF_FFF0));
    assert_format_error("top.mov", &top);

    // Inside moov: the same wrap in the child-atom walker.
    let mut body = atom(b"free", &[0; 8]);
    body.extend(large_atom(b"trak", 0xFFFF_FFFF_FFFF_FFF0));
    let mut file = ftyp();
    file.extend(atom(b"moov", &body));
    assert_format_error("child.mov", &file);
}

#[test]
fn an_atom_that_moves_backwards_is_an_error() {
    // At 24, a size of 2^64 - 8 would move the cursor back to 16.
    let mut file = ftyp();
    file.extend(atom(b"free", &[]));
    file.extend(large_atom(b"skip", u64::MAX - 7));
    file.extend([0; 32]);
    assert_format_error("back.mov", &file);
    let mut body = ftyp();
    body.extend(atom(b"free", &[]));
    body.extend(large_atom(b"trak", u64::MAX - 7));
    let mut file = ftyp();
    file.extend(atom(b"moov", &body));
    assert_format_error("back_child.mov", &file);
}

/// A movie with one 1-byte frame whose sample table lists `chunks` chunks
/// and `runs` sample-to-chunk runs of (first chunk 1, `per_chunk` samples).
fn movie(chunks: usize, runs: usize, per_chunk: u32) -> Vec<u8> {
    let mut hdlr = vec![0; 8];
    hdlr.extend_from_slice(b"vide");
    hdlr.extend([0; 12]);
    let mut mdhd = vec![0; 12];
    mdhd.extend(600u32.to_be_bytes());
    mdhd.extend(600u32.to_be_bytes());
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    let mut entry = vec![0; 36];
    entry[4..8].copy_from_slice(b"Hap1");
    entry[32..34].copy_from_slice(&4u16.to_be_bytes());
    entry[34..36].copy_from_slice(&4u16.to_be_bytes());
    stsd.extend(entry);
    let mut stsz = vec![0; 4];
    stsz.extend(1u32.to_be_bytes()); // uniform size 1
    stsz.extend(1u32.to_be_bytes()); // one sample
    let mut stco = vec![0; 4];
    stco.extend((chunks as u32).to_be_bytes());
    for _ in 0..chunks {
        stco.extend(0u32.to_be_bytes());
    }
    let mut stsc = vec![0; 4];
    stsc.extend((runs as u32).to_be_bytes());
    for _ in 0..runs {
        stsc.extend(1u32.to_be_bytes());
        stsc.extend(per_chunk.to_be_bytes());
        stsc.extend(1u32.to_be_bytes());
    }
    let mut stts = vec![0; 4];
    stts.extend(1u32.to_be_bytes());
    stts.extend(1u32.to_be_bytes());
    stts.extend(1u32.to_be_bytes());
    let stbl = [
        atom(b"stsd", &stsd),
        atom(b"stsz", &stsz),
        atom(b"stco", &stco),
        atom(b"stsc", &stsc),
        atom(b"stts", &stts),
    ]
    .concat();
    let minf = atom(b"stbl", &stbl);
    let mdia = [
        atom(b"hdlr", &hdlr),
        atom(b"mdhd", &mdhd),
        atom(b"minf", &minf),
    ]
    .concat();
    let trak = atom(b"mdia", &mdia);
    let moov = atom(b"trak", &trak);
    [ftyp(), atom(b"moov", &moov), atom(b"mdat", &[0; 16])].concat()
}

#[test]
fn sample_tables_are_walked_in_linear_time() {
    // Every run says chunks hold no samples: before, each of 100,000 chunks
    // scanned all 100,000 runs (10^10 steps). Now it is an error at once.
    assert_format_error("empty_chunks.mov", &movie(100_000, 100_000, 0));
    // Chunks past the last sample are not walked.
    let (r, took) = open("spare_chunks.mov", &movie(100_000, 100_000, 1));
    let track = r.unwrap();
    assert_eq!(track.samples.len(), 1);
    assert!(took < Duration::from_secs(1), "took {took:?}");
    // The ordinary case still works.
    let (r, _) = open("plain.mov", &movie(1, 1, 1));
    assert_eq!(
        r.unwrap().samples,
        [mov::Sample {
            offset: 0,
            size: 1,
            time: 0
        }]
    );
}

#[test]
fn deeply_nested_hap_sections_are_an_error() {
    // 50,000 nested multi-image (0x0D) sections around one BC1 image.
    let mut frame = vec![8, 0, 0, 0xAB];
    frame.extend([0; 8]);
    for _ in 0..50_000 {
        let mut outer = vec![0, 0, 0, 0x0D];
        outer.extend((frame.len() as u32).to_le_bytes());
        outer.extend(frame);
        frame = outer;
    }
    let mut out = HapFrame {
        format: HapFormat::Bc1,
        data: Vec::new(),
    };
    // On a 2 MiB stack, as the movie thread has.
    let r = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || hap::decode(&frame, 4, 4, &mut out))
        .unwrap()
        .join()
        .unwrap();
    assert!(matches!(r, Err(HapError::TooDeep)), "{r:?}");

    // One level, as HAP Q Alpha writes it, decodes the first image.
    let mut image = vec![8, 0, 0, 0xAB];
    image.extend([7; 8]);
    let mut frame = vec![(image.len() + 4) as u8, 0, 0, 0x0D];
    frame.extend(image);
    frame.extend([4, 0, 0, 0xA1]);
    let mut out = HapFrame {
        format: HapFormat::Bc3,
        data: Vec::new(),
    };
    hap::decode(&frame, 4, 4, &mut out).unwrap();
    assert_eq!((out.format, out.data), (HapFormat::Bc1, vec![7; 8]));
}
