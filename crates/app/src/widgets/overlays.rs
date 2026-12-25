//! Builds overlay geometry (segments) from a frame's analysis data.
//!
//! Everything renders through one instanced pipeline; see `overlay.wgsl` for
//! the segment encoding.

use streamlens_types::{CodingUnit, FrameAnalysis, MotionVector, PredMode, Rect};

/// GPU instance: one oriented quad. Layout must match `overlay.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Segment {
    /// p0.x, p0.y, p1.x, p1.y (image pixels)
    pub seg: [f32; 4],
    /// thickness in image pixels
    pub width: f32,
    /// 1 = stroke (shader scales width by 1/zoom so it stays ~1px on
    /// screen), 0 = fill (width is exact image-space coverage, e.g. a
    /// block-filling quad).
    pub stroke: f32,
    pub color: [f32; 4],
}

impl Segment {
    fn line(x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: [f32; 4]) -> Self {
        Self {
            seg: [x0, y0, x1, y1],
            width,
            stroke: 1.0,
            color,
        }
    }

    fn fill(r: Rect, color: [f32; 4]) -> Self {
        let cy = r.y as f32 + r.h as f32 / 2.0;
        Self {
            seg: [r.x as f32, cy, (r.x + r.w) as f32, cy],
            width: r.h as f32,
            stroke: 0.0,
            color,
        }
    }

    fn outline(r: Rect, width: f32, color: [f32; 4], out: &mut Vec<Segment>) {
        let (x0, y0) = (r.x as f32, r.y as f32);
        let (x1, y1) = ((r.x + r.w) as f32, (r.y + r.h) as f32);
        out.push(Self::line(x0, y0, x1, y0, width, color));
        out.push(Self::line(x0, y1, x1, y1, width, color));
        out.push(Self::line(x0, y0, x0, y1, width, color));
        out.push(Self::line(x1, y0, x1, y1, width, color));
    }
}

/// Something that can be drawn over the video. Later ones lie on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlay {
    /// Bit-allocation heat: white = most coded bits, black = least.
    Sizes,
    Qp,
    Types,
    Partitions,
    MotionVectors,
    Slices,
    /// Per-block values (QP, or bits with [`Overlay::Sizes`]) as text,
    /// visible when zoomed in.
    Values,
}

impl Overlay {
    pub const ALL: [Overlay; 7] = [
        Overlay::Sizes,
        Overlay::Qp,
        Overlay::Types,
        Overlay::Partitions,
        Overlay::MotionVectors,
        Overlay::Slices,
        Overlay::Values,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Overlay::Sizes => "Sizes",
            Overlay::Qp => "QP",
            Overlay::Types => "Types",
            Overlay::Partitions => "Partitions",
            Overlay::MotionVectors => "MV",
            Overlay::Slices => "Slices",
            Overlay::Values => "Values",
        }
    }
}

/// The overlays that are on.
#[derive(Debug, Clone, Default)]
pub struct OverlaySettings([bool; Overlay::ALL.len()]);

impl OverlaySettings {
    pub fn is_on(&self, overlay: Overlay) -> bool {
        self.0[overlay as usize]
    }

    pub fn toggle(&mut self, overlay: Overlay) {
        self.0[overlay as usize] ^= true;
    }
}

/// One digit sprite instance rendered on the video. Layout must match
/// `glyphs.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    /// Top-left in image pixels.
    pub pos: [f32; 2],
    /// Size in image pixels.
    pub size: [f32; 2],
    /// Index into the digit atlas: 0-9 = digits, 10 = '-'.
    pub glyph: f32,
    pub _pad: f32,
    pub color: [f32; 4],
}

const CU_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 0.9];
const PU_COLOR: [f32; 4] = [0.4, 0.9, 1.0, 0.7];
const TU_COLOR: [f32; 4] = [1.0, 0.85, 0.3, 0.6];
const SLICE_COLOR: [f32; 4] = [1.0, 0.2, 0.9, 1.0];
// MV convention: forward (L0) green, backward (L1) red.
const MV_L0_COLOR: [f32; 4] = [0.2, 0.95, 0.3, 1.0];
const MV_L1_COLOR: [f32; 4] = [0.95, 0.25, 0.2, 1.0];
const LOCK_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const VALUE_COLOR: [f32; 4] = [1.0, 0.95, 0.2, 1.0];

/// Opacity of the fills.
const OPACITY: f32 = 0.65;
/// Stroke width baseline in image pixels; the shader scales it by 1/zoom so
/// strokes stay ~1px on screen. Segments are therefore zoom-independent and
/// cacheable per frame.
const STROKE: f32 = 1.0;

pub fn build_segments(
    analysis: &FrameAnalysis,
    settings: &OverlaySettings,
    out: &mut Vec<Segment>,
    glyphs: &mut Vec<Glyph>,
) {
    for overlay in Overlay::ALL {
        if !settings.is_on(overlay) {
            continue;
        }
        match overlay {
            Overlay::Sizes => sizes(analysis, out),
            Overlay::Qp => {
                let fill = |cu: &CodingUnit| Segment::fill(cu.rect, qp_color(cu.qp));
                out.extend(analysis.cus.iter().map(fill));
            }
            Overlay::Types => {
                let fill = |cu: &CodingUnit| Segment::fill(cu.rect, type_color(analysis, cu));
                out.extend(analysis.cus.iter().map(fill));
            }
            Overlay::Partitions => partitions(analysis, out),
            Overlay::MotionVectors => motion_vectors(analysis, out),
            Overlay::Slices => slices(analysis, out),
            Overlay::Values => values(analysis, settings.is_on(Overlay::Sizes), glyphs),
        }
    }
}

fn sizes(analysis: &FrameAnalysis, out: &mut Vec<Segment>) {
    let bits = |cu: &CodingUnit| Some((cu.rect, cu.bits?.total));
    let blocks = || analysis.cus.iter().filter_map(bits);
    let (min, max) = blocks().fold((u32::MAX, 0), |(lo, hi), (_, b)| (lo.min(b), hi.max(b)));
    out.extend(blocks().map(|(rect, bits)| {
        let t = if max > min {
            (bits - min) as f32 / (max - min) as f32
        } else {
            0.5
        };
        Segment::fill(rect, [t, t, t, OPACITY * 1.2])
    }));
}

fn partitions(analysis: &FrameAnalysis, out: &mut Vec<Segment>) {
    for cu in &analysis.cus {
        for tu in analysis.tus_of(cu) {
            Segment::outline(tu.rect, STROKE * 0.7, TU_COLOR, out);
        }
        for pu in analysis.pus_of(cu) {
            Segment::outline(pu.rect, STROKE * 0.85, PU_COLOR, out);
        }
        Segment::outline(cu.rect, STROKE, CU_COLOR, out);
    }
}

fn motion_vectors(analysis: &FrameAnalysis, out: &mut Vec<Segment>) {
    for pu in &analysis.pus {
        let Some(inter) = &pu.inter else { continue };
        let cx = pu.rect.x as f32 + pu.rect.w as f32 / 2.0;
        let cy = pu.rect.y as f32 + pu.rect.h as f32 / 2.0;
        for (list, color) in [(0, MV_L0_COLOR), (1, MV_L1_COLOR)] {
            if let Some(mv) = inter.mv[list] {
                push_arrow(cx, cy, mv, STROKE, color, out);
            }
        }
    }
}

fn slices(analysis: &FrameAnalysis, out: &mut Vec<Segment>) {
    for pair in analysis.superblocks.windows(2) {
        if pair[0].slice_index != pair[1].slice_index {
            // Vertical edge at the superblock start marks the boundary.
            let Rect { x, y, h, .. } = pair[1].rect;
            let (x, top, bottom) = (x as f32, y as f32, (y + h) as f32);
            out.push(Segment::line(x, top, x, bottom, STROKE * 1.5, SLICE_COLOR));
        }
    }
}

fn values(analysis: &FrameAnalysis, bits: bool, out: &mut Vec<Glyph>) {
    for cu in &analysis.cus {
        let value = match bits {
            true => cu.bits.map(|b| b.total as i64),
            false => Some(cu.qp as i64),
        };
        if let Some(value) = value {
            push_value_glyphs(value, cu.rect, out);
        }
    }
}

/// Marks the locked block. The dark line around the light one keeps it
/// visible on any picture.
pub fn push_lock_outline(rect: Rect, out: &mut Vec<Segment>) {
    Segment::outline(rect, 4.0, [0.0, 0.0, 0.0, 0.9], out);
    Segment::outline(rect, 2.0, LOCK_COLOR, out);
}

fn push_arrow(cx: f32, cy: f32, mv: MotionVector, w: f32, color: [f32; 4], out: &mut Vec<Segment>) {
    // Quarter-pel → pixels.
    let dx = mv.x as f32 / 4.0;
    let dy = mv.y as f32 / 4.0;
    if dx == 0.0 && dy == 0.0 {
        return;
    }
    let (tx, ty) = (cx + dx, cy + dy);
    out.push(Segment::line(cx, cy, tx, ty, w, color));
    // Arrowhead: two short strokes at ±150° from the direction.
    let len = (dx * dx + dy * dy).sqrt();
    let (ux, uy) = (dx / len, dy / len);
    let head = (3.0 * w).min(len * 0.5).max(1.0);
    for sign in [1.0f32, -1.0] {
        let (hx, hy) = rotate(ux, uy, sign * 2.62); // ~150°
        out.push(Segment::line(
            tx,
            ty,
            tx + hx * head,
            ty + hy * head,
            w,
            color,
        ));
    }
}

fn rotate(x: f32, y: f32, angle: f32) -> (f32, f32) {
    let (s, c) = angle.sin_cos();
    (x * c - y * s, x * s + y * c)
}

/// QP → blue(low)–red(high) heat color, H.264/H.265 range 0..51.
fn qp_color(qp: i8) -> [f32; 4] {
    let t = (qp.max(0) as f32 / 51.0).clamp(0.0, 1.0);
    [t, 0.15, 1.0 - t, OPACITY * 0.6]
}

/// Types palette: intra red, inter one-direction blue, inter
/// bi-direction green, direct cyan, skip dimmed gray.
fn type_color(analysis: &FrameAnalysis, cu: &CodingUnit) -> [f32; 4] {
    let a = OPACITY * 0.55;
    match cu.pred {
        PredMode::Intra => [0.9, 0.2, 0.2, a],
        PredMode::Pcm => [0.95, 0.85, 0.2, a],
        PredMode::Direct => [0.25, 0.85, 0.85, a],
        PredMode::Skip => [0.45, 0.45, 0.45, a * 0.6],
        PredMode::Inter => {
            let bi = analysis
                .pus_of(cu)
                .iter()
                .filter_map(|pu| pu.inter.as_ref())
                .any(|i| i.mv[0].is_some() && i.mv[1].is_some());
            if bi {
                [0.25, 0.8, 0.3, a]
            } else {
                [0.25, 0.45, 0.9, a]
            }
        }
    }
}

/// Lays out a number's digits inside the block's top-left corner. Glyph
/// height scales with the block so text stays inside; the shader hides
/// glyphs below a readability zoom threshold.
fn push_value_glyphs(value: i64, rect: Rect, out: &mut Vec<Glyph>) {
    let mut digits: [u8; 12] = [0; 12];
    let mut n = 0;
    let mut v = value.unsigned_abs();
    loop {
        digits[n] = (v % 10) as u8;
        v /= 10;
        n += 1;
        if v == 0 || n == digits.len() {
            break;
        }
    }
    let neg = value < 0;
    let count = n + neg as usize;

    let h = (rect.h as f32 * 0.28).clamp(3.0, 7.0);
    let gw = h * 0.66; // 5x7 glyph aspect + spacing
    let max_fit = ((rect.w as f32 - 2.0) / gw).max(1.0) as usize;
    let count = count.min(max_fit);

    let x0 = rect.x as f32 + 1.0;
    let y0 = rect.y as f32 + 1.0;
    let mut i = 0;
    if neg {
        out.push(Glyph {
            pos: [x0, y0],
            size: [gw * 0.9, h],
            glyph: 10.0,
            _pad: 0.0,
            color: VALUE_COLOR,
        });
        i = 1;
    }
    // Digits were collected least-significant first.
    let shown = count - i;
    for k in 0..shown {
        let d = digits[n - 1 - k];
        out.push(Glyph {
            pos: [x0 + (i + k) as f32 * gw, y0],
            size: [gw * 0.9, h],
            glyph: d as f32,
            _pad: 0.0,
            color: VALUE_COLOR,
        });
    }
}
