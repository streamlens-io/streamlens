//! The panels: one module each, with the view and, where a panel has any,
//! its own state and messages.

use iced::advanced::widget::operation::{self, Outcome};
use iced::advanced::widget::{operate, Id, Operation};
use iced::widget::scrollable::AbsoluteOffset;
use iced::widget::{button, container, row, text};
use iced::{Element, Rectangle, Task, Vector};
use streamlens_types::PredMode;

use crate::app::Message;
use crate::theme;

pub mod block;
pub mod bytes;
pub mod coefficients;
pub mod dpb;
pub mod headers;
pub mod info;
pub mod problems;
pub mod stats;
pub mod stream;

/// Which side panel is visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Info,
    Stream,
    Headers,
    Stats,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Info, Tab::Stream, Tab::Headers, Tab::Stats];

    pub fn label(&self) -> &'static str {
        match self {
            Tab::Info => "Info",
            Tab::Stream => "Stream",
            Tab::Headers => "Headers",
            Tab::Stats => "Stats",
        }
    }
}

pub fn tab_bar(active: Tab) -> Element<'static, Message> {
    let mut bar = row![].spacing(2);
    for tab in Tab::ALL {
        bar = bar.push(theme::chip(
            tab.label(),
            tab == active,
            Message::SelectTab(tab),
        ));
    }
    // Wrap: a narrow pane flows tabs onto more lines instead of painting
    // over the neighboring pane.
    container(bar.wrap()).padding(4).into()
}

/// What the dock at the bottom shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DockTab {
    #[default]
    Errors,
    Dpb,
    Bytes,
}

impl DockTab {
    pub fn label(&self) -> &'static str {
        match self {
            DockTab::Errors => "Errors",
            DockTab::Dpb => "DPB",
            DockTab::Bytes => "Bytes",
        }
    }
}

/// Scrolls `list`, if needed, so that the container `row` in it is visible.
pub fn scroll_to_row(list: Id, row: Id) -> Task<Message> {
    struct ScrollToRow {
        list: Id,
        row: Id,
        /// Bounds of the list, top of its content, scroll position.
        view: (Rectangle, f32, f32),
        found: Option<Rectangle>,
    }

    impl Operation<Message> for ScrollToRow {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Message>)) {
            operate(self);
        }

        fn scrollable(
            &mut self,
            id: Option<&Id>,
            bounds: Rectangle,
            content: Rectangle,
            translation: Vector,
            _state: &mut dyn operation::Scrollable,
        ) {
            if id == Some(&self.list) {
                self.view = (bounds, content.y, translation.y);
            }
        }

        fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
            if id == Some(&self.row) {
                self.found = Some(bounds);
            }
        }

        fn finish(&self) -> Outcome<Message> {
            let Some(row) = self.found else {
                return Outcome::None;
            };
            let (view, top, scroll) = self.view;
            let y = row.y - top;
            if y >= scroll && y + row.height <= scroll + view.height {
                return Outcome::None;
            }
            let offset = AbsoluteOffset {
                x: None,
                y: Some((y - view.height / 3.0).max(0.0)),
            };
            let list = self.list.clone();
            Outcome::Chain(Box::new(operation::scrollable::scroll_to(list, offset)))
        }
    }

    operate(ScrollToRow {
        list,
        row,
        view: Default::default(),
        found: None,
    })
}

fn nav_row(label: String, target: u32) -> Element<'static, Message> {
    button(text(label).size(11))
        .style(button::text)
        .padding(1)
        .on_press(Message::SelectFrame(target))
        .into()
}

fn nav_row_colored(label: String, target: u32, color: iced::Color) -> Element<'static, Message> {
    button(text(label).size(11).color(color))
        .style(button::text)
        .padding(1)
        .on_press(Message::SelectFrame(target))
        .into()
}

/// Colors matching the Types overlay palette (overlays::type_color).
fn pred_mode_color(mode: PredMode) -> iced::Color {
    match mode {
        PredMode::Intra => iced::Color::from_rgb(0.90, 0.20, 0.20),
        PredMode::Inter => iced::Color::from_rgb(0.30, 0.50, 0.95),
        PredMode::Skip => iced::Color::from_rgb(0.45, 0.45, 0.45),
        PredMode::Direct => iced::Color::from_rgb(0.25, 0.85, 0.85),
        PredMode::Pcm => iced::Color::from_rgb(0.95, 0.85, 0.20),
    }
}
