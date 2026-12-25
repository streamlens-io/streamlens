//! The bytes of one NAL as hex and text. It draws only the visible rows and
//! keeps its own scroll position: the pixel height of a large NAL is past
//! the precision of the `f32` that a `scrollable` uses.

use std::ops::Range;

use iced::mouse::{self, ScrollDelta};
use iced::widget::canvas::{self, Frame, Geometry, Path, Text};
use iced::{Color, Event, Font, Point, Rectangle, Renderer, Size, Theme};

use crate::theme;

const PER_ROW: usize = 16;
const TEXT: f32 = 12.0;
const ROW: f32 = 18.0;
/// Width of one character, 0.6 em in the usual monospace fonts. Every byte
/// is placed on its own, so a small difference does not add up.
const CHAR: f32 = TEXT * 0.6;
/// The line with the column numbers.
const TOP: f32 = 24.0;
const LEFT: f32 = 10.0;
const SCROLLBAR: f32 = 10.0;

pub struct HexView<'a, Message> {
    pub bytes: &'a [u8],
    /// Positions of the emulation prevention bytes.
    pub removed: &'a [u32],
    /// Bytes of the NAL header.
    pub header: usize,
    /// Bytes from the start that have a parsed field.
    pub parsed: usize,
    pub marked: Range<usize>,
    /// The byte to scroll to. The number changes with each new content,
    /// mark or byte to scroll to.
    pub show: (usize, u64),
    pub on_click: fn(usize) -> Message,
}

#[derive(Default)]
pub struct State {
    scroll: f64,
    /// Number of the last [`HexView::show`] that it scrolled to.
    shown: u64,
    hovered: Option<usize>,
    /// Where on the scrollbar thumb the drag holds it.
    drag: Option<f32>,
    cache: canvas::Cache,
}

/// Where everything is; positions are relative to the widget.
struct Layout {
    len: usize,
    size: Size,
    scroll: f64,
}

impl Layout {
    fn rows(&self) -> usize {
        self.len.div_ceil(PER_ROW)
    }

    /// Height of the part with the rows.
    fn view(&self) -> f32 {
        (self.size.height - TOP).max(0.0)
    }

    fn max_scroll(&self) -> f64 {
        (self.rows() as f64 * f64::from(ROW) - f64::from(self.view())).max(0.0)
    }

    fn visible_rows(&self) -> Range<usize> {
        let row = f64::from(ROW);
        let end = ((self.scroll + f64::from(self.view())) / row).ceil() as usize;
        (self.scroll / row) as usize..end.min(self.rows())
    }

    fn row_y(&self, row: usize) -> f32 {
        TOP + (row as f64 * f64::from(ROW) - self.scroll) as f32
    }

    /// Digits of the offsets.
    fn digits(&self) -> usize {
        (self.len.max(1).ilog2() as usize / 4 + 1).max(4)
    }

    fn hex_x(&self, column: usize) -> f32 {
        let gap = if column >= PER_ROW / 2 { 1 } else { 0 };
        LEFT + (self.digits() + 3 + column * 3 + gap) as f32 * CHAR
    }

    fn text_x(&self, column: usize) -> f32 {
        self.hex_x(PER_ROW) + (2 + column) as f32 * CHAR
    }

    /// The byte at a point, in the hex or in the text part.
    fn byte_at(&self, p: Point) -> Option<usize> {
        if p.y < TOP || p.y >= self.size.height || p.x >= self.size.width - SCROLLBAR {
            return None;
        }
        let row = ((f64::from(p.y - TOP) + self.scroll) / f64::from(ROW)) as usize;
        let column = (0..PER_ROW).find(|&c| {
            let hex = self.hex_x(c) - CHAR / 2.0;
            let text = self.text_x(c);
            (hex..hex + 3.0 * CHAR).contains(&p.x) || (text..text + CHAR).contains(&p.x)
        })?;
        Some(row * PER_ROW + column).filter(|&byte| byte < self.len)
    }

    /// The scroll position that shows a byte: the same one if it is visible.
    fn scroll_to(&self, byte: usize) -> f64 {
        let y = (byte / PER_ROW) as f64 * f64::from(ROW);
        let view = f64::from(self.view());
        let is_visible = y >= self.scroll && y + f64::from(ROW) <= self.scroll + view;
        let scroll = if is_visible {
            self.scroll
        } else {
            y - view / 3.0
        };
        scroll.clamp(0.0, self.max_scroll())
    }

    /// Top and height of the scrollbar thumb, when there is one.
    fn thumb(&self) -> Option<(f32, f32)> {
        let max = self.max_scroll();
        (max > 0.0).then(|| {
            let view = f64::from(self.view());
            let height = (view * view / (view + max)).max(24.0).min(view);
            let y = self.scroll / max * (view - height);
            (TOP + y as f32, height as f32)
        })
    }

    /// The scroll position with the top of the thumb at `y`.
    fn scroll_of_thumb(&self, y: f32) -> f64 {
        let Some((_, height)) = self.thumb() else {
            return 0.0;
        };
        let way = f64::from(self.view() - height).max(1.0);
        (f64::from(y - TOP) / way).clamp(0.0, 1.0) * self.max_scroll()
    }
}

impl<Message> HexView<'_, Message> {
    fn layout(&self, state: &State, size: Size) -> Layout {
        Layout {
            len: self.bytes.len(),
            size,
            scroll: state.scroll,
        }
    }
}

impl<Message> canvas::Program<Message> for HexView<'_, Message> {
    type State = State;

    fn update(
        &self,
        state: &mut State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let before = (state.scroll, state.hovered, state.drag, state.shown);
        let mut layout = self.layout(state, bounds.size());
        if state.shown != self.show.1 {
            state.shown = self.show.1;
            layout.scroll = layout.scroll_to(self.show.0);
        }
        let at = cursor.position_in(bounds);
        let mut clicked = None;
        let mut is_captured = false;
        match event {
            Event::Mouse(mouse::Event::WheelScrolled { delta }) if at.is_some() => {
                // As in the scrollable of iced.
                let y = match delta {
                    ScrollDelta::Lines { y, .. } => y * 60.0,
                    ScrollDelta::Pixels { y, .. } => *y,
                };
                layout.scroll -= f64::from(y);
                is_captured = true;
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let thumb = layout
                    .thumb()
                    .filter(|_| at.is_some_and(|p| p.y >= TOP && p.x >= bounds.width - SCROLLBAR));
                if let (Some(p), Some((y, height))) = (at, thumb) {
                    let is_on_thumb = (y..y + height).contains(&p.y);
                    let hold = if is_on_thumb { p.y - y } else { height / 2.0 };
                    state.drag = Some(hold);
                    layout.scroll = layout.scroll_of_thumb(p.y - hold);
                    is_captured = true;
                } else {
                    clicked = at.and_then(|p| layout.byte_at(p));
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => state.drag = None,
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(hold) = state.drag {
                    layout.scroll = layout.scroll_of_thumb(position.y - bounds.y - hold);
                }
            }
            _ => {}
        }
        layout.scroll = layout.scroll.clamp(0.0, layout.max_scroll());
        state.scroll = layout.scroll;
        state.hovered = at
            .filter(|_| state.drag.is_none())
            .and_then(|p| layout.byte_at(p));

        if let Some(byte) = clicked {
            return Some(canvas::Action::publish((self.on_click)(byte)).and_capture());
        }
        let is_changed = before != (state.scroll, state.hovered, state.drag, state.shown);
        if is_changed {
            state.cache.clear();
        }
        let action = is_changed.then(canvas::Action::request_redraw);
        match is_captured {
            true => Some(action.unwrap_or_else(canvas::Action::capture).and_capture()),
            false => action,
        }
    }

    fn draw(
        &self,
        state: &State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let layout = self.layout(state, bounds.size());
        let geometry = state.cache.draw(renderer, bounds.size(), |frame| {
            for column in 0..PER_ROW {
                let x = layout.hex_x(column);
                write(frame, format!("{column:02x}"), x, 3.0, theme::DIM);
            }
            let rows = Rectangle::new(Point::new(0.0, TOP), Size::new(bounds.width, layout.view()));
            frame.with_clip(rows, |frame| self.draw_rows(frame, state, &layout, theme));
            self.draw_scrollbar(frame, state, &layout, theme);
        });
        vec![geometry]
    }

    fn mouse_interaction(
        &self,
        state: &State,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match state.hovered {
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::default(),
        }
    }
}

impl<Message> HexView<'_, Message> {
    fn draw_rows(&self, frame: &mut Frame, state: &State, layout: &Layout, theme: &Theme) {
        let palette = theme.extended_palette();
        let normal = palette.background.base.text;
        let accent = palette.primary.base.color;
        let faded = |a| Color { a, ..normal };
        for row in layout.visible_rows() {
            let y = layout.row_y(row);
            let first = row * PER_ROW;
            let end = (first + PER_ROW).min(self.bytes.len());

            let offset = format!("{first:0width$x}", width = layout.digits());
            write(frame, offset, LEFT, y, theme::DIM);

            let mut fill = |bytes: Range<usize>, color| {
                if bytes.is_empty() {
                    return;
                }
                let (from, to) = (bytes.start - first, bytes.end - 1 - first);
                for (x0, x1) in [
                    (
                        layout.hex_x(from) - 3.0,
                        layout.hex_x(to) + 2.0 * CHAR + 3.0,
                    ),
                    (layout.text_x(from), layout.text_x(to) + CHAR),
                ] {
                    let area = Path::rounded_rectangle(
                        Point::new(x0, y + 1.0),
                        Size::new(x1 - x0, ROW - 2.0),
                        3.0.into(),
                    );
                    frame.fill(&area, color);
                }
            };
            let marked = self.marked.start.max(first)..self.marked.end.min(end);
            fill(marked, Color { a: 0.35, ..accent });
            if let Some(byte) = state.hovered.filter(|b| (first..end).contains(b)) {
                fill(byte..byte + 1, faded(0.2));
            }

            for (column, &byte) in self.bytes[first..end].iter().enumerate() {
                let at = first + column;
                let color = if self.removed.binary_search(&(at as u32)).is_ok() {
                    faded(0.35)
                } else if self.marked.contains(&at) {
                    Color::WHITE
                } else if at < self.header {
                    accent
                } else if at < self.parsed {
                    normal
                } else {
                    faded(0.7)
                };
                write(frame, format!("{byte:02x}"), layout.hex_x(column), y, color);
                let (letter, color) = match byte {
                    b'!'..=b'~' => (char::from(byte), color),
                    _ => ('.', faded(0.35)),
                };
                write(frame, letter.to_string(), layout.text_x(column), y, color);
            }
        }
    }

    /// Looks like the scrollbar of iced.
    fn draw_scrollbar(&self, frame: &mut Frame, state: &State, layout: &Layout, theme: &Theme) {
        let Some((y, height)) = layout.thumb() else {
            return;
        };
        let palette = theme.extended_palette();
        let mut bar = |y, height, color| {
            let at = Point::new(layout.size.width - SCROLLBAR, y);
            let area = Path::rounded_rectangle(at, Size::new(SCROLLBAR, height), 2.0.into());
            frame.fill(&area, color);
        };
        bar(TOP, layout.view(), palette.background.weak.color);
        let thumb = match state.drag {
            Some(_) => palette.primary.base.color,
            None => palette.background.strongest.color,
        };
        bar(y, height, thumb);
    }
}

fn write(frame: &mut Frame, content: String, x: f32, y: f32, color: Color) {
    frame.fill_text(Text {
        content,
        position: Point::new(x, y + ROW / 2.0),
        color,
        size: TEXT.into(),
        font: Font::MONOSPACE,
        align_y: iced::alignment::Vertical::Center,
        ..Text::default()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(len: usize, rows_in_view: f32, scroll: f64) -> Layout {
        let size = Size::new(700.0, TOP + rows_in_view * ROW);
        Layout { len, size, scroll }
    }

    #[test]
    fn wheel_thumb_and_click() {
        let bytes = vec![0; 1600];
        let view = HexView {
            bytes: &bytes,
            removed: &[],
            header: 1,
            parsed: 1,
            marked: 0..0,
            show: (0, 1),
            on_click: |byte| byte,
        };
        let size = Size::new(700.0, TOP + 10.0 * ROW);
        let bounds = Rectangle::new(Point::new(50.0, 30.0), size);
        let mut state = State::default();
        // Positions are relative to the widget.
        let mut send = |event: mouse::Event, x: f32, y: f32| {
            let at = Point::new(bounds.x + x, bounds.y + y);
            let cursor = mouse::Cursor::Available(at);
            let event = match event {
                mouse::Event::CursorMoved { .. } => mouse::Event::CursorMoved { position: at },
                event => event,
            };
            let action =
                canvas::Program::update(&view, &mut state, &Event::Mouse(event), bounds, cursor);
            (action.and_then(|a| a.into_inner().0), state.scroll)
        };
        let press = mouse::Event::ButtonPressed(mouse::Button::Left);
        let release = mouse::Event::ButtonReleased(mouse::Button::Left);
        let moved = mouse::Event::CursorMoved {
            position: Point::ORIGIN,
        };
        let wheel = |y| mouse::Event::WheelScrolled {
            delta: ScrollDelta::Pixels { x: 0.0, y },
        };
        let end = 90.0 * f64::from(ROW);

        let third_row = (layout(1600, 10.0, 0.0).hex_x(1) + 1.0, TOP + 2.5 * ROW);
        assert_eq!(send(press, third_row.0, third_row.1), (Some(33), 0.0));
        assert_eq!(send(wheel(-ROW), third_row.0, third_row.1).1, 18.0);
        assert_eq!(send(press, third_row.0, third_row.1).0, Some(49));
        assert_eq!(send(wheel(-18.0), -5.0, 50.0).1, 18.0, "outside");
        assert_eq!(send(wheel(1e6), 100.0, 50.0).1, 0.0);
        assert_eq!(send(wheel(-1e6), 100.0, 50.0).1, end);

        // Hold the thumb near its bottom and pull it to the top and back.
        let bar = size.width - 5.0;
        assert_eq!(send(press, bar, size.height - 1.0), (None, end));
        assert_eq!(send(moved, 100.0, 0.0).1, 0.0);
        // The thumb is 24 high and is held at 23: half of its way of 156.
        assert_eq!(send(moved, 100.0, TOP + 78.0 + 23.0).1, end / 2.0);
        assert_eq!(send(moved, 100.0, size.height + 50.0).1, end);
        send(release, 100.0, 50.0);
        assert_eq!(send(moved, 100.0, 60.0).1, end, "released");
    }

    #[test]
    fn a_point_on_a_byte_finds_the_byte() {
        let l = layout(37, 2.0, 0.0);
        let hex: Vec<f32> = (0..PER_ROW).map(|c| l.hex_x(c)).collect();
        for (c, pair) in hex.windows(2).enumerate() {
            let step = if c == 7 { 4.0 } else { 3.0 };
            assert!((pair[1] - pair[0] - step * CHAR).abs() < 0.01);
            assert!((l.text_x(c + 1) - l.text_x(c) - CHAR).abs() < 0.01);
        }
        // 37 bytes: two full rows and one of 5; scrolled by half a row.
        let l = layout(37, 2.0, f64::from(ROW) / 2.0);
        for byte in 0..37 {
            let (row, column) = (byte / PER_ROW, byte % PER_ROW);
            let y = l.row_y(row) + ROW * 0.75;
            for x in [l.hex_x(column) + 1.0, l.text_x(column) + 1.0] {
                let found = l.byte_at(Point::new(x, y));
                assert_eq!(found, (y < l.size.height).then_some(byte));
            }
        }
        let first = l.hex_x(0) + 1.0;
        assert_eq!(l.byte_at(Point::new(first, TOP - 1.0)), None, "columns");
        assert_eq!(l.byte_at(Point::new(LEFT, TOP + 1.0)), None, "offsets");
        assert_eq!(l.byte_at(Point::new(699.0, TOP + 1.0)), None, "scrollbar");
        let past_the_end = Point::new(l.hex_x(5) + 1.0, l.row_y(2) + 1.0);
        assert_eq!(l.byte_at(past_the_end), None);
    }

    #[test]
    fn only_the_rows_in_view_are_drawn() {
        let row = f64::from(ROW);
        assert_eq!(layout(5_000_000, 10.0, 0.0).visible_rows(), 0..10);
        assert_eq!(layout(5_000_000, 10.0, 2.5 * row).visible_rows(), 2..13);
        assert_eq!(layout(33, 10.0, 0.0).visible_rows(), 0..3);
        assert_eq!(layout(0, 10.0, 0.0).visible_rows(), 0..0);
        assert_eq!(layout(5_000_000, -2.0, 0.0).visible_rows(), 0..0);
    }

    #[test]
    fn the_last_row_ends_the_scroll() {
        let l = layout(5_000_001, 10.0, 0.0);
        let end = layout(5_000_001, 10.0, l.max_scroll());
        assert_eq!(end.visible_rows(), 312_491..312_501);
        assert_eq!(end.row_y(312_500) + ROW, end.size.height);
        assert_eq!(layout(100, 10.0, 0.0).max_scroll(), 0.0);
    }

    #[test]
    fn a_byte_scrolls_into_view_only_when_it_is_outside() {
        let row = f64::from(ROW);
        let l = layout(1600, 10.0, 20.0 * row);
        assert_eq!(l.scroll_to(20 * PER_ROW), l.scroll);
        assert_eq!(l.scroll_to(29 * PER_ROW), l.scroll);
        assert_eq!(l.scroll_to(0), 0.0);
        assert_eq!(l.scroll_to(1599), l.max_scroll());
        for byte in [19 * PER_ROW, 30 * PER_ROW] {
            let rows = layout(1600, 10.0, l.scroll_to(byte)).visible_rows();
            assert!(rows.contains(&(byte / PER_ROW)));
        }
    }

    #[test]
    fn the_thumb_moves_with_the_scroll() {
        assert_eq!(layout(100, 10.0, 0.0).thumb(), None);
        for part in [0.0, 0.3, 1.0] {
            let max = layout(5_000_000, 10.0, 0.0).max_scroll();
            let l = layout(5_000_000, 10.0, max * part);
            let (y, height) = l.thumb().unwrap();
            assert!(y >= TOP && y + height <= l.size.height + 0.01);
            // One pixel of the thumb is many rows here.
            assert!((l.scroll_of_thumb(y) - l.scroll).abs() < max * 1e-5);
        }
    }
}
