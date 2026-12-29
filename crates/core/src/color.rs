//! What the samples of a stream mean as red, green and blue.

use crate::overlays::Rgb;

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

    /// The color of normalized samples; `range` comes from [`sample_range`].
    /// `frame_view.wgsl` in the app does the same on the GPU.
    pub fn to_rgb(self, [y, u, v]: [f32; 3], range: [f32; 4]) -> Rgb {
        let luma = |s: f32| (s - range[0]) * range[1];
        let chroma = |s: f32| (s - range[2]) * range[3];
        // Red from Cr, green from Cb and Cr, blue from Cb.
        let [rv, gu, gv, bu] = match self {
            Self::Bt601 => [1.402, 0.344136, 0.714136, 1.772],
            Self::Bt709 => [1.5748, 0.1873, 0.4681, 1.8556],
            Self::Bt2020 => [1.4746, 0.16455, 0.57135, 1.8814],
            Self::Rgb => return [v, y, u].map(|s| luma(s).clamp(0.0, 1.0)),
        };
        let (y, u, v) = (luma(y), chroma(u), chroma(v));
        [y + rv * v, y - gu * u - gv * v, y + bu * u].map(|c| c.clamp(0.0, 1.0))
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

    /// Pure red has these samples in each matrix (H.273 equations 32 to 40).
    #[test]
    fn to_rgb_gives_pure_red() {
        for (matrix, full, red) in [
            (ColorMatrix::Bt601, false, [81.0, 90.0, 240.0]),
            (ColorMatrix::Bt601, true, [76.0, 85.0, 255.0]),
            (ColorMatrix::Bt709, false, [63.0, 102.0, 240.0]),
            (ColorMatrix::Bt2020, false, [74.0, 97.0, 240.0]),
            // The planes are G, B and R.
            (ColorMatrix::Rgb, true, [0.0, 0.0, 255.0]),
        ] {
            let samples = red.map(|s: f32| s / 255.0);
            let [r, g, b] = matrix.to_rgb(samples, sample_range(8, full));
            // The samples are rounded.
            assert!(r > 0.99 && g < 0.01 && b < 0.01, "{matrix:?} {r} {g} {b}");
        }
    }
}
