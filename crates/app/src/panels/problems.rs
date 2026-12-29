//! Errors panel: the problems of the stream, equal ones in one row.

use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Color, Element, Fill};
use streamlens_core::{Problems, Severity};

use crate::theme;

/// Rows drawn at most; more different problems than this read as one.
const MAX_ROWS: usize = 200;

#[derive(Debug, Clone)]
pub enum Message {
    /// A click on a row: go to its next frame.
    Next(usize),
}

pub fn view(problems: &Problems) -> Element<'_, Message> {
    let groups = problems.sorted();
    if groups.is_empty() {
        return container(text("no problems found").size(12).color(theme::DIM))
            .padding(10)
            .into();
    }
    let mut col = column![].spacing(1);
    for &(i, g) in groups.iter().take(MAX_ROWS) {
        let (label, color) = match g.severity {
            Severity::Error => ("Error", theme::ERROR),
            Severity::Warning => ("Warning", Color::from_rgb8(0xE5, 0xA0, 0x3C)),
            Severity::Info => ("Info", Color::from_rgb8(0x4D, 0x82, 0xE5)),
        };
        let place = match g.frames.len() {
            1 => format!("frame {}", g.frames.first().unwrap_or(&0)),
            n => format!("{n} frames"),
        };
        let count = match g.count {
            1 => String::new(),
            n => format!("×{n}"),
        };
        col = col.push(
            button(
                row![
                    container(theme::badge(label.into(), color)).width(70),
                    text(place).size(12).color(theme::DIM).width(90),
                    text(count).size(12).color(theme::DIM).width(50),
                    text(&g.message).size(12).width(Fill),
                ]
                .spacing(8)
                .align_y(iced::Alignment::Center),
            )
            .style(theme::flat_button)
            .padding([2, 6])
            .on_press(Message::Next(i)),
        );
    }
    if groups.len() > MAX_ROWS {
        let more = format!("… {} more kinds of problems", groups.len() - MAX_ROWS);
        col = col.push(container(text(more).size(12).color(theme::DIM)).padding([2, 6]));
    }
    scrollable(col.padding(6)).width(Fill).height(Fill).into()
}
