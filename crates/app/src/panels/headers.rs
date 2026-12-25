//! Headers panel: the syntax of the current access unit, field by field.

use std::collections::HashSet;
use std::sync::Arc;

use iced::widget::{button, column, container, scrollable, text, Column};
use iced::{Element, Fill};
use streamlens_core::{FieldNode, FieldValue, RecordedNal};

#[derive(Default)]
pub struct State {
    /// The NALs and the access unit (decode index) they are from.
    pub nals: Option<(u32, Arc<Vec<RecordedNal>>)>,
    /// Open nodes: the NAL, then the position at each level of its tree.
    expanded: HashSet<Vec<usize>>,
    filter: String,
}

#[derive(Debug, Clone)]
pub enum Message {
    Toggle(Vec<usize>),
    Filter(String),
}

impl State {
    /// Forgets the stream.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn is_loaded(&self, decode_index: u32) -> bool {
        self.nals.as_ref().is_some_and(|(i, _)| *i == decode_index)
    }

    pub fn update(&mut self, message: Message) {
        match message {
            Message::Toggle(path) => {
                if !self.expanded.remove(&path) {
                    self.expanded.insert(path);
                }
            }
            Message::Filter(filter) => self.filter = filter,
        }
    }
}

/// Recorded field trees of the NALs of the access unit `current`.
pub fn view(state: &State, current: u32) -> Element<'_, Message> {
    let State {
        nals,
        expanded,
        filter,
    } = state;
    let Some((_, headers)) = nals.as_ref().filter(|(i, _)| *i == current) else {
        return container(text("loading headers…").size(12))
            .padding(10)
            .into();
    };
    let mut col = column![iced::widget::text_input("filter fields…", filter)
        .on_input(Message::Filter)
        .size(12)
        .padding(4)]
    .spacing(1);

    for (n, nal) in headers.iter().enumerate() {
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
                col = push_field_node(col, node, p, 1, expanded, filter);
            }
        }
    }
    scrollable(col.padding(8)).width(Fill).height(Fill).into()
}

fn push_field_node<'a>(
    mut col: Column<'a, Message>,
    node: &'a FieldNode,
    path: Vec<usize>,
    depth: usize,
    expanded: &'a HashSet<Vec<usize>>,
    filter: &'a str,
) -> Column<'a, Message> {
    let matches = filter.is_empty() || node.name.contains(filter);
    let indent = "    ".repeat(depth);
    if node.children.is_empty() {
        if matches {
            let label = match &node.value {
                FieldValue::Bytes(bytes) => {
                    const SHOWN: usize = 32;
                    let hex = FieldValue::Bytes(bytes[..bytes.len().min(SHOWN)].to_vec());
                    let more = if bytes.len() > SHOWN { " …" } else { "" };
                    format!(
                        "{indent}{} = {hex}{more}   ({} B @ bit {})",
                        node.name,
                        bytes.len(),
                        node.bit_offset
                    )
                }
                value => format!(
                    "{indent}{} = {value}   ({}b @ bit {})",
                    node.name, node.bit_width, node.bit_offset
                ),
            };
            col = col.push(text(label).size(11));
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
                col = push_field_node(col, child, p, depth + 1, expanded, filter);
            }
        }
    }
    col
}
