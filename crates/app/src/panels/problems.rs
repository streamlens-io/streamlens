//! Errors panel: the problems of the stream, equal ones in one row.

use std::collections::{BTreeSet, HashMap};

use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Color, Element, Fill};
use streamlens_core::{Severity, StreamIndex};

use crate::theme;

/// Rows drawn at most; more different problems than this read as one.
const MAX_ROWS: usize = 200;

struct Group {
    severity: Severity,
    /// Message of the first problem.
    message: String,
    count: u32,
    /// Decode indices.
    frames: BTreeSet<u32>,
}

#[derive(Default)]
pub struct State {
    groups: Vec<Group>,
    /// Severity and message without its numbers → position in `groups`.
    known: HashMap<(Severity, String), usize>,
    /// Frames with an error or a warning (decode indices).
    marked: BTreeSet<u32>,
    /// Diagnostics of the index read so far.
    read: usize,
}

#[derive(Debug, Clone)]
pub enum Message {
    /// A click on a row: go to its next frame.
    Next(usize),
}

impl State {
    /// Forgets the stream.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Adds what a new snapshot of the index has found.
    pub fn read(&mut self, index: &StreamIndex) {
        for d in index.diagnostics.iter_from(self.read) {
            self.add(d.severity, &d.message, d.decode_index);
        }
        self.read = index.diagnostics.len();
    }

    fn add(&mut self, severity: Severity, message: &str, decode_index: u32) {
        let i = self.group(severity, message);
        self.groups[i].count += 1;
        self.groups[i].frames.insert(decode_index);
        if severity > Severity::Info {
            self.marked.insert(decode_index);
        }
    }

    /// [`Self::add`] for the sweep, which can go over the stream again.
    pub fn add_once(&mut self, severity: Severity, message: &str, decode_index: u32) {
        let i = self.group(severity, message);
        if !self.groups[i].frames.contains(&decode_index) {
            self.add(severity, message, decode_index);
        }
    }

    /// Position of the row for problems like this one.
    fn group(&mut self, severity: Severity, message: &str) -> usize {
        let kind = message.replace(|c: char| c.is_ascii_digit(), "");
        *self.known.entry((severity, kind)).or_insert_with(|| {
            self.groups.push(Group {
                severity,
                message: message.into(),
                count: 0,
                frames: BTreeSet::new(),
            });
            self.groups.len() - 1
        })
    }

    /// Problems that are errors or warnings.
    pub fn count(&self) -> u32 {
        let serious = self.groups.iter().filter(|g| g.severity > Severity::Info);
        serious.map(|g| g.count).sum()
    }

    pub fn marked(&self) -> &BTreeSet<u32> {
        &self.marked
    }

    /// The first frame of a group after `current`, from the start again
    /// after the last one.
    pub fn next(&self, group: usize, current: u32) -> Option<u32> {
        let frames = &self.groups.get(group)?.frames;
        let after = frames.range(current + 1..).next();
        after.or_else(|| frames.first()).copied()
    }
}

pub fn view(state: &State) -> Element<'_, Message> {
    if state.groups.is_empty() {
        return container(text("no problems found").size(12).color(theme::DIM))
            .padding(10)
            .into();
    }
    let mut order: Vec<usize> = (0..state.groups.len()).collect();
    order.sort_by_key(|&i| {
        let g = &state.groups[i];
        (std::cmp::Reverse(g.severity), g.frames.first().copied())
    });

    let mut col = column![].spacing(1);
    for &i in order.iter().take(MAX_ROWS) {
        let g = &state.groups[i];
        let (label, color) = match g.severity {
            Severity::Error => ("Error", Color::from_rgb8(0xE5, 0x48, 0x4D)),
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
    if order.len() > MAX_ROWS {
        let more = format!("… {} more kinds of problems", order.len() - MAX_ROWS);
        col = col.push(container(text(more).size(12).color(theme::DIM)).padding([2, 6]));
    }
    scrollable(col.padding(6)).width(Fill).height(Fill).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_problems_share_a_row_and_a_click_goes_to_the_next_frame() {
        let mut state = State::default();
        state.add(Severity::Error, "ended at bit 17", 3);
        state.add(Severity::Error, "ended at bit 230", 9);
        state.add(Severity::Error, "ended at bit 230", 9);
        state.add(Severity::Info, "ended at bit 1", 5);
        state.add_once(Severity::Error, "ended at bit 8", 3);
        assert_eq!(state.groups.len(), 2);
        assert_eq!(state.count(), 3);
        assert!(state.marked().iter().eq(&[3, 9]));
        assert_eq!(state.next(0, 0), Some(3));
        assert_eq!(state.next(0, 3), Some(9));
        assert_eq!(state.next(0, 9), Some(3));
        assert_eq!(state.next(7, 0), None);
    }
}
