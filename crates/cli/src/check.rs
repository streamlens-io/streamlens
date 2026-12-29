//! `check`: what is wrong with the stream.

use std::collections::BTreeSet;

use clap::Args;
use serde_json::json;
use streamlens_core::{Problems, Severity};

use crate::output::{Cell, Failure, Report, Table};
use crate::select::{parse_selection, Selection};
use crate::stream::{severity_name, Stream};

#[derive(Args)]
pub struct CheckArgs {
    /// File or URL (HTTP, HLS)
    file: String,
    /// Which frames; all of them without it
    #[arg(value_parser = parse_selection)]
    frames: Option<Selection>,
    /// Only the headers and the timestamps: do not decode the pictures
    #[arg(long)]
    fast: bool,
    /// Warnings give exit code 1, too
    #[arg(long)]
    strict: bool,
    /// Rows at most; 0 shows all
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

/// Frames named in a row. The count says how many there are.
const NAMED: usize = 8;

/// The report, and whether the stream has problems.
pub fn run(args: CheckArgs) -> Result<(Report, bool), Failure> {
    let stream = Stream::open(&args.file)?;
    let index = &stream.index;
    let frames = args.frames.unwrap_or(Selection::ALL).find(index)?;
    let selected: BTreeSet<u32> = frames.iter().copied().collect();

    let mut problems = Problems::default();
    let of_index = index.diagnostics.iter();
    for d in of_index.filter(|d| selected.contains(&d.decode_index)) {
        problems.add(d.severity, &d.message, d.decode_index);
    }
    let mut pictures = 0;
    if !args.fast {
        stream.decode(&frames, |frame, decoded| {
            if let Some((severity, message)) = decoded.problem {
                problems.add(severity, &message, frame);
            }
            pictures += decoded.stats.is_some() as usize;
        });
    }

    let groups = problems.sorted();
    let count = |severity| {
        let groups = groups.iter().filter(|(_, g)| g.severity == severity);
        groups.map(|(_, g)| g.count).sum::<u32>()
    };
    let [errors, warnings, infos] = [Severity::Error, Severity::Warning, Severity::Info].map(count);
    let has_times = frames.iter().any(|&i| stream.time(i).is_some());

    let mut report = Report::new("check");
    report.extra = vec![
        ("errors", json!(errors)),
        ("warnings", json!(warnings)),
        ("infos", json!(infos)),
        (
            "checked",
            json!({
                "frames": frames.len(),
                "headers": true,
                "timestamps": has_times,
                "pictures": (!args.fast).then_some(pictures),
            }),
        ),
    ];
    let limit = if args.limit == 0 {
        groups.len()
    } else {
        args.limit
    };
    let rows = groups.iter().take(limit).map(|(_, group)| {
        let first = group.frames.iter().next().copied();
        let named = group.frames.iter().take(NAMED).map(|&i| i.into());
        vec![
            Cell::text(severity_name(group.severity)),
            Cell::Int(group.count.into()),
            Cell::List(named.collect()),
            Cell::seconds(first.and_then(|f| stream.time(f))),
            Cell::text(&group.message),
        ]
    });
    let table = Table {
        name: "rows",
        columns: vec![
            ("severity", ""),
            ("count", ""),
            ("first_frames", ""),
            ("time", "s"),
            ("message", ""),
        ],
        rows: rows.collect(),
        remaining: groups.len().saturating_sub(limit),
    };
    let times = if has_times {
        "timestamps"
    } else {
        "no timestamps"
    };
    let decoded = match args.fast {
        true => "not the pictures (--fast)".into(),
        false => format!("{pictures} pictures"),
    };
    let some = |n: u32, name| format!("{n} {name}{}", if n == 1 { "" } else { "s" });
    let summary = format!(
        "{}, {} in {}. Checked: headers, {times}, {decoded}.",
        some(errors, "error"),
        some(warnings, "warning"),
        some(frames.len() as u32, "frame"),
    );
    report.summary = Some(match groups.is_empty() {
        true => summary,
        false => format!("\n{summary}"),
    });
    report.tables = vec![table];
    Ok((report, errors > 0 || (args.strict && warnings > 0)))
}
