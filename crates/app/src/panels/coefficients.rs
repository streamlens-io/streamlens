//! The coefficient table of Block Info: the transform block at a pixel.

use std::ops::Range;

use iced::widget::{column, row, scrollable, text};
use iced::{Color, Element, Fill};
use streamlens_core::DecodedFrame;
use streamlens_types::{CoefficientPlane, FrameAnalysis, Subsampling};

use crate::app::Message;
use crate::theme;

/// Smallest transform block of both codecs, also for subsampled chroma.
const MIN_SIZE: u32 = 4;

/// Columns and rows of the transform block of a plane that covers this luma
/// pixel, in samples of the plane.
fn block_at(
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
fn table(plane: &CoefficientPlane, x: &Range<i32>, y: &Range<i32>) -> Vec<Vec<i32>> {
    let coefficients = || plane.in_rect(x.clone(), y.clone());
    let width = coefficients().map(|c| c.x + 1 - x.start).max().unwrap_or(0);
    let height = coefficients().map(|c| c.y + 1 - y.start).max().unwrap_or(0);
    let mut rows = vec![vec![0; width as usize]; height as usize];
    for c in coefficients() {
        rows[(c.y - y.start) as usize][(c.x - x.start) as usize] = c.value;
    }
    rows
}

/// The chip that shows and hides the table, and the table.
pub fn view(
    frame: &DecodedFrame,
    pixel: (u16, u16),
    plane: usize,
    shown: bool,
) -> Element<'_, Message> {
    let chip = theme::chip("Coefficients", shown, Message::ToggleCoefficients);
    if !shown {
        return chip;
    }
    let a = &*frame.analysis;
    let name = ["Y", "Cb", "Cr"][plane];
    let note = |s: String| text(s).size(11).color(theme::DIM);
    let block = block_at(a, frame.image.subsampling, plane, pixel);
    let planes = a.coefficients.as_ref();
    let found = block.zip(planes.and_then(|p| p.get(plane)));
    let found = found.map(|((x, y), plane)| (table(plane, &x, &y), x, y));
    let Some((rows, x, y)) = found.filter(|(rows, ..)| !rows.is_empty()) else {
        let none = note(format!("no {name} coefficients"));
        return column![chip, none].spacing(6).into();
    };
    let size = x.len();
    let (left, top) = (x.start, y.start);
    let title = note(format!(
        "{name} {size}×{size} @ ({left}, {top}), dequantized"
    ));

    let digits = rows.iter().flatten().map(|v| v.to_string().len()).max();
    let width = digits.unwrap_or(0).max(2) + 1;
    let line = |label: String, cells: Vec<String>, color: Option<Color>| {
        let cells: String = cells.iter().map(|c| format!("{c:>width$}")).collect();
        let mono = |s: String| text(s).size(11).font(iced::Font::MONOSPACE);
        row![
            mono(format!("{label:>2}")).color(theme::DIM),
            mono(cells).color_maybe(color)
        ]
    };
    let columns = (0..rows[0].len()).map(|u| u.to_string()).collect();
    let mut lines = column![line(String::new(), columns, Some(theme::DIM))];
    for (v, values) in rows.iter().enumerate() {
        let cell = |c: &i32| match c {
            0 => "·".to_string(),
            c => c.to_string(),
        };
        let values = values.iter().map(cell).collect();
        lines = lines.push(line(v.to_string(), values, None));
    }
    // With a spacing, the bar gets its own space below the last row.
    let bar = scrollable::Scrollbar::new().spacing(2);
    let lines = scrollable(lines)
        .direction(scrollable::Direction::Horizontal(bar))
        .width(Fill);
    column![chip, title, lines].spacing(6).into()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use streamlens_core::Session;
    use streamlens_types::Capture;

    use super::*;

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
