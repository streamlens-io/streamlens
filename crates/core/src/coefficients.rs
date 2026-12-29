//! The transform coefficients at a pixel.

use std::ops::Range;

use streamlens_types::{CoefficientPlane, FrameAnalysis, Subsampling};

/// Smallest transform block of both codecs, also for subsampled chroma.
const MIN_SIZE: u32 = 4;

/// Columns and rows of the transform block of a plane that covers this luma
/// pixel, in samples of the plane.
pub fn block_at(
    a: &FrameAnalysis,
    subsampling: Subsampling,
    plane: usize,
    (x, y): (u16, u16),
) -> Option<(Range<i32>, Range<i32>)> {
    let cu = a.cu_at(x, y)?;
    let tu = a.tus_of(cu).iter().find(|tu| tu.rect.contains(x, y))?;
    let (sx, sy) = match (plane, subsampling) {
        (0, _) => return Some(a.transform_block(tu)),
        (_, Subsampling::Cs444) => (1, 1),
        (_, Subsampling::Cs422) => (2, 1),
        (_, Subsampling::Cs420) => (2, 2),
        (_, Subsampling::Cs400) => return None,
    };
    // Square also in 4:2:2, where a luma block has two above each other.
    let size = (tu.size as u32 / sx).max(MIN_SIZE);
    let span = |at: u16, crop: u32, sub: u32| {
        let coded = (at as u32 + crop) / sub;
        let start = (coded - coded % size) as i32 - (crop / sub) as i32;
        start..start + size as i32
    };
    Some((span(x, a.crop_x, sx), span(y, a.crop_y, sy)))
}

/// The rows of a block up to its last non-zero row and column.
pub fn table(plane: &CoefficientPlane, x: &Range<i32>, y: &Range<i32>) -> Vec<Vec<i32>> {
    let coefficients = || plane.in_rect(x.clone(), y.clone());
    let width = coefficients().map(|c| c.x + 1 - x.start).max().unwrap_or(0);
    let height = coefficients().map(|c| c.y + 1 - y.start).max().unwrap_or(0);
    let mut rows = vec![vec![0; width as usize]; height as usize];
    for c in coefficients() {
        rows[(c.y - y.start) as usize][(c.x - x.start) as usize] = c.value;
    }
    rows
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use streamlens_types::Capture;

    use super::*;
    use crate::Session;

    #[test]
    fn the_blocks_of_all_pixels_hold_each_coefficient_once() {
        for (name, sizes) in [
            ("h264_prog.264", [&[4, 8][..], &[4]]),
            ("h264_422.264", [&[4, 8], &[4]]),
            ("hevc_8bit.265", [&[4, 8, 16, 32], &[4, 8, 16]]),
            ("hevc_444.265", [&[4, 8, 16, 32], &[4, 8, 16, 32]]),
            ("h264_cropped_all_sides.264", [&[4, 8], &[4]]),
            ("hevc_cropped_all_sides.265", [&[4, 8, 16, 32], &[4, 8, 16]]),
        ] {
            let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures");
            let path = std::path::Path::new(fixtures).join(name);
            let mut session = Session::open(path.as_path(), |_| {}).unwrap();
            session.set_capture(Capture {
                coefficients: true,
                ..Capture::default()
            });
            let frame = session.frame(1).unwrap();
            let a = &*frame.analysis;
            for (p, plane) in a.coefficients.as_ref().unwrap().iter().enumerate() {
                let pixels = (0..a.height as u16)
                    .step_by(2)
                    .flat_map(|y| (0..a.width as u16).step_by(2).map(move |x| (x, y)));
                let blocks: HashSet<_> = pixels
                    .filter_map(|at| block_at(a, frame.image.subsampling, p, at))
                    .collect();
                let mut found = 0;
                for (x, y) in &blocks {
                    let rows = table(plane, x, y);
                    found += rows.iter().flatten().filter(|v| **v != 0).count();
                    if let Some(last) = rows.last() {
                        assert!(sizes[p.min(1)].contains(&x.len()), "{name} {p}: {x:?}");
                        // Aligned in the coded picture.
                        let size = x.len() as i32;
                        assert_eq!((x.start + plane.crop.0 as i32) % size, 0, "{name} {p}");
                        assert_eq!((y.start + plane.crop.1 as i32) % size, 0, "{name} {p}");
                        assert!(last.iter().any(|v| *v != 0));
                        assert!(rows.iter().any(|row| row[row.len() - 1] != 0));
                    }
                }
                assert!(found > 0, "{name} {p}");
                if plane.crop == (0, 0) {
                    assert_eq!(found, plane.values.len(), "{name} {p}");
                }
                let (w, h) = frame.image.plane_dims(p);
                for c in plane.in_rect(0..w as i32, 0..h as i32) {
                    let holds =
                        |(x, y): &(Range<i32>, Range<i32>)| x.contains(&c.x) && y.contains(&c.y);
                    assert_eq!(
                        blocks.iter().filter(|b| holds(b)).count(),
                        1,
                        "{name} {c:?}"
                    );
                }
            }
        }
    }
}
