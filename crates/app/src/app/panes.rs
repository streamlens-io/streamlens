//! The pane contents: Stream (side panel tabs), Video Out and Block Info.

use iced::widget::{button, column, container, row, shader, space, text};
use iced::{Element, Fill};
use streamlens_core::color::ColorMatrix;
use streamlens_core::overlays::Overlay;
use streamlens_types::Codec;

use crate::panels::{self, DockTab, Tab};
use crate::theme;
use crate::widgets::frame_view::{self, ChannelMode, FrameView, Zoom};

use super::{App, DiffMode, Message, Playback, Stage};

fn no_stream() -> Element<'static, Message> {
    container(text("no stream").size(13)).padding(10).into()
}

impl App {
    pub(super) fn side_pane(&self) -> Element<'_, Message> {
        let bar = panels::tab_bar(self.tab);
        let body: Element<'_, Message> = match (&self.index, self.tab) {
            (None, _) => no_stream(),
            (Some(index), Tab::Info) => panels::info::view(index, self.current),
            (Some(index), Tab::Stream) => panels::stream::view(index, self.current),
            (Some(_), Tab::Headers) => {
                panels::headers::view(&self.headers, self.current).map(Message::Headers)
            }
            (Some(index), Tab::Stats) => {
                panels::stats::view(index, self.frame.as_ref().map(|f| &*f.analysis))
            }
        };
        column![bar, body].into()
    }

    pub(super) fn dock_pane(&self) -> Element<'_, Message> {
        match self.dock {
            DockTab::Errors => panels::problems::view(&self.problems).map(Message::Problems),
            DockTab::Dpb => match &self.index {
                Some(index) => panels::dpb::view(index, self.current),
                None => no_stream(),
            },
            DockTab::Bytes => {
                // The bytes of the frame before stay until the new ones are
                // here: an empty panel at each step flickers.
                let stopped = self.playback == Playback::Stopped;
                let au = self.headers.au.as_ref();
                let au = au.filter(|(i, _)| stopped || *i == self.current);
                let field = self.headers.selected();
                panels::bytes::view(&self.bytes, au.map(|(_, au)| &**au), field).map(Message::Bytes)
            }
        }
    }

    pub(super) fn video_pane(&self) -> Element<'_, Message> {
        // Stage planes are captured lazily: clicking a stage tab enables
        // capture and re-decodes.
        let obtainable = self
            .frame
            .as_ref()
            .is_some_and(|f| f.analysis.stages_supported);
        let available = |stage: Stage| stage == Stage::Decoded || obtainable;
        let mut stage_tabs = row![].spacing(2).padding(2);
        for stage in Stage::ALL {
            if available(stage) {
                stage_tabs = stage_tabs.push(theme::chip(
                    stage.label(),
                    stage == self.stage,
                    Message::SetStage(stage),
                ));
            } else {
                // Unavailable (no frame / format): dimmed, no action.
                stage_tabs = stage_tabs.push(
                    button(text(stage.label()).size(12))
                        .padding([3, 8])
                        .style(button::text),
                );
            }
        }
        stage_tabs = stage_tabs.push(
            iced::widget::pick_list(DiffMode::ALL, Some(self.diff), Message::SetDiff)
                .text_size(11)
                .padding([1, 4]),
        );
        stage_tabs = stage_tabs.push(theme::chip(
            "Mem",
            self.memory.is_some(),
            Message::MemorizeFrame,
        ));

        let mut overlay_chips = row![text("OVERLAYS").size(10).color(theme::DIM)]
            .spacing(2)
            .padding([2, 8])
            .align_y(iced::Alignment::Center);
        for overlay in Overlay::ALL {
            let label = match overlay {
                Overlay::Values if self.overlays.is_on(Overlay::Sizes) => "Values: bits",
                Overlay::Values => "Values: QP",
                _ => overlay.label(),
            };
            let on = self.overlays.is_on(overlay);
            overlay_chips =
                overlay_chips.push(theme::chip(label, on, Message::ToggleOverlay(overlay)));
        }

        let (matrix, full_range) = self.image_colors();
        let view = shader(FrameView {
            frame: self.frame.as_ref(),
            override_image: self.stage_image.as_ref(),
            frame_generation: self.frame_generation * 16 + self.stage as u64 * 4 + self.diff as u64,
            instance: 0,
            zoom: self.zoom,
            center: self.view_center,
            channel: self.channel,
            matrix,
            full_range,
            segments: &self.segments,
            glyphs: &self.glyphs,
            interactive: true,
        })
        .width(Fill)
        .height(Fill);

        let caption: Element<'_, Message> = match self.hovered_pixel.or(self.locked_pixel) {
            Some((x, y)) => {
                let block = match self.block_coords(x, y) {
                    Some((unit, bx, by)) => format!(" · {unit} ({bx}, {by})"),
                    None => String::new(),
                };
                container(
                    text(format!("pixel ({x}, {y}){block}"))
                        .size(11)
                        .font(iced::Font::MONOSPACE)
                        .color(theme::DIM),
                )
                .padding([2, 8])
                .into()
            }
            None => container(text("").size(11)).padding([2, 8]).into(),
        };
        let codec = self.index.as_ref().map(|i| i.codec);
        let mut legend = row![].spacing(10).padding([2, 8]);
        for overlay in Overlay::ALL {
            let entries = codec.map_or(&[][..], |c| overlay.legend(c));
            for &(name, color) in entries.iter().filter(|_| self.overlays.is_on(overlay)) {
                legend = legend.push(text(name).size(11).color(iced::Color::from(color)));
            }
            let is_sao = overlay == Overlay::Sao && self.overlays.is_on(overlay);
            if is_sao && codec == Some(Codec::H264) {
                legend = legend.push(text("no SAO in H.264").size(11).color(theme::DIM));
            }
        }
        let below = row![caption, space::horizontal(), legend];
        column![stage_tabs.wrap(), overlay_chips.wrap(), view, below].into()
    }

    /// Matrix and full range flag of the displayed image. The heat ramp has
    /// its own colors, not those of the stream.
    fn image_colors(&self) -> (ColorMatrix, bool) {
        if self.diff == DiffMode::Temperature {
            return (ColorMatrix::Bt709, false);
        }
        let full_range = self.index.as_ref().is_some_and(|i| i.info.full_range);
        (self.matrix, full_range)
    }

    /// Block Info pane: magnified view of the locked block, or else the one
    /// under the cursor, with everything known about it below.
    pub(super) fn block_pane(&self) -> Element<'_, Message> {
        let pixel = self.locked_pixel.or(self.hovered_pixel);
        let analysis = self.frame.as_ref().map(|f| &*f.analysis);
        let plane = match self.channel {
            ChannelMode::Color | ChannelMode::Y => 0,
            ChannelMode::U => 1,
            ChannelMode::V => 2,
        };
        let shown = self.show_coefficients;
        let coefficients = self.frame.as_ref().zip(pixel);
        let coefficients =
            coefficients.map(|(f, p)| panels::coefficients::view(f, p, plane, shown));
        column![
            self.block_magnifier(pixel),
            panels::block::view(analysis, pixel, coefficients)
        ]
        .into()
    }

    /// The magnifier on top of the Block Info pane. Zooms to the coding unit
    /// at the pixel; outside any coding unit it just magnifies around it.
    fn block_magnifier(&self, pixel: Option<(u16, u16)>) -> Element<'_, Message> {
        let (Some((x, y)), Some(frame)) = (pixel, self.frame.as_ref()) else {
            return column![].height(0).into();
        };
        let (matrix, full_range) = self.image_colors();
        let rect = frame.analysis.cu_at(x, y).map(|cu| cu.rect);
        const PANE: f32 = 200.0;
        let (caption, zoom, center) = match rect {
            Some(r) => (
                format!("block {}×{} @ ({}, {})", r.w, r.h, r.x, r.y),
                ((PANE - 30.0) / r.w.max(r.h) as f32).clamp(2.0, frame_view::MAX_ZOOM * 4.0),
                (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0),
            ),
            None => (format!("({x}, {y})"), 8.0, (x as f32, y as f32)),
        };
        let caption = if self.locked_pixel.is_some() {
            format!("{caption} · locked, Esc unlocks")
        } else {
            caption
        };
        column![
            text(caption).size(11),
            shader(FrameView {
                frame: self.frame.as_ref(),
                override_image: self.stage_image.as_ref(),
                frame_generation: self.frame_generation * 16
                    + self.stage as u64 * 4
                    + self.diff as u64,
                instance: 1,
                zoom: Zoom::Manual(zoom),
                center,
                channel: self.channel,
                matrix,
                full_range,
                segments: &self.segments,
                glyphs: &self.glyphs,
                interactive: false,
            })
            .width(Fill)
            .height(iced::Length::Fixed(PANE))
        ]
        .spacing(2)
        .padding(4)
        .into()
    }

    /// Block coordinates for a pixel: (unit name, col, row) — 16×16 MBs
    /// for H.264, the CTU size from the frame analysis for H.265.
    fn block_coords(&self, x: u16, y: u16) -> Option<(&'static str, u32, u32)> {
        let a = &self.frame.as_ref()?.analysis;
        let unit = if a.superblock_size == 16 { "MB" } else { "CTU" };
        let s = a.superblock_size.max(1);
        Some((unit, (a.crop_x + x as u32) / s, (a.crop_y + y as u32) / s))
    }
}
