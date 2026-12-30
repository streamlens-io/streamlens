//! Builds overlay geometry (segments) from a frame's analysis data. The app
//! draws it on the GPU, the command line tool into an image.

use streamlens_types::{Codec, CodingUnit, FrameAnalysis, MotionVector, PredMode, Rect, Sao};

/// Red, green and blue, 0 to 1.
pub type Rgb = [f32; 3];

/// One oriented quad. The app gives it to the GPU as it is: the layout must
/// match `overlay.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Segment {
    /// p0.x, p0.y, p1.x, p1.y (image pixels)
    pub seg: [f32; 4],
    /// thickness in image pixels
    pub width: f32,
    /// 1 = stroke (the renderer scales width by 1/zoom so it stays ~1px on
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
    /// Sample adaptive offset of the CTUs (H.265).
    Sao,
    Partitions,
    /// The edges where the deblocking filter runs.
    Deblocking,
    MotionVectors,
    Slices,
    /// Per-block values (QP, or bits with [`Overlay::Sizes`]) as text,
    /// visible when zoomed in.
    Values,
}

impl Overlay {
    pub const ALL: [Overlay; 9] = [
        Overlay::Sizes,
        Overlay::Qp,
        Overlay::Types,
        Overlay::Sao,
        Overlay::Partitions,
        Overlay::Deblocking,
        Overlay::MotionVectors,
        Overlay::Slices,
        Overlay::Values,
    ];

    /// What the colors mean, for the overlays that need it.
    pub fn legend(self, codec: Codec) -> &'static [(&'static str, Rgb)] {
        match (self, codec) {
            (Overlay::Deblocking, Codec::H264) => &STRENGTHS,
            (Overlay::Deblocking, Codec::H265) => &STRENGTHS[..2],
            (Overlay::Sao, Codec::H265) => &SAO_KINDS,
            _ => &[],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Overlay::Sizes => "Sizes",
            Overlay::Qp => "QP",
            Overlay::Types => "Types",
            Overlay::Sao => "SAO",
            Overlay::Partitions => "Partitions",
            Overlay::Deblocking => "Deblock",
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

/// One digit on the video. The app gives it to the GPU as it is: the layout
/// must match `glyphs.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Glyph {
    /// Top-left in image pixels.
    pub pos: [f32; 2],
    /// Size in image pixels.
    pub size: [f32; 2],
    /// Index into [`DIGIT_FONT`]: 0-9 = digits, 10 = '-'.
    pub glyph: f32,
    pub _pad: f32,
    pub color: [f32; 4],
}

/// 5x7 bitmap font strip for '0'-'9' and '-' (row bits, MSB = left).
pub const DIGIT_FONT: [[u8; 7]; 11] = [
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

/// Zoom from which the digits are readable.
pub const MIN_VALUE_ZOOM: f32 = 2.5;

const CU_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 0.9];
const PU_COLOR: [f32; 4] = [0.4, 0.9, 1.0, 0.7];
const TU_COLOR: [f32; 4] = [1.0, 0.85, 0.3, 0.6];
const SLICE_COLOR: [f32; 4] = [1.0, 0.2, 0.9, 1.0];
// MV convention: forward (L0) green, backward (L1) red.
const MV_L0_COLOR: [f32; 4] = [0.2, 0.95, 0.3, 1.0];
const MV_L1_COLOR: [f32; 4] = [0.95, 0.25, 0.2, 1.0];
const LOCK_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const VALUE_COLOR: [f32; 4] = [1.0, 0.95, 0.2, 1.0];

const STRENGTHS: [(&str, Rgb); 4] = [
    ("bS 1", [0.30, 0.65, 1.0]),
    ("bS 2", [0.30, 0.95, 0.45]),
    ("bS 3", [1.0, 0.85, 0.20]),
    ("bS 4", [1.0, 0.30, 0.25]),
];
const SAO_KINDS: [(&str, Rgb); 3] = [
    ("SAO edge", [0.10, 0.80, 0.75]),
    ("SAO band", [1.0, 0.60, 0.15]),
    ("SAO chroma only", [0.75, 0.45, 1.0]),
];

/// Opacity of the fills.
const OPACITY: f32 = 0.65;
/// Stroke width baseline in image pixels; the renderer scales it by 1/zoom so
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
            Overlay::Sao => sao(analysis, out),
            Overlay::Partitions => partitions(analysis, out),
            Overlay::Deblocking => deblocking(analysis, out),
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

fn sao(analysis: &FrameAnalysis, out: &mut Vec<Segment>) {
    let filter = analysis.loop_filter.iter().flat_map(|f| &f.sao);
    for (sb, sao) in analysis.superblocks.iter().zip(filter) {
        if let Some((_, color)) = sao_kind(sao) {
            out.push(Segment::fill(sb.rect, with_alpha(color, OPACITY * 0.55)));
        }
    }
}

/// What a CTU does, luma first: chroma counts when luma is off.
fn sao_kind(sao: &[Sao; 3]) -> Option<(&'static str, Rgb)> {
    match (sao[0], sao[1] != Sao::Off || sao[2] != Sao::Off) {
        (Sao::Edge { .. }, _) => Some(SAO_KINDS[0]),
        (Sao::Band { .. }, _) => Some(SAO_KINDS[1]),
        (Sao::Off, true) => Some(SAO_KINDS[2]),
        (Sao::Off, false) => None,
    }
}

fn deblocking(analysis: &FrameAnalysis, out: &mut Vec<Segment>) {
    out.extend(analysis.deblocked_edges().map(|e| {
        let (x, y, len) = (e.x as f32, e.y as f32, e.len as f32);
        let (x1, y1) = if e.vertical {
            (x, y + len)
        } else {
            (x + len, y)
        };
        let (_, color) = STRENGTHS[(e.strength as usize - 1).min(3)];
        Segment::line(x, y, x1, y1, STROKE * 1.5, with_alpha(color, 1.0))
    }));
}

fn with_alpha([r, g, b]: Rgb, a: f32) -> [f32; 4] {
    [r, g, b, a]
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
/// height scales with the block so text stays inside; the renderer
/// hides glyphs below [`MIN_VALUE_ZOOM`].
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
