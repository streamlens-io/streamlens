//! Writes results as text for people or as JSON for programs. Both use the
//! same names.

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

/// Version of the JSON output: it changes when a name or its meaning does.
const SCHEMA: u32 = 1;

/// One value; the text and the JSON form come from here.
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    /// Not known, or not in the stream: `-` and `null`.
    Unknown,
    Int(i64),
    /// A number and its decimals in the text.
    Number(f64, usize),
    Text(String),
    Flag(bool),
    /// Lowest and highest value.
    Range(i64, i64),
    List(Vec<i64>),
    Names(Vec<String>),
    /// Hexadecimal; the text has only the first ones.
    Bytes(Vec<u8>),
    /// Values side by side, each one as wide as the number says.
    Line(Vec<Cell>, usize),
}

impl Cell {
    pub fn int(value: Option<impl Into<i64>>) -> Self {
        value.map_or(Cell::Unknown, |v| Cell::Int(v.into()))
    }

    pub fn number(value: Option<f64>, decimals: usize) -> Self {
        value.map_or(Cell::Unknown, |v| Cell::Number(v, decimals))
    }

    /// Nanoseconds as seconds.
    pub fn seconds(ns: Option<i64>) -> Self {
        Cell::number(ns.map(|ns| ns as f64 / 1e9), 3)
    }

    /// An empty text is one that the stream does not have.
    pub fn text(value: impl Into<String>) -> Self {
        let value = value.into();
        match value.is_empty() {
            true => Cell::Unknown,
            false => Cell::Text(value),
        }
    }

    pub fn to_text(&self) -> String {
        let join = |list: &[i64], by| {
            let list: Vec<_> = list.iter().map(i64::to_string).collect();
            list.join(by)
        };
        match self {
            Cell::Unknown => "-".into(),
            Cell::Int(v) => v.to_string(),
            Cell::Number(v, decimals) => format!("{v:.decimals$}"),
            // One value stays on one line.
            Cell::Text(v) => v.replace(['\n', '\r'], " "),
            Cell::Flag(v) => if *v { "yes" } else { "no" }.into(),
            Cell::Range(low, high) => format!("{low}..{high}"),
            Cell::List(v) if v.is_empty() => "-".into(),
            Cell::List(v) => join(v, ","),
            Cell::Names(v) if v.is_empty() => "-".into(),
            Cell::Names(v) => v.join(", "),
            Cell::Bytes(v) if v.len() > 16 => format!("{}…", hex(&v[..16])),
            Cell::Bytes(v) => hex(v),
            Cell::Line(v, width) => {
                let cells = v.iter().map(|c| format!("{:>width$}", c.to_text()));
                cells.collect::<Vec<_>>().join(" ")
            }
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Cell::Unknown => Value::Null,
            Cell::Int(v) => json!(v),
            Cell::Number(v, _) => json!((v * 1e6).round() / 1e6),
            Cell::Text(v) => json!(v),
            Cell::Flag(v) => json!(v),
            Cell::Range(low, high) => json!([low, high]),
            Cell::List(v) => json!(v),
            Cell::Names(v) => json!(v),
            Cell::Bytes(v) => json!(hex(v)),
            Cell::Line(v, _) => v.iter().map(Cell::to_json).collect(),
        }
    }

    fn is_text(&self) -> bool {
        !matches!(
            self,
            Cell::Unknown | Cell::Int(_) | Cell::Number(..) | Cell::Range(..)
        )
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The place of a value in a sorted list: the highest number first, or the
/// lowest one when reversed. Texts go from A to Z. Unknown values are last.
#[derive(Debug, PartialEq)]
pub struct Order {
    number: Option<f64>,
    text: Option<String>,
}

impl Order {
    /// A range counts by its highest value, a list by its length.
    pub fn of(cell: &Cell, is_reversed: bool) -> Self {
        let number = match cell {
            Cell::Unknown | Cell::Text(_) | Cell::Names(_) => None,
            Cell::Bytes(_) | Cell::Line(..) => None,
            Cell::Int(v) | Cell::Range(_, v) => Some(*v as f64),
            Cell::Number(v, _) => Some(*v),
            Cell::Flag(v) => Some(*v as u8 as f64),
            Cell::List(v) => Some(v.len() as f64),
        };
        let text = match cell {
            Cell::Text(v) => Some(v.clone()),
            _ => None,
        };
        let sign = if is_reversed { 1.0 } else { -1.0 };
        Self {
            number: number.map(|n| n * sign),
            text,
        }
    }
}

impl Eq for Order {}

impl PartialOrd for Order {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Order {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let number = |o: &Self| o.number.unwrap_or(f64::INFINITY);
        let text = |o: &Self| (o.text.is_none(), o.text.clone());
        let numbers = number(self).total_cmp(&number(other));
        numbers.then_with(|| text(self).cmp(&text(other)))
    }
}

/// Why the program stops early. The exit code depends on it.
#[derive(Debug)]
pub enum Failure {
    /// The arguments do not fit the program or the stream.
    Usage(String),
    /// The file, or the requested frame, cannot be read.
    Read(String),
    /// Nobody reads the output any more, as in `… | head`.
    Closed,
}

impl From<streamlens_core::Error> for Failure {
    fn from(e: streamlens_core::Error) -> Self {
        Failure::Read(e.to_string())
    }
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::BrokenPipe => Failure::Closed,
            _ => Failure::Read(e.to_string()),
        }
    }
}

pub fn usage(message: impl Into<String>) -> Failure {
    Failure::Usage(message.into())
}

/// Name, unit (may be empty) and value.
pub type Field = (&'static str, &'static str, Cell);

/// Rows of equal columns.
pub struct Table {
    /// Its name in the JSON output: `rows` for the main one.
    pub name: &'static str,
    /// Name and unit (may be empty) of each column.
    pub columns: Vec<(&'static str, &'static str)>,
    pub rows: Vec<Vec<Cell>>,
    /// Rows that `--limit` left out.
    pub remaining: usize,
}

impl Table {
    fn write_text(&self, out: &mut impl Write) -> io::Result<()> {
        let texts: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|row| row.iter().map(Cell::to_text).collect())
            .collect();
        let columns: Vec<(usize, bool)> = (0..self.columns.len())
            .map(|c| {
                let widths = texts.iter().map(|row| row[c].chars().count());
                let width = widths.max().unwrap_or(0).max(self.columns[c].0.len());
                (width, self.rows.iter().any(|row| row[c].is_text()))
            })
            .collect();
        let mut line = |cells: &mut dyn Iterator<Item = &str>| {
            let mut text = String::new();
            for (cell, &(width, is_text)) in cells.zip(&columns) {
                if !text.is_empty() {
                    text.push_str("  ");
                }
                text.push_str(&match is_text {
                    true => format!("{cell:<width$}"),
                    false => format!("{cell:>width$}"),
                });
            }
            writeln!(out, "{}", text.trim_end())
        };
        line(&mut self.columns.iter().map(|c| c.0))?;
        for row in &texts {
            line(&mut row.iter().map(String::as_str))?;
        }
        if self.remaining > 0 {
            writeln!(out, "… {} more rows. --limit 0 shows all.", self.remaining)?;
        }
        Ok(())
    }

    fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
        write!(out, ",\"{}\":[", self.name)?;
        for (i, row) in self.rows.iter().enumerate() {
            let row: Map<String, Value> = self
                .columns
                .iter()
                .zip(row)
                .map(|((name, _), cell)| (name.to_string(), cell.to_json()))
                .collect();
            let comma = if i == 0 { "" } else { "," };
            write!(out, "{comma}\n{}", Value::Object(row))?;
        }
        write!(out, "\n]")?;
        match self.name {
            "rows" => write!(out, ",\"remaining\":{}", self.remaining),
            _ => Ok(()),
        }
    }
}

/// Everything that a command says. In JSON it is one object: `fields`, then
/// the parts of `extra`, then the tables.
pub struct Report {
    pub command: &'static str,
    pub fields: Vec<Field>,
    /// Only in the JSON output.
    pub extra: Vec<(&'static str, Value)>,
    pub tables: Vec<Table>,
    /// The last line of the text output.
    pub summary: Option<String>,
}

impl Report {
    pub fn new(command: &'static str) -> Self {
        Self {
            command,
            fields: Vec::new(),
            extra: Vec::new(),
            tables: Vec::new(),
            summary: None,
        }
    }

    pub fn print(&self, as_json: bool) -> Result<(), Failure> {
        let mut out = io::BufWriter::new(io::stdout().lock());
        match as_json {
            true => self.write_json(&mut out)?,
            false => self.write_text(&mut out)?,
        }
        Ok(out.flush()?)
    }

    fn write_text(&self, out: &mut impl Write) -> io::Result<()> {
        let width = self.fields.iter().map(|f| f.0.len()).max().unwrap_or(0);
        for (name, unit, cell) in &self.fields {
            let space = if unit.is_empty() || *cell == Cell::Unknown {
                ""
            } else {
                " "
            };
            let unit = if space.is_empty() { "" } else { unit };
            writeln!(out, "{name:<width$}  {}{space}{unit}", cell.to_text())?;
        }
        let mut is_first = self.fields.is_empty();
        for table in self.tables.iter().filter(|t| !t.rows.is_empty()) {
            if !std::mem::take(&mut is_first) {
                writeln!(out)?;
            }
            table.write_text(out)?;
        }
        if is_first && self.summary.is_none() {
            writeln!(out, "nothing to show")?;
        }
        match &self.summary {
            Some(summary) => writeln!(out, "{summary}"),
            None => Ok(()),
        }
    }

    fn write_json(&self, out: &mut impl Write) -> io::Result<()> {
        let mut head = Map::new();
        head.insert("schema".into(), json!(SCHEMA));
        head.insert("command".into(), json!(self.command));
        for (name, _, cell) in &self.fields {
            head.insert(name.to_string(), cell.to_json());
        }
        for (name, value) in &self.extra {
            head.insert(name.to_string(), value.clone());
        }
        let columns = self.tables.iter().flat_map(|t| t.columns.iter().copied());
        let fields = self.fields.iter().map(|f| (f.0, f.1));
        let units: Map<String, Value> = fields
            .chain(columns)
            .filter(|(_, unit)| !unit.is_empty())
            .map(|(name, unit)| (name.to_string(), json!(unit)))
            .collect();
        head.insert("units".into(), Value::Object(units));
        let head = Value::Object(head).to_string();
        write!(out, "{}", &head[..head.len() - 1])?;
        for table in &self.tables {
            table.write_json(out)?;
        }
        writeln!(out, "}}")
    }
}

/// A line on the terminal that says how far a slow step is. Silent when
/// stderr goes to a file or a program.
pub struct Progress {
    label: &'static str,
    last: Instant,
    is_visible: bool,
    is_terminal: bool,
}

impl Progress {
    const INTERVAL: Duration = Duration::from_millis(200);

    pub fn new(label: &'static str) -> Self {
        Self {
            label,
            last: Instant::now(),
            is_visible: false,
            is_terminal: io::stderr().is_terminal(),
        }
    }

    pub fn show(&mut self, state: impl FnOnce() -> String) {
        if self.is_terminal && self.last.elapsed() >= Self::INTERVAL {
            self.last = Instant::now();
            self.is_visible = true;
            eprint!("\r\x1b[K{} {}", self.label, state());
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.is_visible {
            eprint!("\r\x1b[K");
        }
    }
}
