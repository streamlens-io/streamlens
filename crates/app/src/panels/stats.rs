//! Stats panel: distributions of the stream and of the current picture.

use iced::widget::{column, container, row, scrollable, text};
use iced::{Element, Fill};
use streamlens_core::{BlockStats, StreamIndex};
use streamlens_types::{FrameAnalysis, FrameType};

use super::pred_mode_color;
use crate::app::Message;
use crate::theme;

/// Category label color for statistics sections.
const CATEGORY: iced::Color = iced::Color::from_rgb(0.42, 0.66, 1.0);

fn category(name: &str) -> Element<'static, Message> {
    text(name.to_string()).size(12).color(CATEGORY).into()
}

/// One statistics row: indented name, value, optional proportional bar.
fn stat_row(
    indent: usize,
    name: &str,
    value: String,
    bar: Option<(f32, iced::Color)>,
) -> Element<'static, Message> {
    const BAR_MAX: f32 = 110.0;
    let mut r = row![
        text(format!("{}{name}", "    ".repeat(indent)))
            .size(12)
            .width(140),
        text(value).size(12).width(130),
    ]
    .spacing(6)
    .align_y(iced::Alignment::Center);
    if let Some((frac, color)) = bar {
        let w = (BAR_MAX * frac.clamp(0.0, 1.0)).max(1.0);
        r = r.push(
            container(row![])
                .width(w)
                .height(9)
                .style(move |_: &iced::Theme| container::Style {
                    background: Some(iced::Background::Color(color)),
                    ..Default::default()
                }),
        );
    }
    r.into()
}

/// Statistics: stream-level distributions plus current-frame block stats,
/// presented as name / value / proportional bar rows.
pub fn view<'a>(
    index: &'a StreamIndex,
    analysis: Option<&'a FrameAnalysis>,
) -> Element<'a, Message> {
    let mut col = column![text("Stream").size(14)].spacing(2);

    // Whole-stream aggregates come precomputed from the index pass —
    // rescanning every frame record per redraw doesn't scale to
    // six-figure streams.
    let counts = index.stats.type_counts;
    let sizes = index.stats.type_bytes;
    let (qp_min, qp_max) = index.qp_range;
    let total: u32 = counts.iter().sum::<u32>().max(1);
    let types = [FrameType::I, FrameType::P, FrameType::B];

    col = col.push(category("frames"));
    col = col.push(stat_row(1, "total", total.to_string(), None));
    for (k, name) in ["I", "P", "B"].iter().enumerate() {
        if counts[k] > 0 {
            let frac = counts[k] as f32 / total as f32;
            col = col.push(stat_row(
                1,
                name,
                format!("{} ({:.1}%)", counts[k], frac * 100.0),
                Some((frac, theme::frame_type_color(types[k]))),
            ));
        }
    }

    col = col.push(category("avg size"));
    let avgs: Vec<u64> = (0..3)
        .map(|k| {
            if counts[k] > 0 {
                sizes[k] / counts[k] as u64
            } else {
                0
            }
        })
        .collect();
    let max_avg = avgs.iter().copied().max().unwrap_or(1).max(1);
    for (k, name) in ["I", "P", "B"].iter().enumerate() {
        if counts[k] > 0 {
            col = col.push(stat_row(
                1,
                name,
                format!("{} B", avgs[k]),
                Some((
                    avgs[k] as f32 / max_avg as f32,
                    theme::frame_type_color(types[k]),
                )),
            ));
        }
    }

    col = col.push(category("stream"));
    if let Some((min, avg, max)) = index.stats.keyframe_distance {
        col = col.push(stat_row(
            1,
            "key distance",
            format!("{min} / {avg:.1} / {max}"),
            None,
        ));
    }
    let bitrate = index
        .info
        .duration_ns
        .filter(|&d| d > 0)
        .map(|d| (index.video_bytes * 8) as f64 / (d as f64 / 1e9));
    if let Some(bps) = bitrate {
        col = col.push(stat_row(
            1,
            "avg bitrate",
            format!("{:.0} kbit/s (measured)", bps / 1000.0),
            None,
        ));
    }
    col = col.push(stat_row(1, "slice QP", format!("{qp_min}..{qp_max}"), None));

    if let Some(s) = analysis.and_then(BlockStats::of) {
        col = col.push(text("").size(6));
        col = col.push(text("Picture (per-block)").size(14));
        col = col.push(category("prediction (by area)"));
        col = col.push(stat_row(
            1,
            "coding units",
            s.coding_units.to_string(),
            None,
        ));
        for share in s.modes.iter().filter(|m| m.count > 0) {
            col = col.push(stat_row(
                1,
                &format!("{:?}", share.mode),
                format!("{} ({:.1}%)", share.count, share.area * 100.0),
                Some((share.area as f32, pred_mode_color(share.mode))),
            ));
        }
        let (qp_min, qp_max) = s.qp_range;
        col = col.push(stat_row(1, "block QP", format!("{qp_min}..{qp_max}"), None));

        col = col.push(category("mv"));
        let count = s.motion.map_or(0, |m| m.count);
        col = col.push(stat_row(1, "count", count.to_string(), None));
        if let Some(m) = s.motion {
            let pixels = |(x, y): (f64, f64)| format!("{x:.2} / {y:.2} px");
            col = col.push(stat_row(1, "max |x| / |y|", pixels(m.max), None));
            col = col.push(stat_row(1, "avg |x| / |y|", pixels(m.mean), None));
            col = col.push(stat_row(1, "zero vectors", m.zero.to_string(), None));
        }
    }

    scrollable(col.padding(10)).width(Fill).height(Fill).into()
}
