//! Statistics over the blocks of one picture.

use streamlens_types::{FrameAnalysis, PredMode};

/// Coding units with one prediction mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModeShare {
    pub mode: PredMode,
    pub count: u32,
    /// Part of the picture that they cover, 0.0..=1.0.
    pub area: f64,
}

/// Sizes of the motion vectors, in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionStats {
    pub count: u64,
    pub zero: u64,
    /// Largest and mean |x| and |y|.
    pub max: (f64, f64),
    pub mean: (f64, f64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockStats {
    pub coding_units: usize,
    /// One entry per mode, in the order of [`PredMode`].
    pub modes: [ModeShare; 5],
    pub qp_range: (i8, i8),
    /// Mean QP of the picture: each block counts by its area.
    pub qp_mean: f64,
    /// `None` without motion vectors.
    pub motion: Option<MotionStats>,
}

impl BlockStats {
    /// `None` when the picture has no block data.
    pub fn of(analysis: &FrameAnalysis) -> Option<Self> {
        const MODES: [PredMode; 5] = [
            PredMode::Intra,
            PredMode::Inter,
            PredMode::Skip,
            PredMode::Direct,
            PredMode::Pcm,
        ];
        let (mut counts, mut areas) = ([0u32; 5], [0u64; 5]);
        let (mut qp_min, mut qp_max, mut qp_sum) = (i8::MAX, i8::MIN, 0i64);
        for cu in &analysis.cus {
            let area = cu.rect.w as u64 * cu.rect.h as u64;
            counts[cu.pred as usize] += 1;
            areas[cu.pred as usize] += area;
            qp_min = qp_min.min(cu.qp);
            qp_max = qp_max.max(cu.qp);
            qp_sum += cu.qp as i64 * area as i64;
        }
        let total: u64 = areas.iter().sum();
        if total == 0 {
            return None;
        }

        let (mut count, mut zero) = (0u64, 0u64);
        let (mut max, mut sum) = ((0u32, 0u32), (0u64, 0u64));
        let inter = analysis.pus.iter().filter_map(|pu| pu.inter.as_ref());
        for mv in inter.flat_map(|inter| inter.mv.iter().flatten()) {
            let (x, y) = (mv.x.unsigned_abs() as u32, mv.y.unsigned_abs() as u32);
            count += 1;
            zero += (x == 0 && y == 0) as u64;
            max = (max.0.max(x), max.1.max(y));
            sum = (sum.0 + x as u64, sum.1 + y as u64);
        }
        // Vectors are in quarters of a pixel.
        let mean = |sum: u64| sum as f64 / count as f64 / 4.0;
        Some(Self {
            coding_units: analysis.cus.len(),
            modes: std::array::from_fn(|i| ModeShare {
                mode: MODES[i],
                count: counts[i],
                area: areas[i] as f64 / total as f64,
            }),
            qp_range: (qp_min, qp_max),
            qp_mean: qp_sum as f64 / total as f64,
            motion: (count > 0).then(|| MotionStats {
                count,
                zero,
                max: (max.0 as f64 / 4.0, max.1 as f64 / 4.0),
                mean: (mean(sum.0), mean(sum.1)),
            }),
        })
    }

    /// Part of the picture with this prediction mode, 0.0..=1.0.
    pub fn area(&self, mode: PredMode) -> f64 {
        self.modes[mode as usize].area
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The slow way, pixel by pixel.
    #[test]
    fn counts_blocks_by_their_area() {
        for name in ["h264_partitions.mp4", "hevc_8bit.265"] {
            let path = format!("{}/../../fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
            let mut session = crate::Session::open(std::path::Path::new(&path), |_| {}).unwrap();
            let frame = session.frame(5).unwrap();
            let a = &frame.analysis;
            let stats = BlockStats::of(a).unwrap();

            let (mut qp, mut skipped) = (0f64, 0f64);
            for y in 0..a.height as u16 {
                for x in 0..a.width as u16 {
                    let cu = a.cu_at(x, y).unwrap();
                    qp += cu.qp as f64;
                    skipped += (cu.pred == PredMode::Skip) as u8 as f64;
                }
            }
            let pixels = (a.width * a.height) as f64;
            assert!((stats.qp_mean - qp / pixels).abs() < 1e-9, "{name}");
            let skip = stats.area(PredMode::Skip);
            assert!((skip - skipped / pixels).abs() < 1e-9, "{name}");
            assert!(skip > 0.0 && stats.motion.is_some(), "{name}");
            let areas: f64 = stats.modes.iter().map(|m| m.area).sum();
            assert!((areas - 1.0).abs() < 1e-9, "{name}");
        }
    }
}
