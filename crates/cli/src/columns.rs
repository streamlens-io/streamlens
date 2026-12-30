//! Columns that a command can show. `--show`, `--sort`, the text, the JSON
//! output and the help all come from these lists.

use streamlens_core::BlockStats;
use streamlens_types::PredMode;

use crate::output::{sort_key, usage, Cell, Failure, Table};

pub struct Column<R> {
    pub name: &'static str,
    /// May be empty.
    pub unit: &'static str,
    pub about: &'static str,
    /// The value needs the decoder, which is slow.
    pub decodes: bool,
    pub value: fn(&R) -> Cell,
}

impl<R> Column<R> {
    pub fn new(
        name: &'static str,
        unit: &'static str,
        about: &'static str,
        value: fn(&R) -> Cell,
    ) -> Self {
        Self {
            name,
            unit,
            about,
            decodes: false,
            value,
        }
    }

    pub fn decoded(self) -> Self {
        Self {
            decodes: true,
            ..self
        }
    }

    /// Unknown values are last in both directions.
    pub fn sort(&self, rows: &mut [R], is_reversed: bool) {
        rows.sort_by_cached_key(|row| sort_key(&(self.value)(row), is_reversed));
    }
}

/// The main table of a command.
pub fn table<R>(columns: &[&Column<R>], rows: &[R], remaining: usize) -> Table {
    let cells = |row: &R| columns.iter().map(|c| (c.value)(row)).collect();
    Table {
        name: "rows",
        columns: columns.iter().map(|c| (c.name, c.unit)).collect(),
        rows: rows.iter().map(cells).collect(),
        remaining,
    }
}

/// A row that has block statistics when its frames were decoded.
pub trait HasStats {
    fn stats(&self) -> Vec<&BlockStats>;

    /// The mean over the pictures.
    fn mean(&self, value: impl Fn(&BlockStats) -> f64) -> Option<f64> {
        let stats = self.stats();
        let sum: f64 = stats.iter().map(|s| value(s)).sum();
        (!stats.is_empty()).then_some(sum / stats.len() as f64)
    }

    fn percent(&self, mode: PredMode) -> Cell {
        Cell::number(self.mean(|s| s.area(mode) * 100.0), 1)
    }
}

/// The columns that need the decoder; frames and groups of frames share them.
pub fn block_columns<R: HasStats>() -> Vec<Column<R>> {
    let column = |name, unit, about, value| Column::new(name, unit, about, value).decoded();
    vec![
        column(
            "qp_mean",
            "",
            "mean QP of the blocks, by their area",
            |r: &R| Cell::number(r.mean(|s| s.qp_mean), 1),
        ),
        column("qp_range", "", "lowest and highest QP of a block", |r| {
            let low = r.stats().iter().map(|s| s.qp_range.0).min();
            let high = r.stats().iter().map(|s| s.qp_range.1).max();
            let range = low.zip(high);
            range.map_or(Cell::Unknown, |(l, h)| Cell::Range(l.into(), h.into()))
        }),
        column("intra", "%", "area of the intra blocks", |r| {
            r.percent(PredMode::Intra)
        }),
        column("inter", "%", "area of the inter blocks", |r| {
            r.percent(PredMode::Inter)
        }),
        column("skip", "%", "area of the skipped blocks", |r| {
            r.percent(PredMode::Skip)
        }),
        column("direct", "%", "area of the direct blocks (H.264)", |r| {
            r.percent(PredMode::Direct)
        }),
        column("pcm", "%", "area of the PCM blocks", |r| {
            r.percent(PredMode::Pcm)
        }),
    ]
}

/// The columns `always`, then those in the comma-separated list `show`.
pub fn choose<'a, R>(
    columns: &'a [Column<R>],
    always: &[&str],
    show: &str,
) -> Result<Vec<&'a Column<R>>, Failure> {
    let mut chosen: Vec<&Column<R>> = Vec::new();
    for name in always.iter().copied().chain(show.split(',')) {
        let column = find(columns, name.trim())?;
        if chosen.iter().all(|c| c.name != column.name) {
            chosen.push(column);
        }
    }
    Ok(chosen)
}

pub fn find<'a, R>(columns: &'a [Column<R>], name: &str) -> Result<&'a Column<R>, Failure> {
    columns.iter().find(|c| c.name == name).ok_or_else(|| {
        let names: Vec<_> = columns.iter().map(|c| c.name).collect();
        let names = names.join(", ");
        usage(format!(
            "unknown column \"{name}\". The columns are: {names}"
        ))
    })
}

/// One line per column for `--help`.
pub fn help<R>(columns: &[Column<R>]) -> String {
    let line = |c: &Column<R>| {
        let unit = match c.unit {
            "" => String::new(),
            unit => format!(" ({unit})"),
        };
        let decodes = if c.decodes { " [decodes]" } else { "" };
        format!("  {:<11} {}{unit}{decodes}\n", c.name, c.about)
    };
    columns.iter().map(line).collect()
}
