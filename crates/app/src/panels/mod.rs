//! The panels: one module each, with the view and, where a panel has any,
//! its own state and messages.

use iced::widget::{button, container, row, text};
use iced::Element;
use streamlens_types::PredMode;

use crate::app::Message;
use crate::theme;

pub mod block;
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
}

impl DockTab {
    pub fn label(&self) -> &'static str {
        match self {
            DockTab::Errors => "Errors",
            DockTab::Dpb => "DPB",
        }
    }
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
