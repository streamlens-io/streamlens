//! Headers panel: the syntax of the current access unit, field by field.

use std::collections::HashSet;
use std::sync::Arc;

use iced::advanced::widget::Id;
use iced::widget::{button, column, container, scrollable, text, Column};
use iced::{Element, Fill, Theme};
use streamlens_core::{FieldNode, FieldValue, RecordedAu};

use crate::theme;

pub const LIST: Id = Id::new("headers");
pub const SELECTED: Id = Id::new("selected-field");

#[derive(Default)]
pub struct State {
    /// The last loaded access unit and its decode index.
    pub au: Option<(u32, Arc<RecordedAu>)>,
    /// Open nodes: the NAL, then the position at each level of its tree.
    expanded: HashSet<Vec<usize>>,
    filter: String,
    /// Path of the marked field, like those in `expanded`.
    selected: Option<Vec<usize>>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Toggle(Vec<usize>),
    Filter(String),
    Select(Vec<usize>),
}

impl State {
    /// Forgets the stream.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_loaded(&self, decode_index: u32) -> bool {
        self.au.as_ref().is_some_and(|(i, _)| *i == decode_index)
    }

    pub fn load(&mut self, decode_index: u32, au: Arc<RecordedAu>) {
        self.au = Some((decode_index, au));
        self.selected = None;
    }

    /// The marked field: its NAL, then the path in the tree of the NAL.
    pub fn selected(&self) -> Option<(usize, &[usize])> {
        let (&nal, path) = self.selected.as_ref()?.split_first()?;
        Some((nal, path))
    }

    /// Marks a field and opens what it is in; `None` marks nothing.
    pub fn reveal(&mut self, path: Option<Vec<usize>>) {
        for depth in 1..path.as_ref().map_or(0, Vec::len) {
            self.expanded
                .extend(path.iter().map(|p| p[..depth].to_vec()));
        }
        self.selected = path;
        // A filter must not hide the marked field.
        let field = self.selected().zip(self.au.as_ref());
        let field = field.and_then(|((nal, path), (_, au))| au.nals.get(nal)?.field(path));
        if field.is_some_and(|f| !f.name.contains(&self.filter)) {
            self.filter.clear();
        }
    }

    pub fn update(&mut self, message: Message) {
        match message {
            Message::Toggle(path) => {
                if !self.expanded.remove(&path) {
                    self.expanded.insert(path);
                }
            }
            Message::Filter(filter) => self.filter = filter,
            Message::Select(path) => self.selected = Some(path),
        }
    }
}

/// A value on one line; of many bytes, the first ones.
pub fn value_text(value: &FieldValue) -> String {
    const SHOWN: usize = 32;
    match value {
        FieldValue::Bytes(bytes) if bytes.len() > SHOWN => {
            format!("{} …", FieldValue::Bytes(bytes[..SHOWN].to_vec()))
        }
        value => value.to_string(),
    }
}

/// Recorded field trees of the NALs of the access unit `current`.
pub fn view(state: &State, current: u32) -> Element<'_, Message> {
    let State {
        au,
        expanded,
        filter,
        ..
    } = state;
    let Some((_, au)) = au.as_ref().filter(|(i, _)| *i == current) else {
        return container(text("loading headers…").size(12))
            .padding(10)
            .into();
    };
    let mut col = column![iced::widget::text_input("filter fields…", filter)
        .on_input(Message::Filter)
        .size(12)
        .padding(4)]
    .spacing(1);

    for (n, nal) in au.nals.iter().enumerate() {
        let path = vec![n];
        let open = expanded.contains(&path) || !filter.is_empty();
        col = col.push(
            button(
                text(format!(
                    "{} {} ({} B + {} B start code){}",
                    if open { "▼" } else { "▶" },
                    nal.name,
                    nal.size - nal.prefix,
                    nal.prefix,
                    if nal.inserted {
                        " — not in file: inserted for decoding"
                    } else {
                        ""
                    }
                ))
                .size(12),
            )
            .style(button::text)
            .padding(1)
            .on_press(Message::Toggle(path.clone())),
        );
        if let Some(err) = &nal.error {
            col = col.push(text(format!("    ⚠ {err}")).size(11));
        }
        if open {
            for (i, node) in nal.tree.roots.iter().enumerate() {
                let mut p = path.clone();
                p.push(i);
                col = push_field_node(col, node, p, 1, state);
            }
        }
    }
    scrollable(col.padding(8))
        .id(LIST)
        .width(Fill)
        .height(Fill)
        .into()
}

fn push_field_node<'a>(
    mut col: Column<'a, Message>,
    node: &'a FieldNode,
    path: Vec<usize>,
    depth: usize,
    state: &'a State,
) -> Column<'a, Message> {
    let State {
        expanded,
        filter,
        selected,
        ..
    } = state;
    let matches = filter.is_empty() || node.name.contains(filter.as_str());
    let indent = "    ".repeat(depth);
    if node.children.is_empty() {
        if matches {
            let size = match &node.value {
                FieldValue::Bytes(bytes) => format!("{} B", bytes.len()),
                _ => format!("{}b", node.bit_width),
            };
            let label = text(format!(
                "{indent}{} = {}   ({size} @ bit {})",
                node.name,
                value_text(&node.value),
                node.bit_offset
            ))
            .size(11);
            col = col.push(if node.bit_len() == 0 {
                Element::from(label)
            } else {
                let is_selected = selected.as_ref() == Some(&path);
                let row = button(label)
                    .style(move |theme: &Theme, status| button::Style {
                        text_color: theme.extended_palette().background.base.text,
                        ..theme::flat_style(theme, status, is_selected)
                    })
                    .padding(0)
                    .on_press(Message::Select(path));
                match is_selected {
                    true => container(row).id(SELECTED).into(),
                    false => row.into(),
                }
            });
        }
    } else {
        let open = expanded.contains(&path) || !filter.is_empty();
        col = col.push(
            button(
                text(format!(
                    "{indent}{} {}",
                    if open { "▼" } else { "▶" },
                    node.name
                ))
                .size(11),
            )
            .style(button::text)
            .padding(0)
            .on_press(Message::Toggle(path.clone())),
        );
        if open {
            for (i, child) in node.children.iter().enumerate() {
                let mut p = path.clone();
                p.push(i);
                col = push_field_node(col, child, p, depth + 1, state);
            }
        }
    }
    col
}
