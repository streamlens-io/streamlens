//! `image`: one picture as a PNG file, with overlays on request.

use std::fs::File;
use std::io::BufWriter;
use std::ops::Range;
use std::path::{Path, PathBuf};

use clap::Args;
use streamlens_core::color::{sample_range, ColorMatrix};
use streamlens_core::overlays::{
    build_segments, Glyph, Overlay, OverlaySettings, Segment, DIGIT_FONT, MIN_VALUE_ZOOM,
};
use streamlens_types::{Capture, Codec, PlanarImage, Rect};

use crate::output::{usage, Cell, Failure, Report, Table};
use crate::select::{parse_point, Point};
use crate::stream::Stream;

#[derive(Args)]
pub struct ImageArgs {
    /// File or URL (HTTP, HLS)
    file: String,
    /// Which frame
    #[arg(value_parser = parse_point)]
    frame: Point,
    /// PNG file to write
    #[arg(short, long, value_name = "PNG", value_parser = parse_output)]
    output: PathBuf,
    /// What to draw over the picture, separated by commas (see the list below)
    #[arg(long, value_name = "OVERLAYS", value_delimiter = ',', value_parser = parse_overlay)]
    overlay: Vec<Overlay>,
    /// Only this part of the picture, in pixels
    #[arg(long, value_name = "X,Y,WIDTH,HEIGHT", value_parser = parse_crop)]
    crop: Option<Rect>,
    /// Draw each pixel this many times wide and high
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=16))]
    zoom: u32,
}

/// Name and meaning, in the order of [`Overlay::ALL`]. A map of `blocks` with
/// the same values has the same name.
const OVERLAYS: [(&str, &str); Overlay::ALL.len()] = [
    ("bits", "white: the block with the most bits, black: the fewest"),
    ("qp", "blue: QP 0, red: QP 51"),
    (
        "type",
        "red: intra, blue: inter, green: inter from two pictures, cyan: direct, gray: skip, yellow: PCM",
    ),
    (
        "sao",
        "turquoise: edge offset, orange: band offset, violet: only chroma (H.265)",
    ),
    (
        "partitions",
        "white: blocks, light blue: prediction units, yellow: transform units",
    ),
    (
        "deblock",
        "strength of the filtered edges, blue: 1, green: 2, yellow: 3, red: 4",
    ),
    ("mv", "motion vectors, green: list 0, red: list 1"),
    ("slices", "pink: a slice starts"),
    (
        "values",
        "the QP of each block, or its bits together with 'bits'; needs --zoom 3",
    ),
];

pub fn help() -> String {
    let lines = OVERLAYS.map(|(name, about)| format!("  {name:<11} {about}"));
    format!("Overlays:\n{}", lines.join("\n"))
}

fn parse_overlay(text: &str) -> Result<Overlay, String> {
    let index = OVERLAYS.iter().position(|(name, _)| *name == text);
    index.map(|i| Overlay::ALL[i]).ok_or_else(|| {
        let names = OVERLAYS.map(|(name, _)| name).join(", ");
        format!("the overlays are: {names}")
    })
}

/// Another ending is a mistake, such as the video itself.
fn parse_output(text: &str) -> Result<PathBuf, String> {
    match text.to_lowercase().ends_with(".png") {
        true => Ok(text.into()),
        false => Err("the name must end in .png".into()),
    }
}

fn parse_crop(text: &str) -> Result<Rect, String> {
    let parts: Result<Vec<u16>, _> = text.split(',').map(|s| s.trim().parse()).collect();
    match parts.as_deref() {
        Ok(&[x, y, w, h]) if w > 0 && h > 0 => Ok(Rect { x, y, w, h }),
        _ => Err(
            "use the left edge, the top edge, the width and the height, such as 640,320,256,256"
                .into(),
        ),
    }
}

/// A larger image is a mistake more often than not.
const MAX_PIXELS: u64 = 100_000_000;

pub fn run(args: ImageArgs) -> Result<Report, Failure> {
    let mut overlays = OverlaySettings::default();
    for &overlay in &args.overlay {
        if !overlays.is_on(overlay) {
            overlays.toggle(overlay);
        }
    }
    if overlays.is_on(Overlay::Values) && (args.zoom as f32) < MIN_VALUE_ZOOM {
        return Err(usage(
            "the values are too small to read: use --zoom 3 or more, and --crop for a large picture",
        ));
    }

    let stream = Stream::open(&args.file)?;
    let number = args.frame.find(&stream.index)?;
    if overlays.is_on(Overlay::Sao) && stream.index.codec == Codec::H264 {
        return Err(usage("H.264 has no sample adaptive offset (sao)"));
    }
    let capture = Capture {
        loop_filter: overlays.is_on(Overlay::Sao) || overlays.is_on(Overlay::Deblocking),
        ..Capture::default()
    };
    let picture = stream.picture(number, capture)?;
    let image = &picture.image;

    let part = visible_part(args.crop, image)?;
    let (width, height) = (part.w as u32 * args.zoom, part.h as u32 * args.zoom);
    if width as u64 * height as u64 > MAX_PIXELS {
        return Err(usage(format!(
            "the image would have {width}x{height} pixels: use --crop or a smaller --zoom"
        )));
    }
    let info = &stream.index.info;
    let matrix = ColorMatrix::from_coefficients(info.matrix_coefficients);
    let mut canvas = Canvas::new(image, matrix, info.full_range, part, args.zoom);
    let (mut segments, mut glyphs) = (Vec::new(), Vec::new());
    build_segments(&picture.analysis, &overlays, &mut segments, &mut glyphs);
    segments.iter().for_each(|s| canvas.segment(s));
    glyphs.iter().for_each(|g| canvas.glyph(g));
    canvas
        .save(&args.output)
        .map_err(|e| Failure::Read(format!("{}: {e}", args.output.display())))?;

    let mut report = Report::new("image");
    report.fields = vec![
        ("frame", "", Cell::Int(number.into())),
        ("damaged", "", Cell::Flag(picture.is_damaged)),
        ("output", "", Cell::text(args.output.to_string_lossy())),
        ("image_width", "pixels", Cell::Int(width.into())),
        ("image_height", "pixels", Cell::Int(height.into())),
        ("x", "pixels", Cell::Int(part.x.into())),
        ("y", "pixels", Cell::Int(part.y.into())),
        ("width", "pixels", Cell::Int(part.w.into())),
        ("height", "pixels", Cell::Int(part.h.into())),
        ("zoom", "", Cell::Int(args.zoom.into())),
    ];
    let drawn = Overlay::ALL.iter().zip(OVERLAYS);
    let drawn = drawn.filter(|(overlay, _)| overlays.is_on(**overlay));
    report.tables = vec![Table {
        name: "overlays",
        columns: vec![("overlay", ""), ("meaning", "")],
        rows: drawn
            .map(|(_, (name, about))| vec![Cell::text(name), Cell::text(about)])
            .collect(),
        remaining: 0,
    }];
    Ok(report)
}

fn visible_part(crop: Option<Rect>, image: &PlanarImage) -> Result<Rect, Failure> {
    let (width, height) = (image.width as u16, image.height as u16);
    let Rect { x, y, w, h } = crop.unwrap_or(Rect {
        x: 0,
        y: 0,
        w: width,
        h: height,
    });
    if x >= width || y >= height {
        return Err(usage(format!(
            "the part at {x},{y} is outside of the picture ({width}x{height})"
        )));
    }
    Ok(Rect {
        x,
        y,
        w: w.min(width - x),
        h: h.min(height - y),
    })
}

/// A part of the picture, enlarged. The drawing follows the shaders of the
/// app (`overlay.wgsl`, `glyphs.wgsl`).
struct Canvas {
    origin: (f32, f32),
    zoom: f32,
    width: usize,
    height: usize,
    /// R, G and B bytes.
    pixels: Vec<u8>,
}

/// The pixels with their centers between two positions.
fn covered(low: f32, high: f32, count: usize) -> Range<usize> {
    let first = |edge: f32| ((edge - 0.5).floor() + 1.0).clamp(0.0, count as f32) as usize;
    first(low)..first(high)
}

impl Canvas {
    fn new(
        image: &PlanarImage,
        matrix: ColorMatrix,
        full_range: bool,
        part: Rect,
        zoom: u32,
    ) -> Self {
        let range = sample_range(image.bit_depth, full_range);
        let max = ((1u32 << image.bit_depth) - 1) as f32;
        let size = image.bytes_per_sample() as usize;
        // Chroma samples are repeated, not smoothed: the image shows what is
        // in the picture. A monochrome one gets the neutral value.
        let sample = |plane: usize, x: usize, y: usize| {
            let Some(data) = image.planes.get(plane) else {
                return range[2];
            };
            let (w, h) = image.plane_dims(plane);
            let x = x / (image.width.div_ceil(w)) as usize;
            let y = y / (image.height.div_ceil(h)) as usize;
            let at = (y * w as usize + x) * size;
            let value = match size {
                1 => data[at] as u16,
                _ => u16::from_le_bytes([data[at], data[at + 1]]),
            };
            value as f32 / max
        };

        let zoom_by = zoom as usize;
        let (width, height) = (part.w as usize * zoom_by, part.h as usize * zoom_by);
        let mut pixels = Vec::with_capacity(width * height * 3);
        let mut line = Vec::with_capacity(width * 3);
        for y in part.y as usize..(part.y + part.h) as usize {
            line.clear();
            for x in part.x as usize..(part.x + part.w) as usize {
                let rgb = matrix.to_rgb([0, 1, 2].map(|plane| sample(plane, x, y)), range);
                let rgb = rgb.map(|v| (v * 255.0).round() as u8);
                (0..zoom).for_each(|_| line.extend(rgb));
            }
            (0..zoom).for_each(|_| pixels.extend_from_slice(&line));
        }
        Self {
            origin: (part.x as f32, part.y as f32),
            zoom: zoom as f32,
            width,
            height,
            pixels,
        }
    }

    fn place(&self, x: f32, y: f32) -> (f32, f32) {
        let (x0, y0) = self.origin;
        ((x - x0) * self.zoom, (y - y0) * self.zoom)
    }

    fn blend(&mut self, x: usize, y: usize, [r, g, b, a]: [f32; 4]) {
        let at = (y * self.width + x) * 3;
        for (pixel, color) in self.pixels[at..at + 3].iter_mut().zip([r, g, b]) {
            *pixel = (color * 255.0 * a + *pixel as f32 * (1.0 - a)).round() as u8;
        }
    }

    fn segment(&mut self, s: &Segment) {
        let [x0, y0, x1, y1] = s.seg;
        let (start, end) = (self.place(x0, y0), self.place(x1, y1));
        let mut color = s.color;
        let width = if s.stroke > 0.0 {
            // As wide in the image as on the screen. A thinner one than a
            // pixel fades instead.
            color[3] *= s.width.min(1.0);
            s.width.max(1.0)
        } else {
            s.width * self.zoom
        };

        // Walk along the longer direction and cover the width across it.
        let is_steep = (end.1 - start.1).abs() > (end.0 - start.0).abs();
        let turn = |(x, y): (f32, f32)| if is_steep { (y, x) } else { (x, y) };
        let ((along0, across0), (along1, across1)) = (turn(start), turn(end));
        let (length, breadth) = match is_steep {
            true => (self.height, self.width),
            false => (self.width, self.height),
        };
        let slope = (across1 - across0) / (along1 - along0);
        let half = width / 2.0 * (1.0 + slope * slope).sqrt();
        for along in covered(along0.min(along1), along0.max(along1), length) {
            let center = across0 + (along as f32 + 0.5 - along0) * slope;
            for across in covered(center - half, center + half, breadth) {
                match is_steep {
                    true => self.blend(across, along, color),
                    false => self.blend(along, across, color),
                }
            }
        }
    }

    fn glyph(&mut self, g: &Glyph) {
        let [x, y] = g.pos;
        let (left, top) = self.place(x, y);
        let (right, bottom) = self.place(x + g.size[0], y + g.size[1]);
        let rows = &DIGIT_FONT[g.glyph as usize];
        for y in covered(top, bottom, self.height) {
            let row = rows[((y as f32 + 0.5 - top) / (bottom - top) * 7.0) as usize];
            for x in covered(left, right, self.width) {
                let column = ((x as f32 + 0.5 - left) / (right - left) * 5.0) as u32;
                if row >> (4 - column) & 1 == 1 {
                    self.blend(x, y, g.color);
                }
            }
        }
    }

    fn save(&self, path: &Path) -> Result<(), png::EncodingError> {
        let file = BufWriter::new(File::create(path)?);
        let mut encoder = png::Encoder::new(file, self.width as u32, self.height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.pixels)?;
        writer.finish()
    }
}
