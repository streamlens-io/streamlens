//! What the samples of a stream mean as red, green and blue.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMatrix {
    Bt601,
    #[default]
    Bt709,
    Bt2020,
    /// No conversion: the planes are G, B and R.
    Rgb,
}

impl ColorMatrix {
    /// From matrix_coefficients (H.273 table 4). Streams that do not declare
    /// a matrix, or one without a conversion here, get BT.709.
    pub fn from_coefficients(code: Option<u8>) -> Self {
        match code {
            Some(0) => Self::Rgb,
            Some(5 | 6) => Self::Bt601,
            Some(9) => Self::Bt2020,
            _ => Self::Bt709,
        }
    }
}

/// Offset and scale of luma, then of chroma, that turn normalized samples
/// into 0..1 and -0.5..0.5 (H.273 equations 20 to 31).
pub fn sample_range(bit_depth: u8, full_range: bool) -> [f32; 4] {
    let max = ((1u32 << bit_depth) - 1) as f32;
    let unit = (1u32 << (bit_depth - 8)) as f32;
    let center = 128.0 * unit / max;
    if full_range {
        [0.0, 1.0, center, 1.0]
    } else {
        let scale = |steps: f32| max / (steps * unit);
        [16.0 * unit / max, scale(219.0), center, scale(224.0)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Black, white and neutral chroma of each depth and range.
    #[test]
    fn sample_range_maps_the_nominal_levels() {
        for (depth, full, black, white, center) in [
            (8, false, 16.0, 235.0, 128.0),
            (8, true, 0.0, 255.0, 128.0),
            (10, false, 64.0, 940.0, 512.0),
            (10, true, 0.0, 1023.0, 512.0),
        ] {
            let max = ((1 << depth) - 1) as f32;
            let [offset, scale, chroma_offset, _] = sample_range(depth, full);
            assert!(((black / max - offset) * scale).abs() < 1e-5);
            assert!(((white / max - offset) * scale - 1.0).abs() < 1e-5);
            assert!((center / max - chroma_offset).abs() < 1e-5);
        }
    }
}
