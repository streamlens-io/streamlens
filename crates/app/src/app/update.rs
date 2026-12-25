//! The Elm update: messages, worker events and the state they change.

use std::sync::Arc;

use iced::widget::pane_grid;
use iced::Task;

use crate::panels::{self, DockTab, Tab};
use crate::widgets::barchart::{self, ChartOrder};
use crate::widgets::frame_view::{self, ChannelMode, ColorMatrix, Zoom};
use crate::widgets::overlays::{self, Overlay};
use crate::widgets::overview;
use crate::worker::{self, Command};

use streamlens_core::Source;
use streamlens_types::Capture;

use super::{dialogs, goto, App, DiffMode, Message, Pane, Playback, Stage};

impl App {
    pub fn update(&mut self, message: Message) -> Task<Message> {
        // Set once the run loop is live: applied before the app finishes
        // launching, the icon is clobbered when the Dock tile appears.
        #[cfg(target_os = "macos")]
        {
            static DOCK_ICON: std::sync::Once = std::sync::Once::new();
            DOCK_ICON.call_once(crate::set_dock_icon);
        }
        match message {
            Message::Worker(event) => self.on_worker(event),
            Message::OpenDialog => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .add_filter(
                            "video",
                            &[
                                "mp4", "mov", "mkv", "webm", "ts", "264", "h264", "265", "h265",
                                "avi", "flv", "m3u8",
                            ],
                        )
                        .pick_file()
                        .await
                        .map(|f| f.path().to_path_buf())
                },
                Message::FileChosen,
            ),
            Message::FileChosen(Some(path)) => {
                self.open(Source::File(path), None);
                Task::none()
            }
            Message::ToggleUrlDialog => {
                self.url_open = !self.url_open;
                if self.url_open {
                    iced::widget::operation::focus(dialogs::URL_INPUT)
                } else {
                    Task::none()
                }
            }
            Message::UrlInput(url) => {
                self.url_input = url;
                Task::none()
            }
            Message::OpenUrl => {
                self.url_open = false;
                self.open(Source::parse(&self.url_input.clone()), None);
                Task::none()
            }
            Message::FileChosen(None) => Task::none(),
            Message::Chart(barchart::Interaction::Select(i)) => self.select_frame(i),
            Message::Chart(barchart::Interaction::Hover(h)) => {
                self.hovered_bar = h;
                Task::none()
            }
            Message::Chart(barchart::Interaction::View {
                first,
                bar_width,
                visible,
            }) => {
                self.chart_view = (first, bar_width, visible);
                Task::none()
            }
            Message::Overview(overview::Seek { fraction, press }) => {
                // A drag that opened the "Go to" dialog continues under it.
                let dialog = self.goto_open || self.url_open || self.settings_open;
                let Some(index) = self.index.clone().filter(|_| !dialog) else {
                    return Task::none();
                };
                let target = match goto::timeline(&index) {
                    Some((origin, len)) => {
                        let t = (fraction as f64 * len as f64) as i64;
                        match goto::resolve(&index, goto::Target::Time(t)) {
                            Ok(goto::Resolved::Frame(d)) => Some(d),
                            // A click outside the indexed part offers to
                            // start there; a drag stops at its edge.
                            Ok(goto::Resolved::Outside(at)) if press => {
                                self.goto_open = true;
                                self.goto_input = goto::format_duration(t);
                                self.goto_error = None;
                                self.goto_outside = Some(at);
                                return iced::widget::operation::focus(dialogs::GOTO_INPUT);
                            }
                            _ => Some(goto::frame_at(&index, origin + t)),
                        }
                    }
                    None => {
                        let last = index.frames.len() as u32 - 1;
                        let bar = ((fraction * self.overview_total()) as u32).min(last);
                        match self.order {
                            ChartOrder::Decode => Some(bar),
                            ChartOrder::Display => index.decode_for_display(bar),
                        }
                    }
                };
                match target {
                    Some(t) if t != self.current => self.select_frame(t),
                    _ => Task::none(),
                }
            }
            Message::ToggleGoto => {
                self.goto_open = !self.goto_open;
                self.goto_error = None;
                self.goto_outside = None;
                if self.goto_open {
                    iced::widget::operation::focus(dialogs::GOTO_INPUT)
                } else {
                    Task::none()
                }
            }
            Message::GotoInput(s) => {
                self.goto_input = s;
                self.goto_error = None;
                self.goto_outside = None;
                Task::none()
            }
            Message::Goto => {
                let Some(index) = &self.index else {
                    return Task::none();
                };
                match goto::parse(&self.goto_input).and_then(|t| goto::resolve(index, t)) {
                    Ok(goto::Resolved::Frame(decode_index)) => {
                        self.goto_open = false;
                        self.select_frame(decode_index)
                    }
                    Ok(goto::Resolved::Outside(at)) => {
                        self.goto_outside = Some(at);
                        Task::none()
                    }
                    Err(e) => {
                        self.goto_error = Some(e);
                        Task::none()
                    }
                }
            }
            Message::Video(frame_view::Interaction::Hover(x, y)) => {
                self.hovered_pixel = Some((x, y));
                Task::none()
            }
            Message::Video(frame_view::Interaction::Select(x, y)) => {
                self.click_block(x, y);
                Task::none()
            }
            Message::UnlockBlock => {
                self.locked_pixel = None;
                self.rebuild_segments();
                Task::none()
            }
            Message::Video(frame_view::Interaction::SetView { zoom, center }) => {
                self.zoom = Zoom::Manual(zoom);
                self.view_center = center;
                self.effective_zoom = zoom;
                Task::none()
            }
            Message::Video(frame_view::Interaction::EffectiveZoom(z)) => {
                self.effective_zoom = z;
                Task::none()
            }
            Message::SelectFrame(i) => self.select_frame(i),
            Message::Step(d) => self.step_display(d),
            Message::StepDecode(d) => {
                let target = self.current.saturating_add_signed(d);
                self.select_frame(target)
            }
            Message::GoStart => self.step_display_to(0),
            Message::GoEnd => {
                let last = self.index.as_ref().map(|i| i.frames.len() as u32 - 1);
                match last {
                    Some(_) => self.step_display_to(u32::MAX),
                    None => Task::none(),
                }
            }
            Message::PlayPause => {
                match self.playback {
                    Playback::Stopped => self.start_play(false),
                    _ => self.pause(),
                }
                Task::none()
            }
            Message::FastPlay => {
                match self.playback {
                    Playback::Fast => self.pause(),
                    _ => self.start_play(true),
                }
                Task::none()
            }
            Message::WindowResized(width) => {
                self.window_width = width;
                Task::none()
            }
            Message::ToggleOrder => {
                self.order = match self.order {
                    ChartOrder::Decode => ChartOrder::Display,
                    ChartOrder::Display => ChartOrder::Decode,
                };
                Task::none()
            }
            Message::ToggleQpGraph(v) => {
                self.qp_graph = v;
                Task::none()
            }
            Message::ToggleBitsSplit(v) => {
                self.bits_split = v;
                Task::none()
            }
            Message::ZoomIn => {
                self.set_zoom(self.effective_zoom * 1.4);
                Task::none()
            }
            Message::ZoomOut => {
                self.set_zoom(self.effective_zoom / 1.4);
                Task::none()
            }
            Message::ZoomFit => {
                self.zoom = Zoom::Fit;
                Task::none()
            }
            Message::ZoomActual => {
                self.set_zoom(1.0);
                Task::none()
            }
            Message::SetStage(stage) => {
                self.stage = stage;
                self.update_capture(self.current);
                self.rebuild_stage_image();
                Task::none()
            }
            Message::SetDiff(diff) => {
                self.diff = diff;
                self.rebuild_stage_image();
                Task::none()
            }
            Message::MemorizeFrame => {
                self.memory = self.current_stage_planar().map(|img| Arc::new(img.clone()));
                self.rebuild_stage_image();
                // The displayed diff image changed without a frame/stage/
                // diff change; bump the generation or the GPU keeps the
                // old texture.
                self.frame_generation += 1;
                Task::none()
            }
            Message::CycleChannel => {
                self.channel = match self.channel {
                    ChannelMode::Color => ChannelMode::Y,
                    ChannelMode::Y => ChannelMode::U,
                    ChannelMode::U => ChannelMode::V,
                    ChannelMode::V => ChannelMode::Color,
                };
                Task::none()
            }
            Message::CycleMatrix => {
                self.matrix = match self.matrix {
                    ColorMatrix::Bt601 => ColorMatrix::Bt709,
                    ColorMatrix::Bt709 => ColorMatrix::Bt2020,
                    ColorMatrix::Bt2020 => ColorMatrix::Rgb,
                    ColorMatrix::Rgb => ColorMatrix::Bt601,
                };
                Task::none()
            }
            Message::ToggleCoefficients => {
                self.show_coefficients = !self.show_coefficients;
                self.update_capture(self.current);
                Task::none()
            }
            Message::ToggleOverlay(overlay) => {
                self.overlays.toggle(overlay);
                self.update_capture(self.current);
                self.rebuild_segments();
                Task::none()
            }
            Message::PaneResized(e) => {
                self.panes.resize(e.split, e.ratio);
                Task::none()
            }
            Message::PaneDragged(pane_grid::DragEvent::Dropped { pane, target }) => {
                self.panes.drop(pane, target);
                Task::none()
            }
            Message::PaneDragged(_) => Task::none(),
            Message::SelectTab(tab) => {
                self.tab = tab;
                self.request_panel_data();
                Task::none()
            }
            Message::Headers(message) => {
                let is_field = matches!(message, panels::headers::Message::Select(_));
                self.headers.update(message);
                if !is_field {
                    return Task::none();
                }
                self.bytes.show_field(&self.headers);
                panels::scroll_to_row(panels::bytes::LIST, panels::bytes::SHOWN)
            }
            Message::Bytes(message) => {
                self.bytes.update(message, &mut self.headers);
                panels::scroll_to_row(panels::headers::LIST, panels::headers::SELECTED)
            }
            Message::ToggleDock(tab) => {
                self.toggle_dock(tab);
                self.request_panel_data();
                Task::none()
            }
            Message::Problems(panels::problems::Message::Next(group)) => {
                match self.problems.next(group, self.current) {
                    Some(frame) => self.select_frame(frame),
                    None => Task::none(),
                }
            }
            Message::DismissError => {
                self.error = None;
                Task::none()
            }
            Message::TogglePsnr(v) => {
                self.show_psnr = v;
                Task::none()
            }
            Message::OpenRefDialog => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .add_filter("raw YUV", &["yuv", "raw"])
                        .pick_file()
                        .await
                        .map(|f| f.path().to_path_buf())
                },
                Message::ReferenceChosen,
            ),
            Message::ToggleSettings => {
                if self.settings_open {
                    self.settings.save();
                }
                self.settings_open = !self.settings_open;
                Task::none()
            }
            Message::SetFramesAhead(n) => {
                self.settings.frames_ahead = n;
                Task::none()
            }
            Message::SetFramesBehind(n) => {
                self.settings.frames_behind = n;
                Task::none()
            }
            Message::ApplyWindow => {
                if let Some(tx) = &self.worker {
                    let _ = tx.send(Command::SetWindow(self.settings.window()));
                }
                Task::none()
            }
            Message::StartAt(at) => {
                self.goto_open = false;
                self.goto_outside = None;
                let Some(source) = self.file.clone() else {
                    return Task::none();
                };
                // At or before the stream start, that is a plain open.
                let start = self
                    .index
                    .as_ref()
                    .and_then(|i| i.span_ns)
                    .is_some_and(|(start, _)| at > start)
                    .then_some(at);
                self.open(source, start);
                Task::none()
            }
            Message::ReferenceChosen(path) => {
                self.ref_path = path.clone();
                if let Some(tx) = &self.worker {
                    let _ = tx.send(worker::Command::SetReference(path));
                }
                Task::none()
            }
        }
    }

    fn set_zoom(&mut self, zoom: f32) {
        let z = zoom.clamp(frame_view::MIN_ZOOM, frame_view::MAX_ZOOM);
        // Keep the current center; the widget clamps it against the bounds.
        if self.view_center == (0.0, 0.0) {
            if let Some(f) = &self.frame {
                self.view_center = (f.image.width as f32 / 2.0, f.image.height as f32 / 2.0);
            }
        }
        self.zoom = Zoom::Manual(z);
        self.effective_zoom = z;
    }

    fn start_play(&mut self, fast: bool) {
        let Some(index) = &self.index else { return };
        let from_display = index.frames[self.current as usize].display_index;
        // Restart from the beginning when already at the end.
        let from_display = if from_display >= index.frames.len() as u32 - 1 {
            0
        } else {
            from_display
        };
        if let Some(tx) = &self.worker {
            let _ = tx.send(Command::Play { from_display, fast });
            self.playback = if fast {
                Playback::Fast
            } else {
                Playback::Playing
            };
        }
    }

    /// Stops on the current frame. Playback does not fetch panel data, so
    /// the visible panel needs it now.
    fn pause(&mut self) {
        self.stop_play();
        self.request_panel_data();
    }

    fn stop_play(&mut self) {
        if let Some(tx) = &self.worker {
            let _ = tx.send(Command::Stop);
        }
        self.playback = Playback::Stopped;
    }

    /// Step by `d` in display order.
    fn step_display(&mut self, d: i32) -> Task<Message> {
        let Some(index) = &self.index else {
            return Task::none();
        };
        let cur = index.frames[self.current as usize].display_index;
        self.step_display_to(cur.saturating_add_signed(d))
    }

    /// Jump to a display-order position.
    fn step_display_to(&mut self, display_index: u32) -> Task<Message> {
        let Some(index) = &self.index else {
            return Task::none();
        };
        let display_index = display_index.min(index.frames.len() as u32 - 1);
        match index.decode_for_display(display_index) {
            Some(t) => self.select_frame(t),
            None => Task::none(),
        }
    }

    fn on_worker(&mut self, event: worker::Event) -> Task<Message> {
        match event {
            worker::Event::Ready(tx) => {
                let _ = tx.send(Command::SetWindow(self.settings.window()));
                self.worker = Some(tx);
                if let Some(path) = self.file.clone() {
                    self.open(path, None);
                }
            }
            worker::Event::IndexProgress { id, .. } | worker::Event::Index(id, _)
                if id != self.open_id =>
            {
                // From a stream opened before the latest Open.
            }
            worker::Event::IndexProgress {
                frames, fraction, ..
            } => {
                self.indexing = Some((frames, fraction));
            }
            worker::Event::Index(_, index) => {
                if index.complete {
                    self.indexing = None;
                }
                self.problems.read(&index);
                let n = index.frames.len();
                if self.index.is_some() {
                    // The index grew: keep the position, extend the
                    // per-frame state.
                    self.sweep.resize(n, None);
                    self.psnr_series.resize(n, None);
                    self.bits_series.resize(n, None);
                    self.sweep_total = self.sweep_total.max(n as u32);
                    self.index = Some(index);
                    return Task::none();
                }
                // First snapshot: the file is open. Reset sweep state.
                self.sweep = vec![None; n];
                self.sweep_done = 0;
                self.sweep_total = n as u32;
                self.matrix = ColorMatrix::from_coefficients(index.info.matrix_coefficients);
                self.index = Some(index);
                self.frame = None;
                self.zoom = Zoom::Fit;
                self.playback = Playback::Stopped;
                // Debug/testing hook: jump to a frame at startup.
                let start = std::env::var("STREAMLENS_START_FRAME")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                self.current = 0;
                self.update_capture(start);
                let task = self.select_frame(start);
                // Debug/testing hook: STREAMLENS_ZOOM=4 opens zoomed in.
                if let Some(z) = std::env::var("STREAMLENS_ZOOM")
                    .ok()
                    .and_then(|v| v.parse::<f32>().ok())
                {
                    self.zoom = Zoom::Manual(z);
                    self.effective_zoom = z;
                }
                // Debug/testing hook: STREAMLENS_PLAY=1 starts playback.
                if std::env::var("STREAMLENS_PLAY").as_deref() == Ok("1") {
                    self.start_play(false);
                }
                return task;
            }
            worker::Event::Frame(frame) => {
                log::debug!(
                    "frame {} arrived (current {})",
                    frame.decode_index,
                    self.current
                );
                // A frame from a previously opened stream can arrive after
                // Open; its index means nothing against the new file.
                if self
                    .index
                    .as_ref()
                    .is_none_or(|i| frame.decode_index as usize >= i.frames.len())
                {
                    return Task::none();
                }
                // During playback the worker drives the position; otherwise
                // only the frame we asked for is accepted (bursts of stale
                // deliveries arrive while stepping fast).
                if self.playback != Playback::Stopped {
                    self.current = frame.decode_index;
                } else if frame.decode_index != self.current {
                    return Task::none();
                }
                self.frame = Some(frame);
                self.frame_generation += 1;
                self.rebuild_segments();
                self.rebuild_stage_image();
            }
            worker::Event::Headers(idx, h) => {
                if idx == self.current {
                    self.headers.load(idx, h);
                    self.bytes.show_start();
                }
            }
            worker::Event::PlayEnded => {
                self.playback = Playback::Stopped;
                self.request_panel_data();
            }
            worker::Event::Sweep { done, total, batch } => {
                if total > self.sweep_total {
                    self.sweep_total = total;
                    self.sweep.resize(total as usize, None);
                }
                self.psnr_series.resize(self.sweep.len(), None);
                self.bits_series.resize(self.sweep.len(), None);
                for d in batch.problems.items {
                    self.problems
                        .add_once(d.severity, &d.message, d.decode_index);
                }
                for (decode_idx, sf) in batch.frames {
                    let i = decode_idx as usize;
                    if i < self.sweep.len() {
                        self.psnr_series[i] = sf.psnr_y;
                        self.bits_series[i] = Some((sf.bits_intra, sf.bits_inter, sf.bits_skip));
                        self.sweep[i] = Some(sf);
                    }
                }
                self.sweep_done = done;
            }
            worker::Event::Error(e) => {
                self.indexing = None;
                self.error = Some(e);
            }
        }
        Task::none()
    }

    fn open(&mut self, source: Source, start_ns: Option<i64>) {
        self.reset_stream_state();
        self.file = Some(source.clone());
        self.indexing = Some((0, None));
        self.open_id += 1;
        if let Some(tx) = &self.worker {
            let _ = tx.send(Command::Open {
                source,
                start_ns,
                id: self.open_id,
            });
        }
    }

    /// Clears everything derived from the current stream. Stale positions
    /// index out of bounds against a shorter file, and stale images or
    /// overlay geometry belong to the old resolution.
    fn reset_stream_state(&mut self) {
        self.index = None;
        self.frame = None;
        self.error = None;
        self.playback = Playback::Stopped;
        self.current = 0;
        self.hovered_bar = None;
        self.hovered_pixel = None;
        self.locked_pixel = None;
        self.headers.reset();
        self.bytes.reset();
        self.problems.reset();
        self.memory = None;
        self.stage_image = None;
        // Each stream has a session of its own.
        self.capture = Capture::default();
        self.segments = Arc::new(Vec::new());
        self.glyphs = Arc::new(Vec::new());
        self.sweep.clear();
        self.sweep_done = 0;
        self.sweep_total = 0;
        self.psnr_series.clear();
        self.bits_series.clear();
    }

    /// Captures what the stage, the overlays and Block Info show, and only
    /// that: then `refresh` is decoded again.
    fn update_capture(&mut self, refresh: u32) {
        let loop_filter = [Overlay::Deblocking, Overlay::Sao];
        let capture = Capture {
            stages: self.stage != Stage::Decoded,
            loop_filter: loop_filter.iter().any(|&o| self.overlays.is_on(o)),
            coefficients: self.show_coefficients,
        };
        if self.capture != capture {
            self.capture = capture;
            if let Some(tx) = &self.worker {
                let _ = tx.send(Command::SetCapture { capture, refresh });
            }
        }
    }

    pub(super) fn toggle_dock(&mut self, tab: DockTab) {
        let dock = self.panes.iter().find(|(_, p)| **p == Pane::Dock);
        match dock.map(|(pane, _)| *pane) {
            Some(pane) if self.dock == tab => {
                self.panes.close(pane);
            }
            Some(_) => {}
            None => {
                let Some((&any, _)) = self.panes.iter().next() else {
                    return;
                };
                let axis = pane_grid::Axis::Horizontal;
                let Some((dock, _)) = self.panes.split(axis, any, Pane::Dock) else {
                    return;
                };
                self.panes.move_to_edge(dock, pane_grid::Edge::Bottom);
                if let pane_grid::Node::Split { id, .. } = self.panes.layout() {
                    self.panes.resize(*id, 0.65);
                }
            }
        }
        self.dock = tab;
    }

    fn select_frame(&mut self, decode_index: u32) -> Task<Message> {
        if self.playback != Playback::Stopped {
            self.stop_play();
        }
        let Some(index) = &self.index else {
            return Task::none();
        };
        let clamped = decode_index.min(index.frames.len() as u32 - 1);
        self.current = clamped;
        self.request_frame(clamped);
        self.request_panel_data();
        Task::none()
    }

    /// Locks Block Info to the block at this pixel; a click on the locked
    /// block unlocks it.
    fn click_block(&mut self, x: u16, y: u16) {
        let block = |x, y| {
            let analysis = &self.frame.as_ref()?.analysis;
            analysis.cu_at(x, y).map(|cu| cu.rect)
        };
        let unlock = self
            .locked_pixel
            .is_some_and(|(lx, ly)| block(lx, ly) == block(x, y));
        self.locked_pixel = (!unlock).then_some((x, y));
        self.rebuild_segments();
    }

    fn rebuild_segments(&mut self) {
        // About as many as for the last picture: to grow a vector of this
        // size takes longer than to fill it.
        let capacity = |last: usize| last + last / 8;
        let mut segments = Vec::with_capacity(capacity(self.segments.len()));
        let mut glyphs = Vec::with_capacity(capacity(self.glyphs.len()));
        if let Some(frame) = &self.frame {
            overlays::build_segments(&frame.analysis, &self.overlays, &mut segments, &mut glyphs);
            if let Some(cu) = self
                .locked_pixel
                .and_then(|(x, y)| frame.analysis.cu_at(x, y))
            {
                overlays::push_lock_outline(cu.rect, &mut segments);
            }
        }
        self.segments = Arc::new(segments);
        self.glyphs = Arc::new(glyphs);
    }

    fn request_frame(&self, decode_index: u32) {
        if let Some(tx) = &self.worker {
            let _ = tx.send(Command::Frame(decode_index));
        }
    }

    /// The image the selected stage shows, before diff conversion.
    fn current_stage_planar(&self) -> Option<&streamlens_types::PlanarImage> {
        let frame = self.frame.as_ref()?;
        match self.stage {
            Stage::Decoded => Some(&frame.image),
            Stage::Predicted => frame.analysis.stages.predicted.as_deref(),
            Stage::Unfiltered => frame.analysis.stages.unfiltered.as_deref(),
            Stage::Residual => None, // converted in rebuild_stage_image
        }
    }

    /// Recomputes the displayed image for non-decoded stages / diff modes.
    fn rebuild_stage_image(&mut self) {
        self.stage_image = None;
        let Some(frame) = self.frame.as_ref() else {
            return;
        };

        let stages = &frame.analysis.stages;
        let base: Option<Arc<streamlens_types::PlanarImage>> = match self.stage {
            Stage::Decoded => None,
            Stage::Predicted => stages.predicted.clone(),
            Stage::Unfiltered => stages.unfiltered.clone(),
            Stage::Residual => stages
                .residual
                .as_ref()
                .map(|r| Arc::new(crate::stages::residual_to_planar(r, frame.image.bit_depth))),
        };

        // Difference against the memory frame (when set) or the decoded
        // output.
        let result = if self.diff != DiffMode::Off {
            let a: &streamlens_types::PlanarImage = base.as_deref().unwrap_or(&frame.image);
            let b: &streamlens_types::PlanarImage = self.memory.as_deref().unwrap_or(&frame.image);
            match self.diff {
                DiffMode::Subtraction => crate::stages::subtract(a, b),
                DiffMode::Temperature => crate::stages::temperature(a, b),
                DiffMode::Off => unreachable!(),
            }
            .map(Arc::new)
            .or(base)
        } else {
            base
        };

        self.stage_image = result;
    }

    /// Fetch data the visible panels need for the current frame.
    fn request_panel_data(&self) {
        let (Some(tx), Some(_)) = (&self.worker, &self.index) else {
            return;
        };
        let is_open = self.panes.iter().any(|(_, p)| *p == Pane::Dock);
        let bytes = is_open && self.dock == DockTab::Bytes;
        if (self.tab == Tab::Headers || bytes) && !self.headers.is_loaded(self.current) {
            let _ = tx.send(Command::Headers(self.current));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An app with an open 75-frame stream, and the commands it sends.
    fn app() -> (App, std::sync::mpsc::Receiver<Command>) {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/h264_prog.mp4");
        let (index, _) = streamlens_core::Indexer
            .index(std::path::Path::new(path), |_| {})
            .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let (mut app, _) = App::new();
        app.index = Some(Arc::new(index));
        app.worker = Some(tx);
        (app, rx)
    }

    #[test]
    fn captures_only_what_is_shown() {
        let (mut app, rx) = app();
        let captured = |rx: &std::sync::mpsc::Receiver<Command>| match rx.try_recv().ok()? {
            Command::SetCapture { capture, .. } => {
                Some([capture.stages, capture.loop_filter, capture.coefficients])
            }
            other => panic!("{other:?}"),
        };
        let deblocking = Message::ToggleOverlay(Overlay::Deblocking);
        let _ = app.update(Message::ToggleOverlay(Overlay::Partitions));
        assert_eq!(captured(&rx), None);
        let _ = app.update(deblocking.clone());
        assert_eq!(captured(&rx), Some([false, true, false]));
        let _ = app.update(Message::ToggleOverlay(Overlay::Sao));
        assert_eq!(captured(&rx), None);
        let _ = app.update(Message::SetStage(Stage::Residual));
        assert_eq!(captured(&rx), Some([true, true, false]));
        let _ = app.update(Message::ToggleCoefficients);
        assert_eq!(captured(&rx), Some([true, true, true]));

        // The session of the next stream starts without any.
        app.reset_stream_state();
        app.update_capture(0);
        assert_eq!(captured(&rx), Some([true, true, true]));
        let _ = app.update(Message::ToggleOverlay(Overlay::Sao));
        let _ = app.update(deblocking);
        assert_eq!(captured(&rx), Some([true, false, true]));
    }

    #[test]
    fn the_dock_opens_and_closes() {
        let (mut app, _rx) = app();
        let docks = |app: &App| app.panes.iter().filter(|(_, p)| **p == Pane::Dock).count();
        assert_eq!(docks(&app), 0);
        app.toggle_dock(DockTab::Errors);
        assert_eq!((docks(&app), app.panes.len()), (1, 4));
        app.toggle_dock(DockTab::Errors);
        assert_eq!((docks(&app), app.panes.len()), (0, 3));
    }

    #[test]
    fn headers_load_when_playback_stops() {
        let requested = |rx: &std::sync::mpsc::Receiver<Command>| {
            rx.try_iter()
                .filter_map(|c| match c {
                    Command::Headers(i) => Some(i),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let (mut app, rx) = app();
        app.tab = Tab::Headers;
        app.headers.load(0, Arc::default());
        app.playback = Playback::Playing;
        app.current = 5;
        app.pause();
        assert_eq!(requested(&rx), [5]);

        app.playback = Playback::Playing;
        app.current = 74;
        let _ = app.on_worker(worker::Event::PlayEnded);
        assert_eq!(requested(&rx), [74]);
    }

    #[test]
    fn bytes_and_headers_mark_the_same_field() {
        use panels::{bytes, headers};
        let (mut app, rx) = app();
        let _ = app.update(Message::ToggleDock(DockTab::Bytes));
        assert!(matches!(rx.try_recv(), Ok(Command::Headers(0))));
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/h264_prog.mp4");
        let mut session =
            streamlens_core::Session::open(std::path::Path::new(path), |_| {}).unwrap();
        let au = Arc::new(session.headers(0).unwrap());
        let _ = app.on_worker(worker::Event::Headers(0, au.clone()));
        let name = |app: &App| {
            let (nal, path) = app.headers.selected()?;
            Some((nal, au.nals[nal].field(path)?.name.clone()))
        };

        // Byte 13 of the SPS is an emulation prevention byte in the middle
        // of num_units_in_tick.
        for (byte, field) in [(12, true), (13, false), (14, true)] {
            let _ = app.update(Message::Bytes(bytes::Message::Byte(byte)));
            let field = field.then(|| (0, "num_units_in_tick".to_string()));
            assert_eq!(name(&app), field, "byte {byte}");
        }

        // A field of the slice: the panel goes to that NAL and marks it.
        let slice = au.nals.iter().position(|n| n.is_vcl).unwrap();
        let path = [vec![slice], au.nals[slice].field_at(3).unwrap()].concat();
        let _ = app.update(Message::Headers(headers::Message::Select(path.clone())));
        let marked = name(&app);
        assert!(marked.is_some());
        let _ = app.update(Message::Bytes(bytes::Message::Byte(3)));
        assert_eq!(name(&app), marked);

        let _ = app.update(Message::Bytes(bytes::Message::Nal(0)));
        assert_eq!(name(&app), None);
    }

    #[test]
    fn a_click_locks_the_block_until_it_is_released() {
        let (mut app, _rx) = app();
        let mut session = streamlens_core::Session::open(
            std::path::Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../fixtures/h264_prog.mp4"
            )),
            |_| {},
        )
        .unwrap();
        let _ = app.on_worker(worker::Event::Frame(session.frame(0).unwrap()));
        let click = |app: &mut App, x, y| {
            app.click_block(x, y);
            app.locked_pixel
        };

        // The lock draws its outline, survives a step to another frame,
        // and moves to another block on a click there.
        let outline = {
            assert!(app.segments.is_empty());
            assert_eq!(click(&mut app, 40, 40), Some((40, 40)));
            app.segments.len()
        };
        assert!(outline > 0);
        let _ = app.select_frame(1);
        let _ = app.on_worker(worker::Event::Frame(session.frame(1).unwrap()));
        assert_eq!(app.locked_pixel, Some((40, 40)));
        assert_eq!(app.segments.len(), outline);
        assert_eq!(click(&mut app, 250, 200), Some((250, 200)));

        // A second click anywhere in the locked macroblock unlocks it.
        assert_eq!(click(&mut app, 241, 193), None);
        assert!(app.segments.is_empty());
    }
}
