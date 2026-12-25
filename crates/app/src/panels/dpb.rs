//! DPB panel: the pictures that the decoder keeps while it decodes a frame.

use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Element, Fill, Theme};
use streamlens_core::{HeldPicture, StreamIndex};
use streamlens_types::FrameRecord;

use crate::app::{frame_type_name, Message};
use crate::theme;

/// Pictures looked at before and after the current one: more than a decoder
/// holds back.
const REACH: usize = 64;
const CARD_WIDTH: f32 = 128.0;

struct Card<'a> {
    frame: &'a FrameRecord,
    is_reference: bool,
    long_term: bool,
    waits: bool,
}

/// The pictures in the DPB while `current` is decoded, in display order.
fn cards(index: &StreamIndex, current: u32) -> Vec<Card<'_>> {
    let n = current as usize;
    let (first, end) = (n.saturating_sub(REACH), (n + REACH).min(index.frames.len()));
    // A decoded picture waits while one that comes later is shown before it.
    let later = (n..end).map(|i| index.frames[i].display_index);
    let next_shown = later.min().unwrap_or(0);
    let mut cards: Vec<Card> = (first..n)
        .map(|i| &index.frames[i])
        .filter(|f| f.display_index > next_shown)
        .map(|frame| Card {
            frame,
            is_reference: false,
            long_term: false,
            waits: true,
        })
        .collect();
    for held in &index.analysis[n].held {
        let HeldPicture::Decoded {
            decode_index,
            long_term,
        } = *held
        else {
            continue;
        };
        let known = cards
            .iter()
            .position(|c| c.frame.decode_index == decode_index);
        let at = known.unwrap_or_else(|| {
            cards.push(Card {
                frame: &index.frames[decode_index as usize],
                is_reference: true,
                long_term,
                waits: false,
            });
            cards.len() - 1
        });
        (cards[at].is_reference, cards[at].long_term) = (true, long_term);
    }
    cards.sort_by_key(|c| c.frame.display_index);
    cards
}

pub fn view(index: &StreamIndex, current: u32) -> Element<'_, Message> {
    let frame = &index.frames[current as usize];
    let cards = cards(index, current);
    let references = cards.iter().filter(|c| c.is_reference).count();
    let waiting = cards.iter().filter(|c| c.waits).count();
    let summary = format!(
        "While frame {current} is decoded: {references} reference pictures, {waiting} wait for \
         display. In display order; L0 and L1 are the lists of the first slice."
    );

    let split = cards.partition_point(|c| c.frame.display_index < frame.display_index);
    let mut pictures = row![].spacing(6);
    for held in &index.analysis[current as usize].held {
        if let HeldPicture::Missing { name, value } = *held {
            pictures = pictures.push(missing_card(name, value));
        }
    }
    for (i, card) in cards.iter().enumerate() {
        if i == split {
            pictures = pictures.push(current_card(frame));
        }
        pictures = pictures.push(card_view(card, frame));
    }
    if split == cards.len() {
        pictures = pictures.push(current_card(frame));
    }
    let col = column![
        text(summary).size(12).color(theme::DIM),
        pictures.wrap().vertical_spacing(6),
    ];
    scrollable(col.spacing(8).padding(10))
        .width(Fill)
        .height(Fill)
        .into()
}

fn title(frame: &FrameRecord) -> Element<'static, Message> {
    let badge = theme::badge(
        frame_type_name(frame.frame_type).into(),
        theme::frame_type_color(frame.frame_type),
    );
    row![badge, text(frame.decode_index.to_string()).size(13)]
        .spacing(6)
        .align_y(iced::Alignment::Center)
        .into()
}

fn note(s: String) -> Element<'static, Message> {
    text(s).size(11).color(theme::DIM).into()
}

fn card_view(card: &Card, current: &FrameRecord) -> Element<'static, Message> {
    let position = |list: usize| {
        let mut entries = current.ref_frames[list].iter();
        let at = entries.position(|&d| d == card.frame.decode_index)?;
        Some(format!("L{list}[{at}]"))
    };
    let lists: Vec<String> = (0..2).filter_map(position).collect();
    let role = match (card.is_reference, lists.is_empty()) {
        (false, _) => "no reference".into(),
        (true, true) => "reference, not in L0, L1".into(),
        (true, false) => lists.join("  "),
    };
    let state = match (card.long_term, card.waits) {
        (true, true) => "long-term, waits",
        (true, false) => "long-term",
        (false, true) => "waits for display",
        (false, false) => "shown",
    };
    button(column![
        title(card.frame),
        note(format!("POC {}", card.frame.poc)),
        note(role),
        note(state.into()),
    ])
    .width(CARD_WIDTH)
    .padding(6)
    .style(|theme: &Theme, status| {
        let palette = theme.extended_palette();
        let mut style = theme::flat_button(theme, status);
        style.border.color = palette.background.strong.color;
        style.border.width = 1.0;
        style
    })
    .on_press(Message::SelectFrame(card.frame.decode_index))
    .into()
}

fn current_card(frame: &FrameRecord) -> Element<'static, Message> {
    outlined(
        column![
            title(frame),
            note(format!("POC {}", frame.poc)),
            note("this frame".into()),
            note(String::new()),
        ],
        |theme| theme.extended_palette().primary.base.color,
    )
}

fn missing_card(name: &'static str, value: i32) -> Element<'static, Message> {
    outlined(
        column![
            text("missing").size(13).color(theme::ERROR),
            note(name.into()),
            note(value.to_string()),
            note("not in the stream".into()),
        ],
        |_| theme::ERROR,
    )
}

fn outlined(
    content: iced::widget::Column<'static, Message>,
    color: fn(&Theme) -> iced::Color,
) -> Element<'static, Message> {
    container(content)
        .width(CARD_WIDTH)
        .padding(6)
        .style(move |theme| container::Style {
            border: iced::Border {
                color: color(theme),
                width: 1.0,
                radius: 4.0.into(),
            },
            ..Default::default()
        })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_waits_until_the_ones_before_it_are_shown() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/h264_prog.mp4");
        let session = streamlens_core::Session::open(std::path::Path::new(path), |_| {}).unwrap();
        let index = session.index();
        let display = |n: usize| index.frames[n].display_index;
        let mut waiting = 0;
        for n in 0..index.frames.len() {
            for card in cards(&index, n as u32) {
                let d = card.frame.decode_index as usize;
                assert!(d < n);
                let shown_first = (n..index.frames.len()).any(|q| display(q) < display(d));
                assert_eq!(card.waits, shown_first, "frame {n}, picture {d}");
                assert!(card.waits || card.is_reference);
                waiting += card.waits as u32;
            }
        }
        assert!(waiting > 0);
    }
}
