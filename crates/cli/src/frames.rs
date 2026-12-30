//! `frames`: a list of frames, or of groups of frames.

use std::collections::{BTreeMap, BTreeSet};

use clap::{Args, ValueEnum};
use streamlens_core::{BlockStats, Severity};
use streamlens_types::{FrameRecord, FrameType};

use crate::columns::{block_columns, choose, find, help, table, Column, HasStats};
use crate::output::{limit, usage, Cell, Failure, Report};
use crate::select::{parse_selection, Selection};
use crate::stream::Stream;

#[derive(Args)]
pub struct FramesArgs {
    /// File or URL (HTTP, HLS)
    file: String,
    /// Which frames; all of them without it
    #[arg(value_parser = parse_selection)]
    frames: Option<Selection>,
    /// Columns, separated by commas (see the list below)
    #[arg(long, value_name = "COLUMNS")]
    show: Option<String>,
    /// Column to sort by, the highest value first
    #[arg(long, value_name = "COLUMN")]
    sort: Option<String>,
    /// Sort the lowest value first
    #[arg(long, requires = "sort")]
    reverse: bool,
    /// One row for each group of frames
    #[arg(long)]
    by: Option<By>,
    /// Only frames of these types
    #[arg(
        long = "type",
        value_name = "TYPES",
        value_delimiter = ',',
        ignore_case = true
    )]
    types: Vec<Type>,
    /// Rows at most; 0 shows all
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum By {
    /// From each keyframe to the next one
    Gop,
    /// Each second of the time that the frames are shown
    Second,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Type {
    I,
    P,
    B,
}

pub fn type_name(t: FrameType) -> &'static str {
    match t {
        FrameType::I => "I",
        FrameType::P => "P",
        FrameType::B => "B",
    }
}

/// One frame of the list.
pub struct Frame<'a> {
    stream: &'a Stream,
    pub record: &'a FrameRecord,
    /// The block statistics, once the frame is decoded.
    pub stats: Option<BlockStats>,
    /// Problem that the decoder found, once the frame is decoded.
    problem: Option<(Severity, String)>,
}

impl HasStats for Frame<'_> {
    fn stats(&self) -> Vec<&BlockStats> {
        self.stats.iter().collect()
    }
}

impl<'a> Frame<'a> {
    pub fn new(stream: &'a Stream, frame: u32) -> Self {
        Self {
            stream,
            record: &stream.index.frames[frame as usize],
            stats: None,
            problem: None,
        }
    }

    fn index(&self) -> u32 {
        self.record.decode_index
    }

    /// Errors and warnings of the index.
    fn serious_problems(&self) -> i64 {
        let problems = self.stream.problems(self.index()).iter();
        problems.filter(|p| p.0 > Severity::Info).count() as i64
    }

    /// Every problem, the worst one first.
    pub fn problems(&self) -> Vec<&(Severity, String)> {
        let from_index = self.stream.problems(self.index()).iter();
        let mut problems: Vec<_> = from_index.chain(&self.problem).collect();
        problems.sort_by_key(|p| std::cmp::Reverse(p.0));
        problems
    }
}

const PROBLEMS: &str = "errors and warnings in the headers and the timestamps";

const FRAME_ALWAYS: &[&str] = &["frame", "type"];
const FRAME_DEFAULT: &str = "disp,key,time,step,size,slice_qp,problem";

pub fn frame_columns<'a>() -> Vec<Column<Frame<'a>>> {
    let column = Column::new;
    let mut columns = vec![
        column("frame", "", "number in decode order", |f: &Frame<'a>| {
            Cell::Int(f.index().into())
        }),
        column("type", "", "I, P or B", |f| {
            Cell::text(type_name(f.record.frame_type))
        }),
        column("disp", "", "number in display order", |f| {
            Cell::Int(f.record.display_index.into())
        }),
        column("key", "", "a decode can start here", |f| {
            Cell::Flag(f.record.is_keyframe)
        }),
        column("time", "s", "when it is shown, from the start", |f| {
            Cell::seconds(f.stream.time(f.index()))
        }),
        column(
            "step",
            "ms",
            "time since the picture shown before it",
            |f| {
                let step = f.stream.step(f.index());
                Cell::number(step.map(|ns| ns as f64 / 1e6), 1)
            },
        ),
        column("pts", "s", "presentation timestamp", |f| {
            Cell::seconds(f.record.pts)
        }),
        column("dts", "s", "decoding timestamp", |f| {
            Cell::seconds(f.record.dts)
        }),
        column("trimmed", "", "the container says not to show it", |f| {
            Cell::Flag(f.record.is_trimmed)
        }),
        column("duration", "s", "as the container has it", |f| {
            Cell::seconds(f.record.duration)
        }),
        column("size", "bytes", "size in the file", |f| {
            Cell::Int(f.record.size_bytes.into())
        }),
        column("offset", "bytes", "position in the file", |f| {
            Cell::Int(f.record.file_offset as i64)
        }),
        column("poc", "", "picture order count", |f| {
            Cell::Int(f.record.poc.into())
        }),
        column("layer", "", "temporal layer", |f| {
            Cell::Int(f.record.temporal_id.into())
        }),
        column("slices", "", "number of slices", |f| {
            Cell::Int(f.record.slice_count.into())
        }),
        column("slice_qp", "", "QP in the header of the first slice", |f| {
            Cell::Int(f.record.slice_qp.into())
        }),
        column("refs_l0", "", "frames in reference list 0", |f| {
            frame_list(&f.record.ref_frames[0])
        }),
        column("refs_l1", "", "frames in reference list 1", |f| {
            frame_list(&f.record.ref_frames[1])
        }),
        column("problems", "", PROBLEMS, |f| {
            Cell::Int(f.serious_problems())
        }),
        column(
            "problem",
            "",
            "the worst problem in the headers or the timestamps",
            |f| {
                let problems = f.stream.problems(f.index());
                Cell::text(problems.first().map_or("", |p| &p.1))
            },
        ),
        column("damaged", "", "the decoder found an error", |f| {
            let severity = f.problem.as_ref().map(|p| p.0);
            Cell::Flag(severity == Some(Severity::Error))
        })
        .decoded(),
    ];
    columns.extend(block_columns());
    columns
}

pub fn frame_list(frames: &[u32]) -> Cell {
    Cell::List(frames.iter().map(|&i| i.into()).collect())
}

/// Frames that belong together, in decode order.
struct Group<'a> {
    /// Number of its GOP, as in `key:3`, or its second.
    number: i64,
    frames: Vec<Frame<'a>>,
    /// First time and end, in ns from the start.
    span: Option<(i64, i64)>,
}

impl HasStats for Group<'_> {
    fn stats(&self) -> Vec<&BlockStats> {
        self.frames.iter().flat_map(|f| &f.stats).collect()
    }
}

impl Group<'_> {
    fn size(&self) -> i64 {
        self.frames.iter().map(|f| f.record.size_bytes as i64).sum()
    }

    fn count(&self, frame_type: FrameType) -> Cell {
        let frames = self.frames.iter();
        let count = frames.filter(|f| f.record.frame_type == frame_type).count();
        Cell::Int(count as i64)
    }

    fn duration(&self) -> Option<i64> {
        self.span.map(|(start, end)| end - start).filter(|&d| d > 0)
    }
}

const GROUP_DEFAULT: &str = "frames,time,duration,size,bitrate,i,p,b,slice_qp,problems";

fn group_columns<'a>(by: By) -> Vec<Column<Group<'a>>> {
    let column = Column::new;
    let number = |g: &Group<'a>| Cell::Int(g.number);
    let mut columns = vec![
        match by {
            By::Gop => column("gop", "", "number of its keyframe, as in key:3", number),
            By::Second => column("second", "", "second of the stream, from 0", number),
        },
        column("first", "", "its first frame in decode order", |g| {
            Cell::int(g.frames.first().map(|f| f.index()))
        }),
        column("last", "", "its last frame in decode order", |g| {
            Cell::int(g.frames.last().map(|f| f.index()))
        }),
        column("frames", "", "number of frames", |g| {
            Cell::Int(g.frames.len() as i64)
        }),
        column("time", "s", "when it starts", |g| {
            Cell::seconds(g.span.map(|s| s.0))
        }),
        column("duration", "s", "time until the next one starts", |g| {
            Cell::seconds(g.duration())
        }),
        column("size", "bytes", "size of all its frames", |g| {
            Cell::Int(g.size())
        }),
        column("max_size", "bytes", "size of its largest frame", |g| {
            Cell::int(g.frames.iter().map(|f| f.record.size_bytes).max())
        }),
        column("bitrate", "kbit/s", "size per time", |g| {
            // bits / ns * 1e6 = kbit/s
            let shown = g.frames.iter().filter(|f| !f.record.is_trimmed);
            let size: u64 = shown.map(|f| f.record.size_bytes as u64).sum();
            let rate = |d| (size * 8) as f64 / d as f64 * 1e6;
            Cell::number(g.duration().map(rate), 0)
        }),
        column("i", "", "number of I frames", |g| g.count(FrameType::I)),
        column("p", "", "number of P frames", |g| g.count(FrameType::P)),
        column("b", "", "number of B frames", |g| g.count(FrameType::B)),
        column("slice_qp", "", "mean of the QP in the slice headers", |g| {
            let sum: f64 = g.frames.iter().map(|f| f.record.slice_qp as f64).sum();
            Cell::Number(sum / g.frames.len() as f64, 1)
        }),
        column("problems", "", PROBLEMS, |g| {
            Cell::Int(g.frames.iter().map(Frame::serious_problems).sum())
        }),
        column(
            "damaged",
            "",
            "number of frames with an error in the decoder",
            |g| {
                let problems = g.frames.iter().filter_map(|f| f.problem.as_ref());
                let damaged = problems.filter(|p| p.0 == Severity::Error);
                Cell::Int(damaged.count() as i64)
            },
        )
        .decoded(),
    ];
    columns.extend(block_columns());
    columns
}

/// The part of `--help` that lists the columns.
pub fn columns_help() -> String {
    format!(
        "Columns ([decodes]: slow, the frames are decoded):\n{}\n\
         Columns with --by:\n{}\n{}",
        help(&frame_columns()),
        help(&group_columns(By::Gop)),
        crate::select::HELP,
    )
}

pub fn run(args: FramesArgs) -> Result<Report, Failure> {
    // Wrong names must not cost the time to read the file.
    match args.by {
        None => {
            let columns = frame_columns();
            let show = args.show.as_deref().unwrap_or(FRAME_DEFAULT);
            let list = List::new(&args, &columns, FRAME_ALWAYS, show)?;
            let stream = Stream::open(&args.file)?;
            let rows = args.selection().find(&stream.index)?;
            let rows = rows.iter().map(|&i| Frame::new(&stream, i));
            let rows = rows.filter(|f| args.wants(f.record.frame_type));
            Ok(list.report(&stream, rows.collect(), std::slice::from_mut))
        }
        Some(by) => {
            let columns = group_columns(by);
            let show = args.show.as_deref().unwrap_or(GROUP_DEFAULT);
            let list = List::new(&args, &columns, &[columns[0].name, "first"], show)?;
            let stream = Stream::open(&args.file)?;
            let rows = groups(&args, by, &stream)?;
            Ok(list.report(&stream, rows, |g| &mut g.frames))
        }
    }
}

impl FramesArgs {
    fn selection(&self) -> Selection {
        self.frames.unwrap_or(Selection::ALL)
    }

    fn wants(&self, frame_type: FrameType) -> bool {
        let frame_type = match frame_type {
            FrameType::I => Type::I,
            FrameType::P => Type::P,
            FrameType::B => Type::B,
        };
        self.types.is_empty() || self.types.contains(&frame_type)
    }
}

/// The groups that have a selected frame. They are complete, because a part
/// of a group has no bitrate.
fn groups<'a>(args: &FramesArgs, by: By, stream: &'a Stream) -> Result<Vec<Group<'a>>, Failure> {
    const SECOND: i64 = 1_000_000_000;
    let count = stream.index.frames.len() as u32;
    // A trimmed frame is in no second.
    let numbers: Vec<Option<i64>> = match by {
        By::Gop => {
            let frames = stream.index.frames.iter();
            let count = |n: &mut i64, f: &FrameRecord| {
                *n += f.is_keyframe as i64;
                Some(Some(*n))
            };
            frames.scan(0, count).collect()
        }
        By::Second => {
            if stream.index.shown().any(|f| f.pts.is_none()) {
                return Err(usage(
                    "the stream has frames without a timestamp: use --by gop",
                ));
            }
            let second = |i| Some(stream.time(i)?.div_euclid(SECOND));
            (0..count).map(second).collect()
        }
    };
    let mut starts: BTreeMap<i64, i64> = BTreeMap::new();
    for (i, number) in (0..).zip(&numbers) {
        if let Some((number, time)) = number.zip(stream.time(i)) {
            let start = starts.entry(number).or_insert(time);
            *start = (*start).min(time);
        }
    }
    let span = |number: i64| match by {
        By::Gop => {
            let next = starts.range(number + 1..).next();
            let end = next.map(|(_, start)| *start).or_else(|| stream.end());
            starts.get(&number).copied().zip(end)
        }
        By::Second => {
            let end = stream.end()?.min((number + 1) * SECOND);
            Some((number * SECOND, end))
        }
    };

    let selected = args.selection().find(&stream.index)?;
    let selected = selected.iter().filter_map(|&i| numbers[i as usize]);
    let selected: BTreeSet<i64> = selected.collect();
    let mut groups: BTreeMap<i64, Group> = BTreeMap::new();
    for (i, number) in (0..).zip(numbers) {
        let Some(number) = number else { continue };
        let frame = Frame::new(stream, i);
        if selected.contains(&number) && args.wants(frame.record.frame_type) {
            let group = groups.entry(number).or_insert_with(|| Group {
                number,
                frames: Vec::new(),
                span: span(number),
            });
            group.frames.push(frame);
        }
    }
    Ok(groups.into_values().collect())
}

/// How to show rows of frames or of groups.
struct List<'a, R> {
    columns: Vec<&'a Column<R>>,
    sort: Option<&'a Column<R>>,
    is_reversed: bool,
    limit: usize,
}

impl<'a, R> List<'a, R> {
    fn new(
        args: &FramesArgs,
        columns: &'a [Column<R>],
        always: &[&str],
        show: &str,
    ) -> Result<Self, Failure> {
        let sort = args.sort.as_deref().map(|name| find(columns, name));
        Ok(Self {
            columns: choose(columns, always, show)?,
            sort: sort.transpose()?,
            is_reversed: args.reverse,
            limit: args.limit,
        })
    }

    /// Decodes as few frames as possible: only the rows that it shows, unless
    /// the order depends on the pictures.
    fn report<'s>(
        &self,
        stream: &'s Stream,
        mut rows: Vec<R>,
        frames: fn(&mut R) -> &mut [Frame<'s>],
    ) -> Report {
        let sort_decodes = self.sort.is_some_and(|c| c.decodes);
        if sort_decodes {
            decode(stream, rows.iter_mut().flat_map(frames).collect());
        }
        if let Some(column) = self.sort {
            column.sort(&mut rows, self.is_reversed);
        }
        let remaining = limit(&mut rows, self.limit);
        if !sort_decodes && self.columns.iter().any(|c| c.decodes) {
            decode(stream, rows.iter_mut().flat_map(frames).collect());
        }

        let mut report = Report::new("frames");
        report.tables = vec![table(&self.columns, &rows, remaining)];
        report
    }
}

pub fn decode<'s>(stream: &'s Stream, mut frames: Vec<&mut Frame<'s>>) {
    frames.sort_by_key(|f| f.index());
    let numbers: Vec<u32> = frames.iter().map(|f| f.index()).collect();
    let mut frames = frames.into_iter();
    stream.decode(&numbers, |_, decoded| {
        let frame = frames.next().expect("one result per frame");
        frame.stats = decoded.stats;
        frame.problem = decoded.problem;
    });
}
