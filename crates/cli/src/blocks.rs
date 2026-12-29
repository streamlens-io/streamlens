//! `blocks`: the blocks of one frame, as a list, as a map, or one of them.

use std::collections::BTreeMap;

use clap::{Args, ValueEnum};
use streamlens_core::{coefficients, DecodedFrame};
use streamlens_types::{
    Capture, Codec, CodingUnit, FrameAnalysis, PredMode, PredictionUnit, Rect, Sao, TransformUnit,
};

use crate::columns::{find, help as columns_help, table, Column};
use crate::output::{usage, Cell, Failure, Report, Table};
use crate::select::{parse_point, Point};
use crate::stream::Stream;

#[derive(Args)]
pub struct BlocksArgs {
    /// File or URL (HTTP, HLS)
    file: String,
    /// Which frame
    #[arg(value_parser = parse_point)]
    frame: Point,
    /// Everything about the block at this pixel
    #[arg(long, value_name = "X,Y", value_parser = parse_pixel, conflicts_with = "map")]
    at: Option<(u16, u16)>,
    /// With --at: the transform coefficients, too
    #[arg(long, requires = "at")]
    coefficients: bool,
    /// One value for each part of the picture
    #[arg(long)]
    map: Option<Map>,
    /// Pixels on each side of a part of the map. Without it, a row has 40
    /// parts or fewer
    #[arg(long, requires = "map", value_parser = clap::value_parser!(u32).range(4..=65536))]
    cell: Option<u32>,
    /// Column of the list to sort by, the highest value first
    #[arg(long, value_name = "COLUMN", conflicts_with_all = ["at", "map"])]
    sort: Option<String>,
    /// Sort the lowest value first
    #[arg(long, requires = "sort")]
    reverse: bool,
    /// Blocks in the list at most; 0 shows all
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Map {
    /// Mean QP
    Qp,
    /// Coded bits
    Bits,
    /// Prediction mode with the largest area
    Type,
}

fn parse_pixel(text: &str) -> Result<(u16, u16), String> {
    let pixel = text.split_once(',').and_then(|(x, y)| {
        let part = |s: &str| s.trim().parse().ok();
        Some((part(x)?, part(y)?))
    });
    pixel.ok_or_else(|| "use the column and the row of a pixel, such as 640,360".into())
}

fn mode_name(mode: PredMode) -> &'static str {
    match mode {
        PredMode::Intra => "intra",
        PredMode::Inter => "inter",
        PredMode::Skip => "skip",
        PredMode::Direct => "direct",
        PredMode::Pcm => "pcm",
    }
}

fn columns() -> Vec<Column<CodingUnit>> {
    let column = |name, unit, about, value| Column {
        name,
        unit,
        about,
        decodes: false,
        value,
    };
    vec![
        column("x", "pixels", "left edge", |cu: &CodingUnit| {
            Cell::Int(cu.rect.x.into())
        }),
        column("y", "pixels", "top edge", |cu| Cell::Int(cu.rect.y.into())),
        column("width", "pixels", "width in the picture", |cu| {
            Cell::Int(cu.rect.w.into())
        }),
        column("height", "pixels", "height in the picture", |cu| {
            Cell::Int(cu.rect.h.into())
        }),
        column("type", "", "intra, inter, skip, direct or pcm", |cu| {
            Cell::text(mode_name(cu.pred))
        }),
        column("qp", "", "luma QP", |cu| Cell::Int(cu.qp.into())),
        column("bits", "", "coded bits", |cu| {
            Cell::int(cu.bits.map(|b| b.total))
        }),
        column("pus", "", "number of prediction units", |cu| {
            Cell::Int(cu.pus.len.into())
        }),
        column("tus", "", "number of transform units", |cu| {
            Cell::Int(cu.tus.len.into())
        }),
    ]
}

const AT_HELP: &str = "\
Values of --at (the list explains the others):
  depth           how often the superblock was split to get the block
  superblock_*    the macroblock or the coding tree unit around it
  deblock_*       boundary strength of the edges at the pixel, 0 to 4
  sao_*           sample adaptive offset (H.265)
  intra_*         number of the intra prediction mode in the standard
  l0_*, l1_*      motion vector and reference picture of each list
  coded_*         coded block flag. H.264 has one for each 8x8 luma block and
                  one for the chroma of the macroblock
  coefficients    after dequantization, without the last rows and columns that
                  have only zeros";

pub fn help() -> String {
    format!(
        "A block is a macroblock (H.264) or a coding unit (H.265).\n\nColumns of the list:\n{}\n\n{AT_HELP}",
        columns_help(&columns()).trim_end()
    )
}

pub fn run(args: BlocksArgs) -> Result<Report, Failure> {
    let columns = columns();
    let sort = args.sort.as_deref().map(|name| find(&columns, name));
    let sort = sort.transpose()?;
    let stream = Stream::open(&args.file)?;
    let number = args.frame.find(&stream.index)?;
    let capture = Capture {
        loop_filter: args.at.is_some(),
        coefficients: args.coefficients,
        stages: false,
    };
    let picture = stream.picture(number, capture)?;
    let analysis = &*picture.analysis;

    let mut report = Report::new("blocks");
    report.fields = vec![("frame", "", Cell::Int(number.into()))];
    if let Some(pixel) = args.at {
        one_block(&mut report, &picture, pixel)?;
        if args.coefficients {
            let coefficients = coefficient_table(&picture, pixel);
            if coefficients.rows.is_empty() {
                report.summary = Some("no coefficients at this pixel".into());
            }
            report.tables.push(coefficients);
        }
    } else if let Some(map) = args.map {
        let size = analysis.width.div_ceil(40).next_multiple_of(16);
        draw_map(&mut report, analysis, map, args.cell.unwrap_or(size));
    } else {
        let mut rows = analysis.cus.clone();
        if let Some(column) = sort {
            column.sort(&mut rows, args.reverse);
        }
        let total = rows.len();
        if args.limit > 0 {
            rows.truncate(args.limit);
        }
        let columns: Vec<_> = columns.iter().collect();
        report.tables = vec![table(&columns, &rows, total)];
    }
    Ok(report)
}

/// The parts of a map that a block covers, as (row, column) with the area.
fn parts_of(rect: Rect, size: u32) -> impl Iterator<Item = ((u32, u32), u64)> {
    let span = move |start: u16, len: u16| {
        let (start, end) = (start as u32, start as u32 + len as u32);
        (start / size..end.div_ceil(size)).map(move |i| {
            let covered = end.min((i + 1) * size) - start.max(i * size);
            (i, covered as u64)
        })
    };
    span(rect.y, rect.h)
        .flat_map(move |(row, h)| span(rect.x, rect.w).map(move |(col, w)| ((row, col), w * h)))
}

fn draw_map(report: &mut Report, analysis: &FrameAnalysis, map: Map, size: u32) {
    #[derive(Default)]
    struct Part {
        area: u64,
        qp: i64,
        bits: Option<f64>,
        modes: [u64; 5],
    }
    let mut parts: BTreeMap<(u32, u32), Part> = BTreeMap::new();
    for cu in &analysis.cus {
        let block = cu.rect.w as f64 * cu.rect.h as f64;
        for (at, area) in parts_of(cu.rect, size) {
            let part = parts.entry(at).or_default();
            part.area += area;
            part.qp += cu.qp as i64 * area as i64;
            part.modes[cu.pred as usize] += area;
            if let Some(bits) = cu.bits {
                *part.bits.get_or_insert(0.0) += bits.total as f64 * area as f64 / block;
            }
        }
    }

    /// In the order of [`PredMode`].
    const LETTERS: [&str; 5] = ["I", "P", ".", "D", "M"];
    let value = |part: &Part| match map {
        Map::Qp => Cell::Number(part.qp as f64 / part.area as f64, 0),
        Map::Bits => Cell::number(part.bits, 0),
        Map::Type => {
            let largest = (0..5).rev().max_by_key(|&m| part.modes[m]);
            Cell::text(largest.map_or("", |m| LETTERS[m]))
        }
    };
    let rows = analysis.height.div_ceil(size);
    let columns = analysis.width.div_ceil(size);
    let values: Vec<Vec<Cell>> = (0..rows)
        .map(|row| {
            let value = |column| parts.get(&(row, column)).map_or(Cell::Unknown, value);
            (0..columns).map(value).collect()
        })
        .collect();
    let width = values.iter().flatten().map(|c| c.to_text().len()).max();
    let lines = (0..).zip(values).map(|(row, values)| {
        let y = Cell::Int(row * size as i64);
        vec![y, Cell::Line(values, width.unwrap_or(1))]
    });

    let (name, about) = match map {
        Map::Qp => ("qp", "mean QP, by area"),
        Map::Bits => ("bits", "coded bits"),
        Map::Type => ("type", "I intra, P inter, . skip, D direct, M PCM"),
    };
    report.fields.extend([
        ("map", "", Cell::text(name)),
        ("about", "", Cell::text(about)),
        ("cell", "pixels", Cell::Int(size.into())),
    ]);
    report.tables = vec![Table {
        name: "rows",
        columns: vec![("y", "pixels"), ("cells", "")],
        rows: lines.collect(),
        remaining: 0,
    }];
}

const PLACE: [(&str, &str); 4] = [
    ("x", "pixels"),
    ("y", "pixels"),
    ("width", "pixels"),
    ("height", "pixels"),
];

fn place(rect: Rect) -> [Cell; 4] {
    [rect.x, rect.y, rect.w, rect.h].map(|v| Cell::Int(v.into()))
}

fn one_block(
    report: &mut Report,
    picture: &DecodedFrame,
    (x, y): (u16, u16),
) -> Result<(), Failure> {
    let a = &*picture.analysis;
    if x as u32 >= a.width || y as u32 >= a.height {
        let size = format!("{}x{}", a.width, a.height);
        let message = format!("the pixel {x},{y} is outside of the picture ({size})");
        return Err(usage(message));
    }
    let block = a.superblock_at(x, y).zip(a.cu_at(x, y));
    let Some((superblock, cu)) = block else {
        let message = format!("no block at {x},{y}: the picture is damaged");
        return Err(Failure::Read(message));
    };

    let columns = columns();
    let fields = columns.iter().map(|c| (c.name, c.unit, (c.value)(cu)));
    report.fields.extend(fields);
    let edges = a.edge_strengths_at(x, y);
    let sao = a.sao_at(x, y).filter(|_| a.codec == Codec::H265);
    let sao = |plane: usize| sao.map_or(Cell::Unknown, |sao| Cell::Text(sao_text(&sao[plane])));
    let corner = superblock.rect;
    report.fields.extend([
        ("depth", "", Cell::Int(cu.depth.into())),
        ("superblock_x", "pixels", Cell::Int(corner.x.into())),
        ("superblock_y", "pixels", Cell::Int(corner.y.into())),
        (
            "superblock_size",
            "pixels",
            Cell::Int(a.superblock_size.into()),
        ),
        ("slice", "", Cell::Int(superblock.slice_index.into())),
        ("tile", "", Cell::Int(superblock.tile_index.into())),
        ("deblock_left", "", Cell::int(edges.map(|e| e.left))),
        ("deblock_top", "", Cell::int(edges.map(|e| e.top))),
        ("sao_y", "", sao(0)),
        ("sao_cb", "", sao(1)),
        ("sao_cr", "", sao(2)),
    ]);
    report.tables = vec![predictions(a.pus_of(cu)), transforms(a.tus_of(cu))];
    Ok(())
}

fn predictions(units: &[PredictionUnit]) -> Table {
    let mut columns = PLACE.to_vec();
    columns.extend([
        ("intra_luma", ""),
        ("intra_chroma", ""),
        ("l0_mv_x", "pixels"),
        ("l0_mv_y", "pixels"),
        ("l0_idx", ""),
        ("l0_poc", ""),
        ("l1_mv_x", "pixels"),
        ("l1_mv_y", "pixels"),
        ("l1_idx", ""),
        ("l1_poc", ""),
    ]);
    let row = |pu: &PredictionUnit| {
        let mut row = place(pu.rect).to_vec();
        row.extend([
            Cell::int(pu.intra.map(|i| i.luma_mode)),
            Cell::int(pu.intra.map(|i| i.chroma_mode)),
        ]);
        for list in 0..2 {
            // Vectors are in quarters of a pixel.
            let mv = pu.inter.and_then(|i| i.mv[list]);
            let idx = pu.inter.and_then(|i| i.ref_idx[list]);
            let poc = pu.inter.and_then(|i| i.ref_poc[list]);
            row.extend([
                Cell::number(mv.map(|mv| mv.x as f64 / 4.0), 2),
                Cell::number(mv.map(|mv| mv.y as f64 / 4.0), 2),
                Cell::int(mv.and(idx)),
                Cell::int(mv.and(poc)),
            ]);
        }
        row
    };
    Table {
        name: "predictions",
        columns,
        rows: units.iter().map(row).collect(),
        remaining: 0,
    }
}

fn transforms(units: &[TransformUnit]) -> Table {
    let mut columns = PLACE.to_vec();
    columns.extend([("coded_y", ""), ("coded_cb", ""), ("coded_cr", "")]);
    let flag = |value: Option<bool>| value.map_or(Cell::Unknown, Cell::Flag);
    let row = |tu: &TransformUnit| {
        let mut row = place(tu.rect).to_vec();
        row.extend([Cell::Flag(tu.cbf_luma), flag(tu.cbf_cb), flag(tu.cbf_cr)]);
        row
    };
    Table {
        name: "transforms",
        columns,
        rows: units.iter().map(row).collect(),
        remaining: 0,
    }
}

/// The rows of the transform blocks at the pixel, up to the last value that
/// is not 0.
fn coefficient_table(picture: &DecodedFrame, pixel: (u16, u16)) -> Table {
    let a = &*picture.analysis;
    let mut rows = Vec::new();
    for (plane, coded) in a.coefficients.iter().flatten().enumerate() {
        let format = picture.image.subsampling;
        let Some((x, y)) = coefficients::block_at(a, format, plane, pixel) else {
            continue;
        };
        let values = coefficients::table(coded, &x, &y);
        let longest = values.iter().flatten().map(|v| v.to_string().len()).max();
        for (v, values) in (0..).zip(values) {
            let values = values.into_iter().map(|c| Cell::Int(c.into())).collect();
            rows.push(vec![
                Cell::text(["y", "cb", "cr"][plane]),
                Cell::Int(x.len() as i64),
                Cell::Int(v),
                Cell::Line(values, longest.unwrap_or(1)),
            ]);
        }
    }
    Table {
        name: "coefficients",
        columns: vec![("plane", ""), ("size", ""), ("row", ""), ("values", "")],
        rows,
        remaining: 0,
    }
}

fn sao_text(sao: &Sao) -> String {
    let list = |offsets: &[i8; 4]| offsets.map(|o| format!("{o:+}")).join(" ");
    match sao {
        Sao::Off => "off".into(),
        Sao::Band { position, offsets } => format!("band {position}: {}", list(offsets)),
        Sao::Edge { class, offsets } => {
            let degrees = [0, 90, 135, 45][*class as usize & 3];
            format!("edge {degrees} degrees: {}", list(offsets))
        }
    }
}
