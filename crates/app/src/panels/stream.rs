//! Stream panel: the access units around the current frame and their NALs.

use iced::widget::{column, scrollable, text};
use iced::{Element, Fill};
use streamlens_core::StreamIndex;

use super::{nav_row, nav_row_colored};
use crate::app::Message;
use crate::theme;

/// Stream Viewer: AU/NAL inventory around the current frame, synced to it.
pub fn view<'a>(index: &'a StreamIndex, current: u32) -> Element<'a, Message> {
    const WINDOW: u32 = 50;
    let from = current.saturating_sub(WINDOW);
    let to = (current + WINDOW).min(index.frames.len() as u32 - 1);

    let mut col = column![].spacing(1);
    if from > 0 {
        col = col.push(nav_row(format!("… {from} earlier frames"), 0));
    }
    for i in from..=to {
        let f = &index.frames[i as usize];
        let au = &index.analysis[i as usize];
        let marker = if i == current { "▶" } else { " " };
        let head = format!(
            "{marker} AU {i} — {:?} POC {} — {} B @ {:#x}",
            f.frame_type, f.poc, f.size_bytes, f.file_offset
        );
        col = col.push(nav_row_colored(
            head,
            i,
            theme::frame_type_color(f.frame_type),
        ));
        if i == current {
            // NALs of the Annex B access unit; offsets are relative to it.
            for nal in &au.nals {
                let row = text(format!(
                    "      {} — {} B @ +{:#x}{}",
                    nal.name,
                    nal.size,
                    nal.offset,
                    if nal.inserted {
                        " (not in file: inserted for decoding)"
                    } else {
                        ""
                    }
                ))
                .size(11);
                col = col.push(if nal.inserted {
                    row.color(theme::DIM)
                } else {
                    row
                });
            }
        }
    }
    if to + 1 < index.frames.len() as u32 {
        col = col.push(nav_row(
            format!("… {} later frames", index.frames.len() as u32 - to - 1),
            index.frames.len() as u32 - 1,
        ));
    }
    scrollable(col.padding(8)).width(Fill).height(Fill).into()
}
