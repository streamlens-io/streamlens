//! `info`: what the stream is.

use clap::Args;
use streamlens_core::Severity;
use streamlens_types::Codec;

use crate::output::{Cell, Failure, Report};
use crate::stream::Stream;

#[derive(Args)]
pub struct InfoArgs {
    /// File or URL (HTTP, HLS)
    file: String,
}

pub fn run(args: InfoArgs) -> Result<Report, Failure> {
    let stream = Stream::open(&args.file)?;
    let index = &stream.index;
    let info = &index.info;
    let count = index.frames.len();
    let seconds = info.duration_ns.filter(|&d| d > 0).map(|d| d as f64 / 1e9);
    let known = |n: u32| Cell::int((n > 0).then_some(n));
    let shown = index.shown().count();
    let shown_bytes: f64 = index.shown().map(|f| f.size_bytes as f64).sum();
    let start = index.shown().filter_map(|f| f.pts).min();
    let [i, p, b] = index.stats.type_counts;
    let distance = index.stats.keyframe_distance;
    let problems = |severity| {
        let all = index.diagnostics.iter();
        Cell::Int(all.filter(|d| d.severity == severity).count() as i64)
    };

    let mut report = Report::new("info");
    report.fields = vec![
        ("file", "", Cell::text(args.file)),
        ("container", "", Cell::text(&info.container)),
        (
            "codec",
            "",
            Cell::text(match info.codec {
                Codec::H264 => "H.264",
                Codec::H265 => "H.265",
            }),
        ),
        ("profile", "", Cell::text(&info.profile)),
        ("level", "", Cell::text(&info.level)),
        ("tier", "", Cell::text(info.tier.as_deref().unwrap_or(""))),
        ("width", "pixels", known(info.width)),
        ("height", "pixels", known(info.height)),
        ("bit_depth", "", known(info.bit_depth.into())),
        ("chroma", "", Cell::text(&info.chroma_format)),
        ("duration", "s", Cell::seconds(info.duration_ns)),
        ("start", "s", Cell::seconds(start)),
        ("frames", "", Cell::Int(count as i64)),
        ("trimmed_frames", "", Cell::Int((count - shown) as i64)),
        // What the SPS says, and what the timestamps say.
        (
            "sps_frame_rate",
            "fps",
            Cell::number(info.frame_rate.map(|(n, d)| n as f64 / d as f64), 3),
        ),
        (
            "real_frame_rate",
            "fps",
            Cell::number(seconds.map(|s| shown as f64 / s), 3),
        ),
        ("size", "bytes", Cell::Int(index.video_bytes as i64)),
        (
            "bitrate",
            "kbit/s",
            Cell::number(seconds.map(|s| shown_bytes * 8.0 / s / 1e3), 0),
        ),
        ("i_frames", "", Cell::Int(i.into())),
        ("p_frames", "", Cell::Int(p.into())),
        ("b_frames", "", Cell::Int(b.into())),
        (
            "keyframes",
            "",
            Cell::Int(index.frames.iter().filter(|f| f.is_keyframe).count() as i64),
        ),
        (
            "keyframe_distance",
            "frames",
            distance.map_or(Cell::Unknown, |(min, _, max)| {
                Cell::Range(min.into(), max.into())
            }),
        ),
        (
            "slice_qp",
            "",
            Cell::Range(index.qp_range.0.into(), index.qp_range.1.into()),
        ),
        ("errors", "", problems(Severity::Error)),
        ("warnings", "", problems(Severity::Warning)),
    ];
    let note = "errors and warnings are from the headers and the timestamps. `check` decodes the pictures, too.";
    report.extra = vec![("note", note.into())];
    report.summary = Some(format!("\n{note}"));
    Ok(report)
}
