//! `headers`: the syntax of the headers of one frame, field by field.

use clap::Args;
use streamlens_core::{FieldNode, FieldValue};

use crate::output::{usage, Cell, Failure, Report, Table};
use crate::select::{parse_point, Point};
use crate::stream::Stream;

#[derive(Args)]
pub struct HeadersArgs {
    /// File or URL (HTTP, HLS)
    file: String,
    /// Which frame. key:1 has the parameter sets
    #[arg(value_parser = parse_point)]
    frame: Point,
    /// Only NAL units with this in their name, such as VPS, SPS, PPS, SEI,
    /// IDR or slice. The list without --nal has the names of the frame
    #[arg(long, value_name = "NAME")]
    nal: Option<String>,
    /// Only fields with this in their name, such as qp or poc
    #[arg(long, value_name = "NAME")]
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

    let (mut nals, mut fields) = (Vec::new(), Vec::new());
    for (n, nal) in au.nals.iter().enumerate() {
        if !contains(nal.name, &args.nal) {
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
        let names: Vec<_> = au.nals.iter().map(|nal| nal.name).collect();
        let names = names.join(", ");
        return Err(usage(format!(
            "frame {number} has no NAL unit \"{name}\". It has: {names}"
        )));
    }

    let total = fields.len();
    if args.limit > 0 {
        fields.truncate(args.limit);
    }
    let mut report = Report::new("headers");
    report.fields = vec![("frame", "", Cell::Int(number.into()))];
    report.tables = vec![
        Table {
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
        },
        Table {
            name: "rows",
            columns: vec![
                ("nal", ""),
                ("bit", ""),
                ("bits", ""),
                ("field", ""),
                ("value", ""),
            ],
            remaining: total - fields.len(),
            rows: fields,
        },
    ];
    Ok(report)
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
field is the path of names in the specification. bit is its position in the
NAL unit without the emulation prevention bytes; a field with 0 bits is
calculated. in_file says no for a parameter set that comes from the header of
the container or from an earlier frame.";
