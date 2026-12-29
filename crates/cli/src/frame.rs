//! `frame`: everything about one frame.

use clap::Args;
use streamlens_core::block_stats::MotionStats;
use streamlens_core::HeldPicture;

use crate::frames::{decode, frame_columns, frame_list, Frame};
use crate::output::{Cell, Failure, Field, Report, Table};
use crate::select::{parse_point, Point};
use crate::stream::{severity_name, Stream};

#[derive(Args)]
pub struct FrameArgs {
    /// File or URL (HTTP, HLS)
    file: String,
    /// Which frame
    #[arg(value_parser = parse_point)]
    frame: Point,
}

pub fn run(args: FrameArgs) -> Result<Report, Failure> {
    let stream = Stream::open(&args.file)?;
    let index = &stream.index;
    let number = args.frame.find(index)?;
    let mut frame = Frame::new(&stream, number);
    decode(&stream, vec![&mut frame]);
    let record = frame.record;
    let summary = &index.analysis[number as usize];

    // How it compares with the other frames of its type.
    let same = index.frames.iter();
    let same = same.filter(|f| f.frame_type == record.frame_type);
    let (count, bytes) = same.fold((0u64, 0u64), |(n, sum), f| {
        (n + 1, sum + f.size_bytes as u64)
    });
    let mean_size = bytes as f64 / count as f64;

    let used_by = index.frames.iter_from(number as usize + 1);
    let used_by: Vec<u32> = used_by
        .filter(|f| record.is_ref_of(f))
        .map(|f| f.decode_index)
        .collect();
    let held: Vec<u32> = summary
        .held
        .iter()
        .filter_map(|held| match held {
            HeldPicture::Decoded { decode_index, .. } => Some(*decode_index),
            HeldPicture::Missing { .. } => None,
        })
        .collect();
    let in_file = summary.nals.iter().filter(|nal| !nal.inserted);
    let nals = in_file.map(|nal| nal.name.to_string()).collect();
    let motion = frame.stats.as_ref().and_then(|s| s.motion);
    let blocks = frame.stats.as_ref().map(|s| s.coding_units as i64);

    let mut report = Report::new("frame");
    let columns = frame_columns();
    let (mut fast, mut slow): (Vec<Field>, Vec<Field>) = (Vec::new(), Vec::new());
    // The problems have their own table.
    for c in columns.iter().filter(|c| !c.name.starts_with("problem")) {
        let part = if c.decodes { &mut slow } else { &mut fast };
        part.push((c.name, c.unit, (c.value)(&frame)));
    }
    report.fields = fast;
    report.fields.extend([
        ("gop", "", Cell::Int(stream.gop(number))),
        ("type_mean_size", "bytes", Cell::Number(mean_size, 0)),
        ("used_by", "", frame_list(&used_by)),
        ("held", "", frame_list(&held)),
        ("nals", "", Cell::Names(nals)),
        ("blocks", "", Cell::int(blocks)),
    ]);
    report.fields.extend(slow);
    let mv = |value: fn(MotionStats) -> f64| Cell::number(motion.map(value), 2);
    report.fields.extend([
        ("mv_mean_x", "pixels", mv(|m| m.mean.0)),
        ("mv_mean_y", "pixels", mv(|m| m.mean.1)),
        ("mv_max_x", "pixels", mv(|m| m.max.0)),
        ("mv_max_y", "pixels", mv(|m| m.max.1)),
    ]);
    let problems = frame.problems();
    let problems = problems.iter().map(|(severity, message)| {
        vec![
            Cell::text(severity_name(*severity)),
            Cell::text(message.as_str()),
        ]
    });
    report.tables = vec![Table {
        name: "problems",
        columns: vec![("severity", ""), ("message", "")],
        rows: problems.collect(),
        remaining: 0,
    }];
    Ok(report)
}

/// What the names mean that `frames` does not explain.
pub const HELP: &str = "\
Values ('frames --help' explains the others):
  gop             number of its keyframe, as in key:3
  type_mean_size  mean size of the frames with the same type
  used_by         frames that have it in their reference lists
  held            reference pictures in the buffer of the decoder
  nals            its NAL units in the file
  blocks          number of coding units
  mv_mean, mv_max size of the motion vectors in each direction";
