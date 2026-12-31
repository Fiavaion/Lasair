//! The engine's values as PQ, for HDR recording (PRD A120).
//!
//! A 16-bit project's images hold sRGB-encoded numbers with BT.709
//! primaries; 1 is white and values above it are brighter (PRD A112). An
//! HDR movie holds BT.2020 primaries and SMPTE ST 2084 ("PQ"), a curve of
//! absolute light: white is put at 203 cd/m², HDR reference white (ITU-R
//! BT.2408). `lsr_gpu::capture` does the same on the GPU for Record, and
//! Movie In reads such a file back to the engine's values.

use crate::half;

/// What the value 1 is shown at, in cd/m².
pub const WHITE: f32 = 203.0;

/// BT.709 to BT.2020 primaries, for linear light.
const TO_2020: [[f32; 3]; 3] = [
    [0.627_404, 0.329_283, 0.043_313],
    [0.069_097, 0.919_540, 0.011_362],
    [0.016_391, 0.088_013, 0.895_595],
];

/// The light of an engine value, 1 being white; below 0 is black.
fn light(v: f32) -> f32 {
    // NaN is not above 0 either.
    if v > 0.040_45 {
        ((v + 0.055) / 1.055).powf(2.4)
    } else if v > 0.0 {
        v / 12.92
    } else {
        0.0
    }
}

/// The PQ signal (0 to 1) of light, 1 being white; it ends at 10,000 cd/m².
pub fn pq(light: f32) -> f32 {
    let l = (light * WHITE / 10_000.0).clamp(0.0, 1.0);
    let p = l.powf(0.159_301_76);
    ((0.835_937_5 + 18.851_563 * p) / (1.0 + 18.6875 * p)).powf(78.84375)
}

/// Converts frames of halves. Both curves are tables over every half
/// float, whose steps are far finer than a 10-bit signal's.
#[derive(Debug)]
pub(super) struct ToPq {
    light: Vec<f32>,
    /// Scaled by the encoder's gain.
    pq: Vec<u16>,
}

impl ToPq {
    pub(super) fn new(gain: f32) -> Self {
        let halves = || (0..=u16::MAX).map(half::to_f32);
        Self {
            light: halves().map(light).collect(),
            pq: halves()
                .map(|v| half::from_f32(if v > 0.0 { pq(v) * gain } else { 0.0 }))
                .collect(),
        }
    }

    /// Little-endian RGBA halves in place; alpha is clamped to 0 to 1.
    pub(super) fn convert(&self, pixels: &mut [u8]) {
        for p in pixels.chunks_exact_mut(8) {
            let at = |i: usize| u16::from_le_bytes([p[2 * i], p[2 * i + 1]]);
            let rgb = [0, 1, 2].map(|i| self.light[usize::from(at(i))]);
            let alpha = half::from_f32(half::to_f32(at(3)).clamp(0.0, 1.0));
            for (i, m) in TO_2020.iter().enumerate() {
                let l = m[0] * rgb[0] + m[1] * rgb[1] + m[2] * rgb[2];
                let v = self.pq[usize::from(half::from_f32(l))];
                p[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
            }
            p[6..8].copy_from_slice(&alpha.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_has_its_published_values() {
        // ITU-R BT.2408: 203 cd/m² is 58% PQ; 1000 is 75%; 10,000 is 100%.
        for (nits, signal) in [
            (0.0, 0.0),
            (100.0, 0.508_1),
            (203.0, 0.580_7),
            (1000.0, 0.751_8),
            (10_000.0, 1.0),
            (1e9, 1.0),
        ] {
            let got = pq(nits / WHITE);
            assert!((got - signal).abs() < 2e-4, "{nits}: {got}");
        }
    }

    #[test]
    fn frames_convert_in_place() {
        // White; a highlight twice as bright; black from below 0 and NaN.
        let mut px: Vec<u8> = [
            [1.0f32, 1.0, 1.0, 1.0],
            [1.353_3, 1.353_3, 1.353_3, 2.0],
            [-1.0, f32::NEG_INFINITY, 0.0, 0.5],
        ]
        .iter()
        .flatten()
        .flat_map(|v| half::from_f32(*v).to_le_bytes())
        .collect();
        px[20..22].copy_from_slice(&0x7e00u16.to_le_bytes());
        ToPq::new(1.0).convert(&mut px);
        let got: Vec<f32> = px
            .chunks(2)
            .map(|b| half::to_f32(u16::from_le_bytes([b[0], b[1]])))
            .collect();
        let want = [pq(1.0), pq(2.0), 0.0];
        for (p, w) in got.chunks(4).zip(want) {
            for v in &p[..3] {
                assert!((v - w).abs() < 1e-3, "{p:?}, not {w}");
            }
        }
        assert_eq!([got[3], got[7], got[11]], [1.0, 1.0, 0.5]);
    }
}
