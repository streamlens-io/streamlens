//! Bytes panel: the NALs of the current frame and the bytes of one of them,
//! linked with the fields of the Headers panel.

use iced::advanced::widget::Id;
use iced::widget::{button, canvas, column, container, row, rule, scrollable, space, text};
use iced::{Element, Fill, Font};
use streamlens_core::{RecordedAu, RecordedNal};

use super::headers;
use crate::theme;
use crate::widgets::hex_view::HexView;

pub const LIST: Id = Id::new("nals");
pub const SHOWN: Id = Id::new("shown-nal");

#[derive(Default)]
pub struct State {
    /// The NAL to show. A frame with fewer shows its last one.
    nal: usize,
    /// The marked byte when no field covers it.
    byte: Option<usize>,
    /// The byte to scroll to, and the number of times that this or the
    /// mark changed.
    show: (usize, u64),
}

#[derive(Debug, Clone)]
pub enum Message {
    Nal(usize),
    /// A click on this byte of the NAL.
    Byte(usize),
}

impl State {
    /// Forgets the stream.
    pub fn reset(&mut self) {
        self.nal = 0;
        self.show_start();
    }

    pub fn update(&mut self, message: Message, headers: &mut headers::State) {
        match message {
            Message::Nal(nal) => {
                self.nal = nal;
                self.show_start();
                headers.reveal(None);
            }
            Message::Byte(byte) => {
                let Some((_, au)) = &headers.au else { return };
                let Some(last) = au.nals.len().checked_sub(1) else {
                    return;
                };
                self.nal = self.nal.min(last);
                let field = au.nals[self.nal].field_at(byte);
                self.byte = field.is_none().then_some(byte);
                self.scroll_to(byte);
                headers.reveal(field.map(|path| [vec![self.nal], path].concat()));
            }
        }
    }

    /// Shows the field that is marked in the Headers panel.
    pub fn show_field(&mut self, headers: &headers::State) {
        let (Some((i, path)), Some((_, au))) = (headers.selected(), &headers.au) else {
            return;
        };
        // The click can be older than the frame.
        let Some(nal) = au.nals.get(i) else { return };
        if let Some(field) = nal.field(path) {
            self.nal = i;
            self.byte = None;
            self.scroll_to(nal.bytes_of(field).start);
        }
    }

    /// Shows the first bytes, with no mark.
    pub fn show_start(&mut self) {
        self.byte = None;
        self.scroll_to(0);
    }

    fn scroll_to(&mut self, byte: usize) {
        self.show = (byte, self.show.1 + 1);
    }
}

/// `field` is the marked field: its NAL and its path there.
pub fn view<'a>(
    state: &'a State,
    au: Option<&'a RecordedAu>,
    field: Option<(usize, &[usize])>,
) -> Element<'a, Message> {
    let note = |s| container(text(s).size(12).color(theme::DIM)).padding(10);
    let Some(au) = au else {
        return note("the bytes show when the frame is loaded").into();
    };
    let Some(last) = au.nals.len().checked_sub(1) else {
        return note("no NAL units").into();
    };
    let shown = state.nal.min(last);
    let nal = &au.nals[shown];
    let bytes = au.bytes(nal);
    let field = field
        .filter(|(n, _)| *n == shown)
        .and_then(|(_, path)| nal.field(path));
    let marked = match field {
        Some(field) => nal.bytes_of(field),
        None => state.byte.map_or(0..0, |byte| byte..byte + 1),
    };

    let mut list = column![].spacing(1).padding(6);
    for (i, nal) in au.nals.iter().enumerate() {
        let row = nal_row(i, nal, i == shown);
        list = list.push(match i == shown {
            true => container(row).id(SHOWN).into(),
            false => row,
        });
    }
    let hex = HexView {
        bytes,
        removed: &nal.emulation_prevention,
        parsed: nal.parsed_bytes(),
        header: nal.header,
        marked: marked.clone(),
        show: state.show,
        on_click: Message::Byte,
    };

    let (what, place) = match (field, state.byte) {
        (Some(field), _) => {
            let (first, len) = (field.bit_offset, field.bit_len());
            let bits = match len {
                1 => format!("bit {first}"),
                _ => format!("bits {first}..{}", first + len - 1),
            };
            // The bits count as in Headers, without the emulation prevention
            // bytes; the bytes count all.
            let bytes = match marked.len() {
                1 => format!("byte {:#x}", marked.start),
                _ => format!("bytes {:#x}..{:#x}", marked.start, marked.end - 1),
            };
            let value = headers::value_text(&field.value);
            (
                format!("{} = {value}", field.name),
                format!("{bits}, {bytes}"),
            )
        }
        (None, Some(byte)) => {
            let kind = match nal.emulation_prevention.binary_search(&(byte as u32)) {
                Ok(_) => "emulation prevention byte",
                Err(_) if nal.is_vcl => "slice data",
                Err(_) => "not parsed",
            };
            (kind.into(), format!("byte {byte:#x}"))
        }
        (None, None) => ("".into(), "click a byte to find its field".into()),
    };
    let mono = |s: String| {
        let line = text(s).size(11).font(Font::MONOSPACE);
        line.wrapping(text::Wrapping::None)
    };
    let what = (!what.is_empty()).then(|| mono(what));
    let caption = row![what, mono(place).color(theme::DIM)].spacing(12);

    row![
        scrollable(list).id(LIST).width(250).height(Fill),
        rule::vertical(1),
        column![
            canvas(hex).width(Fill).height(Fill),
            rule::horizontal(1),
            container(caption).padding([3, 10]).width(Fill).clip(true),
        ]
    ]
    .into()
}

fn nal_row(i: usize, nal: &RecordedNal, is_shown: bool) -> Element<'_, Message> {
    let origin = if nal.inserted { "not in file" } else { "" };
    let size = format!("{} B", nal.size - nal.prefix);
    button(
        row![
            text(nal.name).size(12),
            text(origin).size(10).color(theme::DIM),
            space::horizontal(),
            text(size).size(11).font(Font::MONOSPACE).color(theme::DIM),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center),
    )
    .style(move |theme, status| theme::flat_style(theme, status, is_shown))
    .padding([3, 8])
    .width(Fill)
    .on_press(Message::Nal(i))
    .into()
}
