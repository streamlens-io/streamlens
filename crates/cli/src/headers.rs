//! `headers`: the syntax of the headers of one frame, field by field.

use clap::Args;
use streamlens_core::{FieldNode, FieldValue};

use crate::output::{limit, usage, Cell, Failure, Report, Table};
use crate::select::{parse_point, Point};
use crate::stream::Stream;

#[derive(Args)]
pub struct HeadersArgs {
    /// File or URL (HTTP, HLS)
    file: String,
    /// Which frame. key:1 has the parameter sets
    #[arg(value_parser = parse_point)]
    frame: Point,
    /// Only NAL units with this in their name. Without a name: list them
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "")]
    nal: Option<String>,
    /// Only fields with this in their name. Without a name: list them
    #[arg(long, value_name = "NAME", num_args = 0..=1, default_missing_value = "")]
    field: Option<String>,
    /// Fields at most; 0 shows all
    #[arg(long, default_value_t = 200)]
    limit: usize,
}

pub fn run(args: HeadersArgs) -> Result<Report, Failure> {
    let mut stream = Stream::open(&args.file)?;
    let number = args.frame.find(&stream.index)?;
    let au = stream.headers(number)?;
    let contains = |name: &str, part: &Option<String>| match part {
        Some(part) => name.to_lowercase().contains(&part.to_lowercase()),
        None => true,
    };

    // H.265 names the slices after their picture, such as TRAIL_R.
    let wants_slices = (args.nal.as_ref()).is_some_and(|n| n.eq_ignore_ascii_case("slice"));

    let (mut nals, mut fields) = (Vec::new(), Vec::new());
    // Names of the fields, with their NAL unit, each one once.
    let mut names: Vec<(&str, String)> = Vec::new();
    for (n, nal) in au.nals.iter().enumerate() {
        let is_wanted = contains(nal.name, &args.nal) || (wants_slices && nal.is_vcl);
        if !is_wanted {
            continue;
        }
        nals.push(vec![
            Cell::Int(n as i64),
            Cell::text(nal.name),
            Cell::Int((nal.size - nal.prefix) as i64),
            Cell::Flag(!nal.inserted),
            Cell::text(nal.error.as_deref().unwrap_or("")),
        ]);
        let mut add = |path: &str, node: &FieldNode| {
            let name = node.name.split('[').next().unwrap_or_default();
            if !names
                .iter()
                .any(|n| (n.0, n.1.as_str()) == (nal.name, name))
            {
                names.push((nal.name, name.into()));
            }
            if contains(path, &args.field) {
                fields.push(vec![
                    Cell::Int(n as i64),
                    Cell::Int(node.bit_offset.into()),
                    Cell::Int(node.bit_len().into()),
                    Cell::text(path),
                    value(&node.value),
                ]);
            }
        };
        for node in &nal.tree.roots {
            walk("", node, &mut add);
        }
    }
    if let (true, Some(name)) = (nals.is_empty(), &args.nal) {
        let mut names: Vec<_> = au.nals.iter().map(|nal| nal.name).collect();
        names.dedup();
        let names = names.join(", ");
        let keyframe = match stream.gop(number) {
            0 => String::new(),
            gop => format!(". The keyframe before it is key:{gop}"),
        };
        return Err(usage(format!(
            "frame {number} has no NAL unit \"{name}\". It has: {names}{keyframe}"
        )));
    }

    let is_list = |name: &Option<String>| name.as_deref() == Some("");
    let mut report = Report::new("headers");
    report.fields = vec![("frame", "", Cell::Int(number.into()))];
    let nals = Table {
        name: "nals",
        columns: vec![
            ("nal", ""),
            ("name", ""),
            ("size", "bytes"),
            ("in_file", ""),
            ("error", ""),
        ],
        rows: nals,
        remaining: 0,
    };
    if is_list(&args.field) {
        let row = |(nal, field)| vec![Cell::text(nal), Cell::text(field)];
        report.tables = vec![Table {
            name: "rows",
            columns: vec![("name", ""), ("field", "")],
            rows: names.into_iter().map(row).collect(),
            remaining: 0,
        }];
        return Ok(report);
    }
    if is_list(&args.nal) && args.field.is_none() {
        report.tables = vec![nals];
        return Ok(report);
    }
    if let (true, Some(name)) = (fields.is_empty(), &args.field) {
        let similar = match similar(name, &names).join(", ") {
            similar if similar.is_empty() => String::new(),
            similar => format!(" Similar ones: {similar}."),
        };
        return Err(usage(format!(
            "no field has \"{name}\" in its name.{similar} --field without a name lists all"
        )));
    }

    let remaining = limit(&mut fields, args.limit);
    report.tables = vec![
        nals,
        Table {
            name: "rows",
            columns: vec![
                ("nal", ""),
                ("bit", ""),
                ("bits", ""),
                ("field", ""),
                ("value", ""),
            ],
            remaining,
            rows: fields,
        },
    ];
    Ok(report)
}

/// The names that `asked` can be a mistake for, the best one first.
fn similar<'a>(asked: &str, names: &'a [(&str, String)]) -> Vec<&'a str> {
    let asked = asked.to_lowercase();
    let score = |name: &str| {
        let parts = name.split('_').chain([name]);
        let scores = parts.map(|part| strsim::jaro_winkler(part, &asked));
        scores.fold(0.0, f64::max)
    };
    let scored = names.iter().map(|(_, name)| (score(name), name.as_str()));
    let mut scored: Vec<_> = scored.filter(|(score, _)| *score > 0.85).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
    scored.dedup();
    scored.into_iter().take(5).map(|(_, name)| name).collect()
}

/// Calls `each` for every field below `node` with the names on the way to it.
fn walk(above: &str, node: &FieldNode, each: &mut impl FnMut(&str, &FieldNode)) {
    let path = match above {
        "" => node.name.clone(),
        above => format!("{above}.{}", node.name),
    };
    let is_group = matches!(&node.value, FieldValue::Derived(text) if text.is_empty());
    if !is_group {
        each(&path, node);
    }
    for child in &node.children {
        walk(&path, child, each);
    }
}

fn value(value: &FieldValue) -> Cell {
    match value {
        FieldValue::Uint(v) => i64::try_from(*v).map_or(Cell::text(v.to_string()), Cell::Int),
        FieldValue::Int(v) => Cell::Int(*v),
        // As in the specification.
        FieldValue::Flag(v) => Cell::Int(*v as i64),
        FieldValue::Derived(v) => Cell::text(v),
        FieldValue::Bytes(v) => Cell::Bytes(v.clone()),
    }
}

pub const HELP: &str = "\
Names for --nal (a part of the name is enough):
  VPS       layers (H.265)
  SPS       size, profile, level, bit depth, color, frame rate
  PPS       entropy coding, first QP, tiles
  SEI       timecode, HDR, user data and more
  slice     type, QP and references of each slice

Names for --field, for example:
  width, height, profile, level, bit_depth, time_scale, qp,
  slice_type, order_cnt, num_ref, deblocking

field is the path of names in the specification. bit is its position in the
NAL unit without the emulation prevention bytes; a field with 0 bits is
calculated. in_file says no for a parameter set that comes from the header of
the container or from an earlier frame.";
