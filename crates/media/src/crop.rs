use streamlens_types::{Rect, Subsampling};

/// The part of the coded picture that the decoder outputs. The decoders
/// report blocks in the coded picture.
#[derive(Clone, Copy)]
pub(crate) struct CropWindow {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl CropWindow {
    /// The visible part of a block, in the cropped picture. `None` when the
    /// block is fully outside.
    pub fn clip(&self, block: Rect) -> Option<Rect> {
        let span = |at: u16, size: u16, crop: u32, visible: u32| {
            let start = (at as u32).max(crop);
            let end = (at as u32 + size as u32).min(crop + visible);
            (start < end).then(|| ((start - crop) as u16, (end - start) as u16))
        };
        let (x, w) = span(block.x, block.w, self.x, self.width)?;
        let (y, h) = span(block.y, block.h, self.y, self.height)?;
        Some(Rect { x, y, w, h })
    }

    /// Sample position of the window in a plane.
    pub fn plane_origin(&self, subsampling: Subsampling, plane: usize) -> (u32, u32) {
        let (sx, sy) = match (plane, subsampling) {
            (0, _) | (_, Subsampling::Cs444) => (0, 0),
            (_, Subsampling::Cs422) => (1, 0),
            _ => (1, 1),
        };
        (self.x >> sx, self.y >> sy)
    }

    /// Columns and rows of the `size`-sized blocks that are visible.
    pub fn grid(&self, size: u32) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
        (
            self.x / size..(self.x + self.width).div_ceil(size),
            self.y / size..(self.y + self.height).div_ceil(size),
        )
    }
}
