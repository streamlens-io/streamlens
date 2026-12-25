//! Per-block decode analysis for a single frame, produced by the analysis
//! decoder elements.
//!
//! The model is codec-agnostic: an H.264 macroblock is a [`SuperBlock`] with a
//! single [`CodingUnit`] (its sub-macroblock partitions become
//! [`PredictionUnit`]s, its 4x4/8x8 transforms [`TransformUnit`]s); an HEVC
//! CTU is a [`SuperBlock`] whose quadtree leaves are the coding units.

use std::ops::Range;
use std::sync::Arc;

use crate::frame::Codec;

/// The costly parts of the analysis, which the decoders capture on request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capture {
    /// [`FrameAnalysis::stages`].
    pub stages: bool,
    /// [`FrameAnalysis::loop_filter`].
    pub loop_filter: bool,
    /// [`FrameAnalysis::coefficients`].
    pub coefficients: bool,
}

/// Pixel-space rectangle (luma coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub fn contains(&self, x: u16, y: u16) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// Motion vector in quarter-pel units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MotionVector {
    pub x: i16,
    pub y: i16,
}

/// Prediction mode of a coding unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PredMode {
    Intra,
    Inter,
    /// Inter with no residual and inferred motion (HEVC skip, AVC P/B skip).
    Skip,
    /// AVC B-direct.
    Direct,
    Pcm,
}

/// Inter prediction info of one prediction unit.
#[derive(Debug, Clone, Copy, Default)]
pub struct InterInfo {
    /// Per reference list; `None` when the list is unused.
    pub mv: [Option<MotionVector>; 2],
    /// Motion vector difference as coded (when known).
    pub mvd: [Option<MotionVector>; 2],
    pub ref_idx: [Option<u8>; 2],
    /// POC of the referenced picture per list (resolved).
    pub ref_poc: [Option<i32>; 2],
    /// HEVC merge flag / index.
    pub merge: Option<u8>,
}

/// Intra prediction info of one prediction unit.
#[derive(Debug, Clone, Copy)]
pub struct IntraInfo {
    /// Codec-specific luma mode (AVC: 0..8 / 16x16 modes, HEVC: 0..34).
    pub luma_mode: u8,
    pub chroma_mode: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct PredictionUnit {
    pub rect: Rect,
    pub inter: Option<InterInfo>,
    pub intra: Option<IntraInfo>,
}

#[derive(Debug, Clone, Copy)]
pub struct TransformUnit {
    pub rect: Rect,
    /// Width and height of the whole block; `rect` is smaller where the
    /// picture is cropped. See [`FrameAnalysis::transform_block`].
    pub size: u8,
    pub depth: u8,
    pub cbf_luma: bool,
    /// Chroma coded-block flags; `None` when the decoder doesn't report
    /// them (H.265 internals). H.264 reports them at MB granularity.
    pub cbf_cb: Option<bool>,
    pub cbf_cr: Option<bool>,
}

/// Coded bits attributed to a block, when the decoder reports it.
/// How far the entropy decoder moved on in the block. CABAC packs several
/// symbols into one bit, so a skipped block can have 0. Neither decoder can
/// split prediction vs transform bits, so only the total exists.
#[derive(Debug, Clone, Copy, Default)]
pub struct BlockBits {
    pub total: u32,
}

/// Range into one of the [`FrameAnalysis`] arenas: (start, len).
///
/// Blocks live in flat per-frame vectors instead of nested `Vec`s — a 4K
/// frame has ~32k macroblocks, and per-block heap allocations dominated the
/// decode cost before flattening.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ArenaRange {
    pub start: u32,
    pub len: u32,
}

impl ArenaRange {
    pub fn as_range(&self) -> std::ops::Range<usize> {
        self.start as usize..(self.start + self.len) as usize
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CodingUnit {
    pub rect: Rect,
    /// Quadtree depth (0 for AVC macroblocks).
    pub depth: u8,
    pub qp: i8,
    pub pred: PredMode,
    /// Prediction units, in [`FrameAnalysis::pus`].
    pub pus: ArenaRange,
    /// Transform units, in [`FrameAnalysis::tus`].
    pub tus: ArenaRange,
    pub bits: Option<BlockBits>,
}

/// One CTU (HEVC) or macroblock (AVC).
#[derive(Debug, Clone)]
pub struct SuperBlock {
    pub rect: Rect,
    pub slice_index: u16,
    pub tile_index: u16,
    /// A field macroblock (AVC). The rects of a pair of field macroblocks are
    /// one above the other, but its rows alternate in the picture: row `r` of
    /// the upper one is row `2r` of the pair, of the lower one row `2r + 1`.
    pub field: bool,
    /// Coding units, in [`FrameAnalysis::cus`].
    pub cus: ArenaRange,
    /// Bits that belong to none of its coding units: the SAO syntax, the split
    /// flags and the end_of_slice_segment_flag of a CTU. 0 for AVC. The bits
    /// of coding units that the cropping window hides are not in here.
    pub bits_outside_cus: u32,
}

/// Chroma subsampling of a planar image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subsampling {
    Cs400,
    Cs420,
    Cs422,
    Cs444,
}

/// A planar YUV image owned by the analysis layer (no decoder types leak
/// past the media crate). Samples are u8 for 8-bit, little-endian u16 pairs
/// for >8-bit.
#[derive(Debug, Clone)]
pub struct PlanarImage {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub subsampling: Subsampling,
    /// Y, Cb, Cr (Cb/Cr absent for monochrome). Tightly packed, no padding.
    pub planes: Vec<Vec<u8>>,
}

impl PlanarImage {
    pub fn plane_dims(&self, plane: usize) -> (u32, u32) {
        let (sx, sy) = match (plane, self.subsampling) {
            (0, _) | (_, Subsampling::Cs444) => (1, 1),
            (_, Subsampling::Cs422) => (2, 1),
            (_, Subsampling::Cs420) => (2, 2),
            (_, Subsampling::Cs400) => return (0, 0),
        };
        (self.width.div_ceil(sx), self.height.div_ceil(sy))
    }

    pub fn bytes_per_sample(&self) -> u32 {
        if self.bit_depth > 8 {
            2
        } else {
            1
        }
    }
}

/// Residual samples are signed; stored as i16 planes with the same geometry
/// rules as [`PlanarImage`].
#[derive(Debug, Clone)]
pub struct SignedImage {
    pub width: u32,
    pub height: u32,
    pub subsampling: Subsampling,
    pub planes: Vec<Vec<i16>>,
}

/// Reconstruction stages a decoder can expose besides the final output.
#[derive(Debug, Clone, Default)]
pub struct StagePlanes {
    pub predicted: Option<Arc<PlanarImage>>,
    /// Reconstruction before in-loop filtering (deblock/SAO).
    pub unfiltered: Option<Arc<PlanarImage>>,
    pub residual: Option<SignedImage>,
}

/// The non-zero transform coefficients of one plane, in compressed rows.
///
/// They are dequantized: what goes into the inverse transform. Coefficient
/// (u, v) of the transform block at (x, y) is at (x + u, y + v); u is the
/// horizontal frequency. Blocks without a transform (H.265 transform skip,
/// lossless blocks of both codecs) have the values that are coded there
/// instead, at the position (u, v) that they are coded for: scaled for
/// transform skip, before a rotation or RDPCM.
///
/// H.264: the DC coefficients of Intra 16x16 luma and of chroma have a
/// transform of their own. The table has its scaled result, which is the DC of
/// the 4x4 blocks. Blocks of field macroblocks are where [`SuperBlock::field`]
/// puts them.
#[derive(Debug, Clone)]
pub struct CoefficientPlane {
    /// Position of the cropped picture in the coded one, in samples of this
    /// plane. The table covers the whole coded picture.
    pub crop: (u32, u32),
    /// Row `y` of the coded picture is `row_starts[y]..row_starts[y + 1]` of
    /// `columns` (ascending) and `values`.
    pub row_starts: Vec<u32>,
    pub columns: Vec<u16>,
    pub values: Vec<i32>,
}

/// A non-zero coefficient; its position is in samples of its plane in the
/// cropped picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Coefficient {
    pub x: i32,
    pub y: i32,
    pub value: i32,
}

impl CoefficientPlane {
    /// The coefficients in a part of the plane, row by row. Positions are in
    /// the cropped picture; a transform block at its edge can start before 0
    /// or end past the size of the picture.
    pub fn in_rect(&self, x: Range<i32>, y: Range<i32>) -> impl Iterator<Item = Coefficient> + '_ {
        let (crop_x, crop_y) = (self.crop.0 as i32, self.crop.1 as i32);
        let rows = self.row_starts.len() as i32 - 1;
        let (first, last) = (x.start + crop_x, x.end + crop_x);
        ((y.start + crop_y).max(0)..(y.end + crop_y).min(rows)).flat_map(move |row| {
            let start = self.row_starts[row as usize] as usize;
            let columns = &self.columns[start..self.row_starts[row as usize + 1] as usize];
            let from = columns.partition_point(|c| (*c as i32) < first);
            let to = columns.partition_point(|c| (*c as i32) < last).max(from);
            (from..to).map(move |i| Coefficient {
                x: columns[i] as i32 - crop_x,
                y: row - crop_y,
                value: self.values[start + i],
            })
        })
    }
}

/// Sample adaptive offset of one color component of a CTU (H.265 7.4.9.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sao {
    Off,
    /// `offsets` are for four consecutive bands of 1/32 of the sample range,
    /// the first of which is `position`.
    Band {
        position: u8,
        offsets: [i8; 4],
    },
    /// `class`: compares with the neighbours at 0 = left and right, 1 = above
    /// and below, 2 = 135 degrees, 3 = 45 degrees. `offsets` are for a local
    /// minimum, a concave corner, a convex corner and a local maximum.
    Edge {
        class: u8,
        offsets: [i8; 4],
    },
}

/// The decisions of the in-loop filters.
#[derive(Debug, Clone)]
pub struct LoopFilter {
    /// Deblocking strength (bS) of the edges of every 4x4 luma unit, row-major:
    /// the left edge in the low nibble, the top edge in the high one. 0 = the
    /// filter does not run there. The units are aligned in the coded picture,
    /// so read them with [`FrameAnalysis::edge_strengths_at`] and
    /// [`FrameAnalysis::deblocked_edges`].
    pub edge_strengths: Vec<u8>,
    /// Y, Cb, Cr of every superblock, in the order of
    /// [`FrameAnalysis::superblocks`]. Empty for H.264.
    pub sao: Vec<[Sao; 3]>,
}

/// Deblocking strength at the left and top edge of a 4x4 luma unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeStrengths {
    pub left: u8,
    pub top: u8,
}

/// The visible part of an edge of a 4x4 luma unit: it starts at the top left
/// corner of the sample (`x`, `y`) and goes down (`vertical`) or right.
///
/// The rows of field macroblocks are those of [`SuperBlock::field`]. In H.264
/// frames with both kinds, an edge between them can have a strength per field;
/// this is the larger one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeblockedEdge {
    pub x: u16,
    pub y: u16,
    pub len: u16,
    pub vertical: bool,
    /// AVC: 1..=4, HEVC: 1..=2.
    pub strength: u8,
}

/// Everything the analysis decoder knows about one decoded frame.
///
/// Block storage is arena-style: superblocks reference ranges of `cus`,
/// coding units reference ranges of `pus`/`tus`.
#[derive(Debug, Clone)]
pub struct FrameAnalysis {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// Position of this (cropped) picture in the coded one. The superblock
    /// grid starts at the coded origin; all rects are in the cropped picture.
    pub crop_x: u32,
    pub crop_y: u32,
    /// 16 for AVC; CTU size (16/32/64) for HEVC.
    pub superblock_size: u32,
    pub poc: i32,
    /// Row-major grid of the superblocks that the cropped picture shows.
    pub superblocks: Vec<SuperBlock>,
    pub cus: Vec<CodingUnit>,
    pub pus: Vec<PredictionUnit>,
    pub tus: Vec<TransformUnit>,
    /// The decoder can capture the stages of video in this format.
    pub stages_supported: bool,
    pub stages: StagePlanes,
    /// Present when captured ([`Capture::loop_filter`]).
    pub loop_filter: Option<LoopFilter>,
    /// Y, Cb, Cr, or Y alone in a monochrome stream. Present when captured
    /// ([`Capture::coefficients`]).
    pub coefficients: Option<Vec<CoefficientPlane>>,
}

impl FrameAnalysis {
    pub fn superblocks_per_row(&self) -> u32 {
        (self.crop_x % self.superblock_size + self.width).div_ceil(self.superblock_size)
    }

    pub fn cus_of(&self, sb: &SuperBlock) -> &[CodingUnit] {
        &self.cus[sb.cus.as_range()]
    }

    pub fn pus_of(&self, cu: &CodingUnit) -> &[PredictionUnit] {
        &self.pus[cu.pus.as_range()]
    }

    pub fn tus_of(&self, cu: &CodingUnit) -> &[TransformUnit] {
        &self.tus[cu.tus.as_range()]
    }

    /// Columns and rows of the whole transform block in luma, for
    /// [`CoefficientPlane::in_rect`]. They are relative to the cropped
    /// picture, but include what is cropped off.
    pub fn transform_block(&self, tu: &TransformUnit) -> (Range<i32>, Range<i32>) {
        // Blocks are aligned to their size in the coded picture.
        let span = |at: u16, crop: u32| {
            let coded = at as u32 + crop;
            let start = (coded - coded % tu.size as u32) as i32 - crop as i32;
            start..start + tu.size as i32
        };
        (span(tu.rect.x, self.crop_x), span(tu.rect.y, self.crop_y))
    }

    /// Superblock containing the given luma pixel.
    pub fn superblock_at(&self, x: u16, y: u16) -> Option<&SuperBlock> {
        self.superblocks.get(self.superblock_index(x, y))
    }

    fn superblock_index(&self, x: u16, y: u16) -> usize {
        let row = (self.crop_y % self.superblock_size + y as u32) / self.superblock_size;
        let col = (self.crop_x % self.superblock_size + x as u32) / self.superblock_size;
        (row * self.superblocks_per_row() + col) as usize
    }

    /// Deepest coding unit containing the given luma pixel.
    pub fn cu_at(&self, x: u16, y: u16) -> Option<&CodingUnit> {
        let sb = self.superblock_at(x, y)?;
        self.cus_of(sb).iter().find(|cu| cu.rect.contains(x, y))
    }

    /// SAO of the superblock containing the given luma pixel, per component.
    pub fn sao_at(&self, x: u16, y: u16) -> Option<&[Sao; 3]> {
        let filter = self.loop_filter.as_ref()?;
        filter.sao.get(self.superblock_index(x, y))
    }

    /// Edge strengths of the 4x4 unit containing the given luma pixel.
    pub fn edge_strengths_at(&self, x: u16, y: u16) -> Option<EdgeStrengths> {
        let row = (self.crop_y % 4 + y as u32) / 4;
        let col = (self.crop_x % 4 + x as u32) / 4;
        let units = &self.loop_filter.as_ref()?.edge_strengths;
        let unit = units.get((row * self.edge_units_per_row() + col) as usize)?;
        Some(EdgeStrengths {
            left: unit & 15,
            top: unit >> 4,
        })
    }

    /// Every edge in the picture where the deblocking filter runs. Edges in
    /// the part that is cropped off are left out.
    pub fn deblocked_edges(&self) -> impl Iterator<Item = DeblockedEdge> + '_ {
        let units = self.loop_filter.iter().flat_map(|f| &f.edge_strengths);
        let per_row = self.edge_units_per_row();
        // The visible part of a unit, and whether its first sample is.
        let span = |index: u32, crop: u32, visible: u32| {
            let start = (index * 4) as i32 - (crop % 4) as i32;
            let end = (start + 4).min(visible as i32);
            (start.max(0) as u16, end as u16, start >= 0)
        };
        units.enumerate().flat_map(move |(i, &unit)| {
            let (x, x_end, left) = span(i as u32 % per_row, self.crop_x, self.width);
            let (y, y_end, top) = span(i as u32 / per_row, self.crop_y, self.height);
            let edge = |vertical, len, strength| DeblockedEdge {
                x,
                y,
                len,
                vertical,
                strength,
            };
            let left = (left && unit & 15 > 0).then(|| edge(true, y_end - y, unit & 15));
            let top = (top && unit >> 4 > 0).then(|| edge(false, x_end - x, unit >> 4));
            left.into_iter().chain(top)
        })
    }

    fn edge_units_per_row(&self) -> u32 {
        (self.crop_x % 4 + self.width).div_ceil(4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 8x6 luma samples at (6, 3) of the coded picture: the columns of units
    /// start at x = -2, 2, 6 and the rows at y = -3, 1, 5.
    #[test]
    fn edges_of_a_crop_that_cuts_the_units() {
        let analysis = FrameAnalysis {
            codec: Codec::H265,
            width: 8,
            height: 6,
            crop_x: 6,
            crop_y: 3,
            superblock_size: 16,
            poc: 0,
            superblocks: Vec::new(),
            cus: Vec::new(),
            pus: Vec::new(),
            tus: Vec::new(),
            stages_supported: false,
            stages: StagePlanes::default(),
            loop_filter: Some(LoopFilter {
                edge_strengths: vec![0x11, 0x12, 0, 0x21, 0, 0, 0, 0, 0x21],
                sao: Vec::new(),
            }),
            coefficients: None,
        };
        let at = |x, y| analysis.edge_strengths_at(x, y).map(|e| (e.left, e.top));
        assert_eq!(at(1, 0), Some((1, 1)));
        assert_eq!(at(2, 0), Some((2, 1)));
        assert_eq!(at(1, 1), Some((1, 2)));
        assert_eq!(at(7, 5), Some((1, 2)));
        assert_eq!(at(5, 5), Some((0, 0)));

        let edges: Vec<_> = analysis
            .deblocked_edges()
            .map(|e| (e.x, e.y, e.len, e.vertical, e.strength))
            .collect();
        assert_eq!(
            edges,
            [
                (2, 0, 1, true, 2),
                (0, 1, 2, false, 2),
                (6, 5, 1, true, 1),
                (6, 5, 2, false, 2),
            ]
        );

        // The 8x8 block at (8, 0) of the coded picture.
        let tu = TransformUnit {
            rect: Rect {
                x: 2,
                y: 0,
                w: 6,
                h: 5,
            },
            size: 8,
            depth: 0,
            cbf_luma: true,
            cbf_cb: None,
            cbf_cr: None,
        };
        assert_eq!(analysis.transform_block(&tu), (2..10, -3..5));
    }

    #[test]
    fn coefficients_in_a_rect() {
        // Of a coded picture with 3 rows, cropped by 2 columns and 1 row.
        let plane = CoefficientPlane {
            crop: (2, 1),
            row_starts: vec![0, 3, 3, 5],
            columns: vec![0, 3, 4, 1, 3],
            values: vec![10, 11, 12, 13, 14],
        };
        let get = |x, y| -> Vec<_> { plane.in_rect(x, y).map(|c| (c.x, c.y, c.value)).collect() };
        assert_eq!(get(-2..2, -1..1), [(-2, -1, 10), (1, -1, 11)]);
        assert_eq!(get(0..9, 0..9), [(1, 1, 14)]);
        assert_eq!(get(-9..9, -9..9).len(), 5);
        assert_eq!(get(2..2, -1..0), []);
    }
}
