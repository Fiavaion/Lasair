//! Half floats (IEEE 754 binary16) for pictures of more than 8 bits a
//! channel, which reach the GPU as `Rgba16Float` textures.

/// `v` as a half float, rounded to the nearest (ties to even). A value too
/// large for one becomes the largest there is, and NaN becomes 0: both
/// would spread through every operator that reads the picture.
pub fn from_f32(v: f32) -> u16 {
    if v.is_nan() {
        return 0;
    }
    let sign = ((v.to_bits() >> 16) & 0x8000) as u16;
    let a = v.abs().min(65504.0);
    if a < 6.103_515_6e-5 {
        // Below the smallest normal half: steps of 2^-24.
        return sign | (a * 16_777_216.0).round_ties_even() as u16;
    }
    // 13 bits of the mantissa go; a carry runs into the exponent, as it
    // should. The exponent's bias falls from 127 to 15.
    let bits = a.to_bits() - (112 << 23);
    let (kept, rest) = (bits >> 13, bits & 0x1fff);
    let up = rest > 0x1000 || (rest == 0x1000 && kept & 1 == 1);
    sign | (kept + u32::from(up)) as u16
}

/// A half float as `f32`.
pub fn to_f32(h: u16) -> f32 {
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

/// The half of every 16-bit sample, 0 to `white` being 0 to 1.
#[derive(Debug, Clone)]
pub struct Unorm16 {
    white: u16,
    table: Vec<u16>,
}

impl Unorm16 {
    pub fn new(white: u16) -> Self {
        let scale = 1.0 / f32::from(white.max(1));
        let table = (0..=u16::MAX).map(|v| from_f32((f32::from(v) * scale).min(1.0)));
        Self {
            white,
            table: table.collect(),
        }
    }

    pub fn white(&self) -> u16 {
        self.white
    }

    /// Turns little-endian samples into little-endian halves, in place.
    pub fn convert(&self, samples: &mut [u8]) {
        for s in samples.chunks_exact_mut(2) {
            let v = u16::from_le_bytes([s[0], s[1]]);
            s.copy_from_slice(&self.table[usize::from(v)].to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_become_the_nearest_half() {
        for (v, h) in [
            (0.0, 0x0000),
            (1.0, 0x3c00),
            (0.5, 0x3800),
            (-2.0, 0xc000),
            (65504.0, 0x7bff),
            (1e9, 0x7bff),
            (f32::INFINITY, 0x7bff),
            (f32::NAN, 0),
            // The smallest half, and half of it (a tie, to even).
            (5.960_464_5e-8, 0x0001),
            (2.980_232_2e-8, 0x0000),
            // The largest below 1, and just under the smallest normal.
            (0.999_511_7, 0x3bff),
            (0.999_9, 0x3c00),
            (6.103_515_6e-5, 0x0400),
        ] {
            assert_eq!(from_f32(v), h, "{v}");
        }
    }

    #[test]
    fn samples_convert_in_place() {
        let mut s: Vec<u8> = [0u16, 65535, 32768]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        Unorm16::new(65535).convert(&mut s);
        let got: Vec<u16> = s
            .chunks(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect();
        assert_eq!(got, [0x0000, 0x3c00, 0x3800]);
        // White a little below the top.
        let mut s = [65280u16.to_le_bytes(), 65535u16.to_le_bytes()].concat();
        Unorm16::new(65280).convert(&mut s);
        assert_eq!(s, [0x00, 0x3c, 0x00, 0x3c]);
    }
}
