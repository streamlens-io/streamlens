//! Info panel: properties of the stream and of the current picture.

use iced::widget::{column, container, row, text};
use iced::{Element, Fill};
use streamlens_core::StreamIndex;

use crate::app::{frame_type_name, Message};
use crate::theme;

/// The stream, and the picture `current` of it.
pub fn view(index: &StreamIndex, current: u32) -> Element<'_, Message> {
    let info = &index.info;
    let f = &index.frames[current as usize];

    let col = column![
        theme::section("Stream"),
        theme::kv("Codec", format!("{:?}", info.codec)),
        theme::kv(
            "Profile",
            if info.profile.is_empty() {
                "—".into()
            } else {
                format!("{} @ L{}", info.profile, info.level)
            }
        ),
        theme::kv("Resolution", format!("{}×{}", info.width, info.height)),
        theme::kv(
            "Bit depth",
            if info.bit_depth == 0 {
                "—".into()
            } else {
                format!("{} ({})", info.bit_depth, info.chroma_format)
            }
        ),
        theme::kv(
            "Frame rate",
            info.frame_rate
                .map(|(n, d)| format!("{:.3} fps", n as f64 / d as f64))
                .unwrap_or_else(|| "—".into()),
        ),
        theme::kv("Frames", index.frames.len().to_string()),
        text("").size(6),
        row![
            theme::section("Frame"),
            theme::badge(
                frame_type_name(f.frame_type).into(),
                theme::frame_type_color(f.frame_type)
            )
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center),
        theme::kv("Decode #", f.decode_index.to_string()),
        theme::kv("Display #", f.display_index.to_string()),
        theme::kv("POC", f.poc.to_string()),
        theme::kv("Slice QP", f.slice_qp.to_string()),
        theme::kv("Slices", f.slice_count.to_string()),
        theme::kv("Size", format!("{} B", f.size_bytes)),
        theme::kv("Offset", format!("{:#x}", f.file_offset)),
        theme::kv(
            "PTS",
            f.pts
                .map(|t| format!("{:.3} s", t as f64 / 1e9))
                .unwrap_or_else(|| "—".into()),
        ),
        theme::kv("L0 refs", format_refs(&f.ref_frames[0])),
        theme::kv("L1 refs", format_refs(&f.ref_frames[1])),
    ]
    .spacing(4);

    container(iced::widget::scrollable(col.padding(12)))
        .width(Fill)
        .height(Fill)
        .into()
}

fn format_refs(refs: &[u32]) -> String {
    if refs.is_empty() {
        "—".into()
    } else {
        refs.iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}
