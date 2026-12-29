//! The coefficient table of Block Info: the transform block at a pixel.

use iced::widget::{column, row, scrollable, text};
use iced::{Color, Element, Fill};
use streamlens_core::coefficients::{block_at, table};
use streamlens_core::DecodedFrame;

use crate::app::Message;
use crate::theme;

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
