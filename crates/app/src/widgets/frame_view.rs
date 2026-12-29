//! The video frame view: a shader widget drawing the decoded picture with
//! zoom/pan and instanced analysis overlays.
//!
//! Zoom/pan state lives in the app (so toolbar buttons and shortcuts can
//! drive it); the widget publishes view changes from mouse interaction.

use std::sync::Arc;

use iced::mouse;
use iced::wgpu;
use iced::widget::shader::{self, Viewport};
use iced::{Event, Rectangle};
use streamlens_core::DecodedFrame;

use super::overlays::{Glyph, Segment};

/// Zoom limits: 12.5%–800%.
pub const MIN_ZOOM: f32 = 0.125;
pub const MAX_ZOOM: f32 = 8.0;

/// Zoom mode owned by the app.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Zoom {
    /// Fit the frame to the widget, centered.
    #[default]
    Fit,
    /// Fixed scale with an explicit pan center (image pixel at view center).
    Manual(f32),
}

/// Which plane(s) to display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelMode {
    #[default]
    Color,
    Y,
    U,
    V,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorMatrix {
    Bt601,
    #[default]
    Bt709,
    Bt2020,
    /// No conversion: the planes are G, B and R.
    Rgb,
}

impl ColorMatrix {
    /// From matrix_coefficients (H.273 table 4). Streams that do not declare
    /// a matrix, or one without a conversion here, get BT.709.
    pub fn from_coefficients(code: Option<u8>) -> Self {
        match code {
            Some(0) => Self::Rgb,
            Some(5 | 6) => Self::Bt601,
            Some(9) => Self::Bt2020,
            _ => Self::Bt709,
        }
    }
}

/// Offset and scale of luma, then of chroma, that turn normalized samples
/// into 0..1 and -0.5..0.5 (H.273 equations 20 to 31).
fn sample_range(bit_depth: u8, full_range: bool) -> [f32; 4] {
    let max = ((1u32 << bit_depth) - 1) as f32;
    let unit = (1u32 << (bit_depth - 8)) as f32;
    let center = 128.0 * unit / max;
    if full_range {
        [0.0, 1.0, center, 1.0]
    } else {
        let scale = |steps: f32| max / (steps * unit);
        [16.0 * unit / max, scale(219.0), center, scale(224.0)]
    }
}

pub struct FrameView<'a> {
    pub frame: Option<&'a Arc<DecodedFrame>>,
    /// Replaces the decoded image (reconstruction stages, diff modes).
    pub override_image: Option<&'a Arc<streamlens_types::PlanarImage>>,
    /// When false, the widget neither publishes interactions nor reacts to
    /// the mouse (Block Presenter magnifier).
    pub interactive: bool,
    /// Distinct id per on-screen frame view. iced keeps one pipeline object
    /// per primitive type, so simultaneous views (video pane + block
    /// magnifier) must key their uniforms by instance or the last-prepared
    /// view's transform would drive every draw. Everything else is uploaded
    /// once: all views show the same picture and overlays.
    pub instance: u64,
    /// Monotonic id so the pipeline knows when to re-upload textures; must
    /// change when the displayed image (frame OR stage/diff) changes.
    pub frame_generation: u64,
    pub zoom: Zoom,
    /// Image pixel shown at the view center (Manual mode).
    pub center: (f32, f32),
    pub channel: ChannelMode,
    pub matrix: ColorMatrix,
    pub full_range: bool,
    /// Overlay geometry, cached per frame by the app (zoom-independent;
    /// stroke width scales in the shader).
    pub segments: &'a Arc<Vec<Segment>>,
    /// Per-block value text sprites (same caching as segments).
    pub glyphs: &'a Arc<Vec<Glyph>>,
}

/// How far (px) the cursor may move between press and release of a click;
/// beyond that the press becomes a pan.
const CLICK_SLOP: f32 = 4.0;

/// A held mouse button.
#[derive(Debug, Clone, Copy)]
struct Drag {
    /// Cursor position the picture was last moved to.
    last: (f32, f32),
    /// The left button is down and has not moved past [`CLICK_SLOP`] yet.
    click: bool,
}

/// Widget-internal state: only the transient drag.
#[derive(Debug, Default)]
pub struct ViewState {
    drag: Option<Drag>,
    /// Last effective zoom reported to the app.
    reported_zoom: f32,
}

/// Messages the frame view publishes.
#[derive(Debug, Clone)]
pub enum Interaction {
    /// Cursor moved over an image pixel (hover inspector).
    Hover(u16, u16),
    /// Click locked a block at this pixel.
    Select(u16, u16),
    /// Mouse interaction changed the view (switches app to Manual).
    SetView { zoom: f32, center: (f32, f32) },
    /// Current effective zoom (so toolbar buttons know where they start).
    EffectiveZoom(f32),
}

/// Effective zoom and pan center for the given frame/bounds.
pub fn effective_view(
    zoom: Zoom,
    center: (f32, f32),
    image: (f32, f32),
    bounds: (f32, f32),
) -> (f32, (f32, f32)) {
    let (iw, ih) = image;
    let (bw, bh) = bounds;
    match zoom {
        Zoom::Fit => {
            let z = (bw / iw).min(bh / ih).clamp(MIN_ZOOM, MAX_ZOOM);
            (z, (iw / 2.0, ih / 2.0))
        }
        Zoom::Manual(z) => (z, clamp_center(center, z, image, bounds)),
    }
}

/// Keeps the image on screen: axes smaller than the view stay centered,
/// larger ones cannot pan past their edges.
pub fn clamp_center(
    center: (f32, f32),
    zoom: f32,
    image: (f32, f32),
    bounds: (f32, f32),
) -> (f32, f32) {
    let clamp_axis = |c: f32, dim: f32, view: f32| {
        let half = view / (2.0 * zoom);
        if dim <= view / zoom {
            dim / 2.0
        } else {
            c.clamp(half, dim - half)
        }
    };
    (
        clamp_axis(center.0, image.0, bounds.0),
        clamp_axis(center.1, image.1, bounds.1),
    )
}

impl<Message> shader::Program<Message> for FrameView<'_>
where
    Message: From<Interaction> + 'static,
{
    type State = ViewState;
    type Primitive = FramePrimitive;

    fn update(
        &self,
        state: &mut Self::State,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<shader::Action<Message>> {
        if !self.interactive {
            return None;
        }
        let frame = self.frame?;
        let image = (frame.image.width as f32, frame.image.height as f32);
        let view = (bounds.width, bounds.height);
        let (zoom, center) = effective_view(self.zoom, self.center, image, view);

        // Keep the app's idea of the effective zoom fresh (any event will
        // do; mouse traffic is plentiful).
        if (state.reported_zoom - zoom).abs() > 1e-4 {
            state.reported_zoom = zoom;
            return Some(shader::Action::publish(
                Interaction::EffectiveZoom(zoom).into(),
            ));
        }

        match event {
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let pos = cursor.position_in(bounds)?;
                let scroll = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 40.0,
                };
                let factor = (1.0 + scroll * 0.15).clamp(0.5, 2.0);
                let new_zoom = (zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                // Keep the image point under the cursor stationary.
                let (px, py) = widget_to_image(zoom, center, bounds, (pos.x, pos.y));
                let k = zoom / new_zoom;
                let new_center = clamp_center(
                    (px - (px - center.0) * k, py - (py - center.1) * k),
                    new_zoom,
                    image,
                    view,
                );
                Some(shader::Action::publish(
                    Interaction::SetView {
                        zoom: new_zoom,
                        center: new_center,
                    }
                    .into(),
                ))
            }
            Event::Mouse(mouse::Event::ButtonPressed(
                button @ (mouse::Button::Left | mouse::Button::Middle),
            )) => {
                let pos = cursor.position_in(bounds)?;
                state.drag = Some(Drag {
                    last: (pos.x, pos.y),
                    click: *button == mouse::Button::Left,
                });
                Some(shader::Action::capture())
            }
            Event::Mouse(mouse::Event::ButtonReleased(
                mouse::Button::Left | mouse::Button::Middle,
            )) => {
                let drag = state.drag.take().filter(|d| d.click)?;
                let (px, py) = widget_to_image(zoom, center, bounds, drag.last);
                if px >= 0.0 && py >= 0.0 && px < image.0 && py < image.1 {
                    return Some(shader::Action::publish(
                        Interaction::Select(px as u16, py as u16).into(),
                    ));
                }
                None
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let pos = cursor.position_in(bounds)?;
                let pan = state.drag.filter(|d| {
                    !d.click || (pos.x - d.last.0).hypot(pos.y - d.last.1) > CLICK_SLOP
                });
                if let Some(Drag { last: (lx, ly), .. }) = pan {
                    let new_center = clamp_center(
                        (
                            center.0 - (pos.x - lx) / zoom,
                            center.1 - (pos.y - ly) / zoom,
                        ),
                        zoom,
                        image,
                        view,
                    );
                    state.drag = Some(Drag {
                        last: (pos.x, pos.y),
                        click: false,
                    });
                    // A picture that is fully visible does not move, and
                    // must not leave Fit mode.
                    if (new_center.0 - center.0).hypot(new_center.1 - center.1) < 0.01 {
                        return None;
                    }
                    return Some(shader::Action::publish(
                        Interaction::SetView {
                            zoom,
                            center: new_center,
                        }
                        .into(),
                    ));
                }
                let (px, py) = widget_to_image(zoom, center, bounds, (pos.x, pos.y));
                if px >= 0.0 && py >= 0.0 && px < image.0 && py < image.1 {
                    return Some(shader::Action::publish(
                        Interaction::Hover(px as u16, py as u16).into(),
                    ));
                }
                None
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: mouse::Cursor,
        bounds: Rectangle,
    ) -> FramePrimitive {
        let mut zoom = 1.0;
        let mut center = (0.0, 0.0);
        if let Some(frame) = self.frame {
            let image = (frame.image.width as f32, frame.image.height as f32);
            (zoom, center) =
                effective_view(self.zoom, self.center, image, (bounds.width, bounds.height));
        }
        FramePrimitive {
            frame: self.frame.cloned(),
            override_image: self.override_image.cloned(),
            generation: self.frame_generation,
            instance: self.instance,
            zoom,
            center,
            bounds_size: (bounds.width, bounds.height),
            channel: self.channel,
            matrix: self.matrix,
            full_range: self.full_range,
            segments: self.segments.clone(),
            glyphs: self.glyphs.clone(),
        }
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        // Non-interactive views (block magnifier) keep the normal cursor.
        if !self.interactive {
            return mouse::Interaction::default();
        }
        if state.drag.is_some_and(|d| !d.click) {
            return mouse::Interaction::Grabbing;
        }
        // Crosshair only over the picture itself; letterboxing around it
        // is not inspectable and keeps the default cursor.
        let over_image = self.frame.is_some_and(|frame| {
            let Some(pos) = cursor.position_in(bounds) else {
                return false;
            };
            let image = (frame.image.width as f32, frame.image.height as f32);
            let (zoom, center) =
                effective_view(self.zoom, self.center, image, (bounds.width, bounds.height));
            let (px, py) = widget_to_image(zoom, center, bounds, (pos.x, pos.y));
            px >= 0.0 && py >= 0.0 && px < image.0 && py < image.1
        });
        if over_image {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::default()
        }
    }
}

fn widget_to_image(zoom: f32, center: (f32, f32), bounds: Rectangle, p: (f32, f32)) -> (f32, f32) {
    (
        center.0 + (p.0 - bounds.width / 2.0) / zoom,
        center.1 + (p.1 - bounds.height / 2.0) / zoom,
    )
}

/// Everything needed to render one frame; produced per draw.
#[derive(Debug)]
pub struct FramePrimitive {
    frame: Option<Arc<DecodedFrame>>,
    override_image: Option<Arc<streamlens_types::PlanarImage>>,
    generation: u64,
    instance: u64,
    zoom: f32,
    center: (f32, f32),
    bounds_size: (f32, f32),
    channel: ChannelMode,
    matrix: ColorMatrix,
    full_range: bool,
    segments: Arc<Vec<Segment>>,
    glyphs: Arc<Vec<Glyph>>,
}

impl shader::Primitive for FramePrimitive {
    type Pipeline = pipeline::FramePipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _bounds: &Rectangle,
        _viewport: &Viewport,
    ) {
        let Some(frame) = &self.frame else { return };
        let image: &streamlens_types::PlanarImage =
            self.override_image.as_deref().unwrap_or(&frame.image);

        pipeline.upload_frame(device, queue, image, self.generation);
        pipeline.upload_overlays(device, queue, &self.segments, &self.glyphs);

        // Image → widget-normalized transform.
        let (bw, bh) = self.bounds_size;
        let (iw, ih) = (image.width as f32, image.height as f32);
        let scale = (self.zoom / bw, self.zoom / bh);
        let offset = (
            0.5 - self.center.0 * self.zoom / bw,
            0.5 - self.center.1 * self.zoom / bh,
        );
        // Weights that rebuild a normalized sample from the texture's R and G
        // channels (see `upload_frame`): 8-bit is R alone; deeper samples
        // are the little-endian u16 split over R (low) and G (high byte).
        let (lo_weight, hi_weight) = if image.bit_depth > 8 {
            let max = ((1 << image.bit_depth) - 1) as f32;
            (255.0 / max, 65280.0 / max)
        } else {
            (1.0, 0.0)
        };
        pipeline.view_mut(device, self.instance).upload(
            queue,
            [iw * scale.0, ih * scale.1, offset.0, offset.1],
            [
                match self.matrix {
                    ColorMatrix::Bt601 => 0.0,
                    ColorMatrix::Bt709 => 1.0,
                    ColorMatrix::Bt2020 => 2.0,
                    ColorMatrix::Rgb => 3.0,
                },
                lo_weight,
                match self.channel {
                    ChannelMode::Color => 0.0,
                    ChannelMode::Y => 1.0,
                    ChannelMode::U => 2.0,
                    ChannelMode::V => 3.0,
                },
                hi_weight,
            ],
            sample_range(image.bit_depth, self.full_range),
            [scale.0, scale.1, offset.0, offset.1],
            [(1.0 / self.zoom).clamp(0.05, 4.0), self.zoom, 0.0, 0.0],
        );
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        if self.frame.is_some() {
            pipeline.draw(self.instance, render_pass);
        }
        true
    }
}

mod pipeline {
    use std::borrow::Cow;
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;
    use streamlens_types::{PlanarImage, Subsampling};

    /// iced stores one pipeline object per primitive type, shared by every
    /// frame-view widget on screen. The views show the same picture and
    /// overlays; only the uniforms are keyed per widget instance.
    pub struct FramePipeline {
        frame_pipeline: wgpu::RenderPipeline,
        overlay_pipeline: wgpu::RenderPipeline,
        glyph_pipeline: wgpu::RenderPipeline,
        sampler: wgpu::Sampler,
        atlas_view: wgpu::TextureView,
        atlas_sampler: wgpu::Sampler,
        picture: Option<Picture>,
        staging: Staging,
        segments: Instances<Segment>,
        glyphs: Instances<Glyph>,
        views: HashMap<u64, View>,
    }

    /// Mapped memory for uploads. `Queue::write_texture` and `write_buffer`
    /// allocate it anew for each write, which takes longer than the copy.
    #[derive(Default)]
    struct Staging {
        /// Buffers that the GPU has read, mapped again.
        free: Arc<Mutex<Vec<wgpu::Buffer>>>,
    }

    impl Staging {
        /// Lets `fill` write `size` bytes and `copy` record where they go.
        fn upload(
            &self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            size: usize,
            fill: impl FnOnce(&mut [u8]),
            copy: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::Buffer),
        ) {
            let size = size as u64;
            // Buffers that are too small go away here.
            let free = std::mem::take(&mut *self.free.lock().unwrap());
            let mut free = free.into_iter().filter(|b| b.size() >= size);
            let buffer = free.next().unwrap_or_else(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("staging"),
                    size: size.next_power_of_two(),
                    usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                })
            });
            self.free.lock().unwrap().extend(free);
            fill(&mut buffer.get_mapped_range_mut(..size));
            buffer.unmap();
            let mut encoder = device.create_command_encoder(&Default::default());
            copy(&mut encoder, &buffer);
            queue.submit([encoder.finish()]);
            let free = self.free.clone();
            let mapped = buffer.clone();
            buffer.map_async(wgpu::MapMode::Write, .., move |result| {
                if result.is_ok() {
                    free.lock().unwrap().push(mapped);
                }
            });
        }
    }

    struct Picture {
        planes: [wgpu::Texture; 3],
        dims: (u32, u32, u8, Subsampling),
        bind_group: wgpu::BindGroup,
        generation: u64,
    }

    /// Per-instance vertex data, uploaded again only when it changes.
    struct Instances<T> {
        buffer: Option<wgpu::Buffer>,
        capacity: usize,
        uploaded: Arc<Vec<T>>,
        staging: Staging,
    }

    /// Per-widget GPU resources.
    pub struct View {
        uniforms: wgpu::Buffer,
        overlay_uniforms: wgpu::Buffer,
        frame_bind_group: wgpu::BindGroup,
        overlay_bind_group: wgpu::BindGroup,
        glyph_bind_group: wgpu::BindGroup,
    }

    impl<T> Default for Instances<T> {
        fn default() -> Self {
            Self {
                buffer: None,
                capacity: 0,
                uploaded: Arc::default(),
                staging: Staging::default(),
            }
        }
    }

    impl<T> Instances<T> {
        fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &Arc<Vec<T>>) {
            if Arc::ptr_eq(&self.uploaded, data) {
                return;
            }
            self.uploaded = data.clone();
            if data.is_empty() {
                return;
            }
            if data.len() > self.capacity {
                self.capacity = data.len().next_power_of_two();
                self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("overlay instances"),
                    size: (self.capacity * std::mem::size_of::<T>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            let buffer = self.buffer.as_ref().expect("allocated above");
            // SAFETY: segments and glyphs are #[repr(C)] with only f32 fields.
            let bytes = unsafe {
                std::slice::from_raw_parts(data.as_ptr().cast(), std::mem::size_of_val(&data[..]))
            };
            self.staging.upload(
                device,
                queue,
                bytes.len(),
                |memory| memory.copy_from_slice(bytes),
                |encoder, staging| {
                    encoder.copy_buffer_to_buffer(staging, 0, buffer, 0, bytes.len() as u64);
                },
            );
        }

        fn draw(
            &self,
            pass: &mut wgpu::RenderPass<'_>,
            pipeline: &wgpu::RenderPipeline,
            bind_group: &wgpu::BindGroup,
        ) {
            let Some(buffer) = self.buffer.as_ref().filter(|_| !self.uploaded.is_empty()) else {
                return;
            };
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind_group, &[]);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..self.uploaded.len() as u32);
        }
    }

    impl shader::Pipeline for FramePipeline {
        fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
            let frame_shader = device.create_shader_module(wgpu::include_wgsl!("frame_view.wgsl"));
            let overlay_shader = device.create_shader_module(wgpu::include_wgsl!("overlay.wgsl"));

            let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("frame sampler"),
                mag_filter: wgpu::FilterMode::Nearest,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            });

            let picture_layout = picture_bind_group_layout(device);
            let uniform_layout = uniform_bind_group_layout(device);
            let frame_pipeline_layout =
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("frame pipeline layout"),
                    bind_group_layouts: &[&picture_layout, &uniform_layout],
                    push_constant_ranges: &[],
                });
            let frame_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("frame pipeline"),
                layout: Some(&frame_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &frame_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &frame_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });

            let overlay_pipeline_layout =
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("overlay pipeline layout"),
                    bind_group_layouts: &[&uniform_layout],
                    push_constant_ranges: &[],
                });
            let overlay_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("overlay pipeline"),
                layout: Some(&overlay_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &overlay_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Segment>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x4, // seg
                            1 => Float32,   // width
                            2 => Float32,   // stroke flag
                            3 => Float32x4, // color
                        ],
                    }],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &overlay_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });

            // Digit atlas + glyph pipeline (per-block value text).
            let glyph_shader = device.create_shader_module(wgpu::include_wgsl!("glyphs.wgsl"));
            let atlas = build_digit_atlas(device, queue);
            let atlas_view = atlas.create_view(&Default::default());
            let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("glyph sampler"),
                mag_filter: wgpu::FilterMode::Nearest,
                min_filter: wgpu::FilterMode::Nearest,
                ..Default::default()
            });
            let glyph_layout = glyph_bind_group_layout(device);
            let glyph_pipeline_layout =
                device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("glyph pipeline layout"),
                    bind_group_layouts: &[&glyph_layout],
                    push_constant_ranges: &[],
                });
            let glyph_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("glyph pipeline"),
                layout: Some(&glyph_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &glyph_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Glyph>() as u64,
                        step_mode: wgpu::VertexStepMode::Instance,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x2, // pos
                            1 => Float32x2, // size
                            2 => Float32,   // glyph
                            3 => Float32,   // _pad
                            4 => Float32x4, // color
                        ],
                    }],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &glyph_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });

            Self {
                frame_pipeline,
                overlay_pipeline,
                glyph_pipeline,
                sampler,
                atlas_view,
                atlas_sampler,
                picture: None,
                staging: Staging::default(),
                segments: Instances::default(),
                glyphs: Instances::default(),
                views: HashMap::new(),
            }
        }
    }

    impl FramePipeline {
        pub fn view_mut(&mut self, device: &wgpu::Device, id: u64) -> &mut View {
            let new = || View::new(device, &self.atlas_view, &self.atlas_sampler);
            self.views.entry(id).or_insert_with(new)
        }

        pub fn upload_frame(
            &mut self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            img: &PlanarImage,
            generation: u64,
        ) {
            if self.picture.as_ref().map(|p| p.generation) == Some(generation) {
                return;
            }
            let dims = (img.width, img.height, img.bit_depth, img.subsampling);
            let needs_alloc = self.picture.as_ref().is_none_or(|p| p.dims != dims);
            if needs_alloc {
                // R16Unorm needs TEXTURE_FORMAT_16BIT_NORM, which iced does
                // not request; RG8Unorm takes the same little-endian u16
                // bytes and stays filterable. The shader recombines the
                // bytes (bilinear filtering is linear, so per-byte filtering
                // sums to the filtered sample).
                let format = if img.bit_depth > 8 {
                    wgpu::TextureFormat::Rg8Unorm
                } else {
                    wgpu::TextureFormat::R8Unorm
                };
                let make = |w: u32, h: u32| {
                    device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("plane"),
                        size: wgpu::Extent3d {
                            width: w.max(1),
                            height: h.max(1),
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    })
                };
                let (cw, ch) = img.plane_dims(1);
                let planes = [make(img.width, img.height), make(cw, ch), make(cw, ch)];
                let views = planes
                    .each_ref()
                    .map(|t| t.create_view(&Default::default()));
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("picture bind group"),
                    layout: &picture_bind_group_layout(device),
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&views[0]),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(&views[1]),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::TextureView(&views[2]),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                });
                self.picture = Some(Picture {
                    planes,
                    dims,
                    bind_group,
                    generation,
                });
            }

            let picture = self.picture.as_mut().expect("allocated above");
            let planes = [0, 1, 2].map(|i| PlaneUpload::new(img, i));
            let start = |i: usize| planes[..i].iter().map(PlaneUpload::size).sum::<usize>();
            self.staging.upload(
                device,
                queue,
                start(3),
                |mut memory| {
                    for plane in &planes {
                        memory = plane.fill(memory);
                    }
                },
                |encoder, staging| {
                    for (i, (plane, texture)) in planes.iter().zip(&picture.planes).enumerate() {
                        plane.copy(encoder, staging, start(i) as u64, texture);
                    }
                },
            );
            picture.generation = generation;
        }

        pub fn upload_overlays(
            &mut self,
            device: &wgpu::Device,
            queue: &wgpu::Queue,
            segments: &Arc<Vec<Segment>>,
            glyphs: &Arc<Vec<Glyph>>,
        ) {
            self.segments.upload(device, queue, segments);
            self.glyphs.upload(device, queue, glyphs);
        }

        pub fn draw(&self, view: u64, pass: &mut wgpu::RenderPass<'_>) {
            let (Some(view), Some(picture)) = (self.views.get(&view), &self.picture) else {
                return;
            };
            pass.set_pipeline(&self.frame_pipeline);
            pass.set_bind_group(0, &picture.bind_group, &[]);
            pass.set_bind_group(1, &view.frame_bind_group, &[]);
            pass.draw(0..4, 0..1);
            self.segments
                .draw(pass, &self.overlay_pipeline, &view.overlay_bind_group);
            self.glyphs
                .draw(pass, &self.glyph_pipeline, &view.glyph_bind_group);
        }
    }

    impl View {
        fn new(
            device: &wgpu::Device,
            atlas_view: &wgpu::TextureView,
            atlas_sampler: &wgpu::Sampler,
        ) -> Self {
            let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("frame uniforms"),
                size: 48,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let overlay_uniforms = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("overlay uniforms"),
                size: 32,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let uniform_bind_group = |buffer: &wgpu::Buffer| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("uniform bind group"),
                    layout: &uniform_bind_group_layout(device),
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buffer.as_entire_binding(),
                    }],
                })
            };
            let glyph_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("glyph bind group"),
                layout: &glyph_bind_group_layout(device),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: overlay_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(atlas_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(atlas_sampler),
                    },
                ],
            });
            Self {
                frame_bind_group: uniform_bind_group(&uniforms),
                overlay_bind_group: uniform_bind_group(&overlay_uniforms),
                glyph_bind_group,
                uniforms,
                overlay_uniforms,
            }
        }

        pub fn upload(
            &self,
            queue: &wgpu::Queue,
            transform: [f32; 4],
            params: [f32; 4],
            range: [f32; 4],
            overlay_transform: [f32; 4],
            overlay_params: [f32; 4],
        ) {
            let mut data = [0u8; 48];
            data[..16].copy_from_slice(bytemuck_cast(&transform));
            data[16..32].copy_from_slice(bytemuck_cast(&params));
            data[32..].copy_from_slice(bytemuck_cast(&range));
            queue.write_buffer(&self.uniforms, 0, &data);
            let mut odata = [0u8; 32];
            odata[..16].copy_from_slice(bytemuck_cast(&overlay_transform));
            odata[16..].copy_from_slice(bytemuck_cast(&overlay_params));
            queue.write_buffer(&self.overlay_uniforms, 0, &odata);
        }
    }

    fn uniform_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("uniform bind group layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        })
    }

    fn glyph_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glyph bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        })
    }

    fn picture_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("picture bind group layout"),
            entries: &[
                texture(0),
                texture(1),
                texture(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        })
    }

    /// One plane on its way into a texture. The rows in the staging buffer
    /// are aligned as `copy_buffer_to_texture` requires.
    struct PlaneUpload<'a> {
        data: Cow<'a, [u8]>,
        row_bytes: usize,
        stride: usize,
        dims: (u32, u32),
    }

    impl<'a> PlaneUpload<'a> {
        fn new(img: &'a PlanarImage, plane: usize) -> Self {
            // 4:0:0 has no chroma: one neutral sample, or the picture is green.
            let bytes_per_sample = img.bytes_per_sample() as usize;
            let neutral = (1u16 << (img.bit_depth - 1)).to_le_bytes();
            let (data, dims) = match img.planes.get(plane) {
                Some(data) => (Cow::from(data), img.plane_dims(plane)),
                None => (neutral[..bytes_per_sample].to_vec().into(), (1, 1)),
            };
            let row_bytes = dims.0 as usize * bytes_per_sample;
            Self {
                data,
                row_bytes,
                stride: row_bytes.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize),
                dims,
            }
        }

        fn size(&self) -> usize {
            self.stride * self.dims.1 as usize
        }

        /// Writes the rows and returns the memory after them.
        fn fill<'m>(&self, memory: &'m mut [u8]) -> &'m mut [u8] {
            let (own, rest) = memory.split_at_mut(self.size());
            let rows = self.data.chunks_exact(self.row_bytes);
            for (to, from) in own.chunks_exact_mut(self.stride).zip(rows) {
                to[..self.row_bytes].copy_from_slice(from);
            }
            rest
        }

        fn copy(
            &self,
            encoder: &mut wgpu::CommandEncoder,
            staging: &wgpu::Buffer,
            offset: u64,
            texture: &wgpu::Texture,
        ) {
            let layout = wgpu::TexelCopyBufferLayout {
                offset,
                bytes_per_row: Some(self.stride as u32),
                rows_per_image: None,
            };
            let source = wgpu::TexelCopyBufferInfo {
                buffer: staging,
                layout,
            };
            let size = wgpu::Extent3d {
                width: self.dims.0,
                height: self.dims.1,
                depth_or_array_layers: 1,
            };
            encoder.copy_buffer_to_texture(source, texture.as_image_copy(), size);
        }
    }

    fn bytemuck_cast(v: &[f32; 4]) -> &[u8] {
        // f32 slices are always safely viewable as bytes.
        unsafe { std::slice::from_raw_parts(v.as_ptr().cast(), 16) }
    }

    /// 5x7 bitmap font strip for '0'-'9' and '-' (row bits, MSB = left).
    const DIGIT_FONT: [[u8; 7]; 11] = [
        [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E], // 0
        [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E], // 1
        [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F], // 2
        [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E], // 3
        [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02], // 4
        [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E], // 5
        [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E], // 6
        [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08], // 7
        [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E], // 8
        [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C], // 9
        [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00], // -
    ];

    fn build_digit_atlas(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::Texture {
        let (gw, gh, n) = (5u32, 7u32, DIGIT_FONT.len() as u32);
        let mut pixels = vec![0u8; (gw * n * gh) as usize];
        for (g, rows) in DIGIT_FONT.iter().enumerate() {
            for (y, row) in rows.iter().enumerate() {
                for x in 0..gw {
                    if row >> (gw - 1 - x) & 1 != 0 {
                        pixels[y * (gw * n) as usize + g * gw as usize + x as usize] = 0xFF;
                    }
                }
            }
        }
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("digit atlas"),
            size: wgpu::Extent3d {
                width: gw * n,
                height: gh,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(gw * n),
                rows_per_image: Some(gh),
            },
            wgpu::Extent3d {
                width: gw * n,
                height: gh,
                depth_or_array_layers: 1,
            },
        );
        tex
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::shader::Program;
    use iced::{Point, Size};
    use streamlens_types::{Codec, FrameAnalysis, PlanarImage, StagePlanes, Subsampling};

    /// Sends mouse events to a 320x240 picture in a 320x240 view and
    /// applies the published views, like the app does.
    struct Mouse {
        frame: Arc<DecodedFrame>,
        zoom: Zoom,
        center: (f32, f32),
        state: ViewState,
    }

    impl Mouse {
        fn new(zoom: Zoom) -> Self {
            let (width, height) = (320, 240);
            let frame = DecodedFrame {
                decode_index: 0,
                image: PlanarImage {
                    width,
                    height,
                    bit_depth: 8,
                    subsampling: Subsampling::Cs420,
                    planes: Vec::new(),
                },
                analysis: Arc::new(FrameAnalysis {
                    codec: Codec::H264,
                    width,
                    height,
                    crop_x: 0,
                    crop_y: 0,
                    superblock_size: 16,
                    poc: 0,
                    superblocks: Vec::new(),
                    cus: Vec::new(),
                    pus: Vec::new(),
                    tus: Vec::new(),
                    stages_supported: true,
                    stages: StagePlanes::default(),
                    loop_filter: None,
                    coefficients: None,
                }),
                is_damaged: false,
            };
            let mut mouse = Self {
                frame: Arc::new(frame),
                zoom,
                center: (160.0, 120.0),
                state: ViewState::default(),
            };
            // The first event publishes the effective zoom.
            mouse.send(mouse::Event::CursorEntered, (0.0, 0.0));
            mouse
        }

        fn send(&mut self, event: mouse::Event, at: (f32, f32)) -> Option<Interaction> {
            let view = FrameView {
                frame: Some(&self.frame),
                override_image: None,
                interactive: true,
                instance: 0,
                frame_generation: 0,
                zoom: self.zoom,
                center: self.center,
                channel: ChannelMode::Color,
                matrix: ColorMatrix::Bt709,
                full_range: false,
                segments: &Arc::default(),
                glyphs: &Arc::default(),
            };
            let published = Program::<Interaction>::update(
                &view,
                &mut self.state,
                &Event::Mouse(event),
                Rectangle::new(Point::ORIGIN, Size::new(320.0, 240.0)),
                mouse::Cursor::Available(Point::new(at.0, at.1)),
            )
            .and_then(|action| action.into_inner().0);
            if let Some(Interaction::SetView { zoom, center }) = published {
                self.zoom = Zoom::Manual(zoom);
                self.center = center;
            }
            published
        }

        fn press(&mut self, at: (f32, f32)) {
            let sent = self.send(mouse::Event::ButtonPressed(mouse::Button::Left), at);
            assert!(sent.is_none(), "{sent:?}");
        }

        fn move_to(&mut self, at: (f32, f32)) -> Option<Interaction> {
            let position = Point::new(at.0, at.1);
            self.send(mouse::Event::CursorMoved { position }, at)
        }

        fn release(&mut self, at: (f32, f32)) -> Option<Interaction> {
            self.send(mouse::Event::ButtonReleased(mouse::Button::Left), at)
        }
    }

    /// Black, white and neutral chroma of each depth and range.
    #[test]
    fn sample_range_maps_the_nominal_levels() {
        for (depth, full, black, white, center) in [
            (8, false, 16.0, 235.0, 128.0),
            (8, true, 0.0, 255.0, 128.0),
            (10, false, 64.0, 940.0, 512.0),
            (10, true, 0.0, 1023.0, 512.0),
        ] {
            let max = ((1 << depth) - 1) as f32;
            let [offset, scale, chroma_offset, _] = sample_range(depth, full);
            assert!(((black / max - offset) * scale).abs() < 1e-5);
            assert!(((white / max - offset) * scale - 1.0).abs() < 1e-5);
            assert!((center / max - chroma_offset).abs() < 1e-5);
        }
    }

    #[test]
    fn a_left_drag_pans_and_does_not_select() {
        let mut mouse = Mouse::new(Zoom::Manual(2.0));
        mouse.press((100.0, 100.0));
        mouse.move_to((120.0, 90.0));
        assert_eq!(mouse.center, (150.0, 125.0));
        mouse.move_to((130.0, 90.0));
        assert_eq!(mouse.center, (145.0, 125.0));
        assert!(mouse.release((130.0, 90.0)).is_none());
        // Released: moving the mouse inspects again.
        let moved = mouse.move_to((140.0, 90.0));
        assert!(matches!(moved, Some(Interaction::Hover(..))), "{moved:?}");
        assert_eq!(mouse.center, (145.0, 125.0));
    }

    #[test]
    fn a_click_selects_even_when_the_hand_shakes() {
        let mut mouse = Mouse::new(Zoom::Manual(2.0));
        mouse.press((100.0, 100.0));
        mouse.move_to((102.0, 101.0));
        let released = mouse.release((102.0, 101.0));
        // The pressed point: 60 px left of and 20 px above the center.
        assert!(
            matches!(released, Some(Interaction::Select(130, 110))),
            "{released:?}"
        );
        assert_eq!(mouse.center, (160.0, 120.0));
    }

    #[test]
    fn a_drag_keeps_fit_mode() {
        let mut mouse = Mouse::new(Zoom::Fit);
        mouse.press((100.0, 100.0));
        assert!(mouse.move_to((150.0, 150.0)).is_none());
        assert_eq!(mouse.zoom, Zoom::Fit);
    }
}
