//! The CPU checks that stand between a geometry's topology and the GPU
//! triangulation (`triangulate::validate`): topology comes from mesh files
//! and Python operators, so any `start`/`kinds`/`corners` lists must give
//! record counts that match the GPU's own rule exactly (they size the
//! buffers the shaders write), or an error, never a panic or an overflow.

use lsr_gpu::geo::{Attribute, Topology};
use lsr_ops_mat::triangulate::{MAX_PRIMS, RECORD, max_records, validate};

fn topo(kinds: &[u32], start: &[u32], corners: &[u32]) -> Topology {
    Topology {
        kinds: Attribute::from_u32("__kind", kinds),
        start: Attribute::from_u32("__start", start),
        corners: Attribute::from_u32("__corners", corners),
    }
}

/// The GPU's rule (the `count` pass), written out independently: a
/// primitive whose range runs backwards or past the corners has nothing.
fn reference(kinds: &[u32], start: &[u32], corners: usize) -> (u64, u64) {
    let (mut tris, mut segs) = (0u64, 0u64);
    for (p, kind) in kinds.iter().enumerate() {
        let (s, e) = (start[p] as usize, start[p + 1] as usize);
        if e < s || e > corners {
            continue;
        }
        let n = (e - s) as u64;
        match (kind, n) {
            (0, 3..) => tris += n - 2,
            (1, 2..) => segs += n - 1,
            _ => {}
        }
    }
    (tris, segs)
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n.max(1)
    }
}

#[test]
fn hostile_topology_gives_exact_bounds_or_an_error() {
    let limits = wgpu::Limits::default();
    let max = max_records(&limits);
    let mut rng = Rng(0x7A1A_0F00_D5EE_D001);
    let (mut ok, mut refused) = (0, 0);
    for _ in 0..3000 {
        let prims = rng.next(40) as usize;
        let corners: Vec<u32> = (0..rng.next(200))
            .map(|_| rng.next(1 << 32) as u32)
            .collect();
        let kinds: Vec<u32> = (0..prims)
            .map(|_| [0, 0, 1, 1, 2, u32::MAX][rng.next(6) as usize])
            .collect();
        // Mostly well formed, with ranges that run backwards, past the end,
        // overlap, or reach u32::MAX; sometimes the wrong number of starts.
        let mut start: Vec<u32> = vec![0];
        for _ in 0..prims {
            let last = *start.last().unwrap();
            start.push(match rng.next(6) {
                0 => last.saturating_sub(rng.next(10) as u32),
                1 => u32::MAX,
                2 => rng.next(corners.len() as u64 + 2) as u32,
                _ => last.saturating_add(rng.next(8) as u32),
            });
        }
        let wrong_length = rng.next(10) == 0;
        if wrong_length {
            if rng.next(2) == 0 {
                start.pop();
            } else {
                start.push(0);
            }
        }
        let t = topo(&kinds, &start, &corners);
        match validate(&t, &limits) {
            Ok(bounds) => {
                assert!(!wrong_length);
                assert_eq!(bounds, reference(&kinds, &start, corners.len()));
                assert!(bounds.0 <= max && bounds.1 <= max);
                ok += 1;
            }
            Err(e) => {
                assert!(wrong_length, "{e}");
                assert!(e.contains("start offsets"), "{e}");
                refused += 1;
            }
        }
    }
    assert!(ok > 0 && refused > 0, "{ok} {refused}");
}

#[test]
fn record_counts_past_the_device_are_refused_before_any_buffer() {
    let limits = wgpu::Limits::default();
    let max = max_records(&limits);
    // One record list binds whole: never past the binding limit, nor past
    // 65,535 workgroups of 256.
    assert!(max * RECORD <= limits.max_storage_buffer_binding_size);
    assert!(max <= 65_535 * 256);
    // Overlapping ranges multiply: primitives alternately cover the whole
    // corner list and run backwards (skipped), so a small file asks for
    // far more triangles than it has corners.
    let corners = vec![0u32; 1 << 16];
    let n = corners.len() as u32;
    let alternating = |prims: usize| {
        let start: Vec<u32> = (0..=prims)
            .map(|i| if i % 2 == 0 { 0 } else { n })
            .collect();
        topo(&vec![0; prims], &start, &corners)
    };
    let within = 100;
    let want = (within as u64).div_ceil(2) * u64::from(n - 2);
    assert!(want <= max);
    assert_eq!(validate(&alternating(within), &limits).unwrap(), (want, 0));
    let e = validate(&alternating(4000), &limits).unwrap_err();
    assert!(e.contains("draws at most"), "{e}");
    // Too many primitives: refused by count alone.
    let prims = MAX_PRIMS as usize;
    let big = topo(&vec![2; prims], &vec![0; prims + 1], &[]);
    let e = validate(&big, &limits).unwrap_err();
    assert!(e.contains("at most"), "{e}");
}
