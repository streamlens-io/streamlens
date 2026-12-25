//! The captured coefficients through the inverse transforms of the
//! specifications, against the captured residual.

mod common;

use common::{decode_file, fixture};
use streamlens_media::Picture;
use streamlens_types::{Capture, Codec, FrameAnalysis, PlanarImage, PredMode, Subsampling};

/// How the residual of a block follows from its coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coding {
    Transform,
    /// H.265 8.6.4.2 with transform_skip_flag.
    TransformSkip,
    Lossless,
}

#[derive(Debug, Default)]
pub struct Checked {
    /// Blocks with coefficients, per [`Coding`].
    pub blocks: [usize; 3],
    pub samples: usize,
    /// Blocks where no allowed coding gives the residual.
    pub wrong: usize,
    pub first_wrong: String,
}

/// A transform block of one plane. The position is in the cropped picture;
/// like all rects, it is not the place of the rows of field macroblocks.
#[derive(Debug, Clone, Copy)]
struct Block {
    plane: usize,
    x: i32,
    y: i32,
    size: usize,
    field: bool,
    /// H.265 8.6.4.2: the DST instead of the DCT.
    dst: bool,
}

/// Horizontal and vertical chroma subsampling as shifts.
fn shifts(a: Subsampling) -> (i32, i32) {
    match a {
        Subsampling::Cs444 => (0, 0),
        Subsampling::Cs422 => (1, 0),
        _ => (1, 1),
    }
}

fn blocks(a: &FrameAnalysis, subsampling: Subsampling, planes: usize) -> Vec<Block> {
    let mut out = Vec::new();
    let (sx, sy) = shifts(subsampling);
    let crop = (a.crop_x as i32, a.crop_y as i32);
    for sb in &a.superblocks {
        for cu in a.cus_of(sb).iter().filter(|cu| cu.pred != PredMode::Pcm) {
            let intra = cu.pred == PredMode::Intra;
            for tu in a.tus_of(cu) {
                let (x, y) = a.transform_block(tu);
                let (x, y, size) = (x.start, y.start, tu.size as usize);
                let luma = Block {
                    plane: 0,
                    x,
                    y,
                    size,
                    field: sb.field,
                    dst: a.codec == Codec::H265 && intra && size == 4,
                };
                out.push(luma);
                if subsampling == Subsampling::Cs444 {
                    out.extend((1..planes).map(|plane| Block {
                        plane,
                        dst: false,
                        ..luma
                    }));
                } else if a.codec == Codec::H265 {
                    let coded = (x + crop.0, y + crop.1);
                    // Four 4x4 blocks share the chroma, which comes last.
                    let (at, size) = match (size, coded.0 % 8, coded.1 % 8) {
                        (4, 4, 4) => ((coded.0 - 4, coded.1 - 4), 4),
                        (4, ..) => continue,
                        _ => (coded, size / 2),
                    };
                    for plane in 1..planes {
                        // 4:2:2 has two square blocks, one above the other.
                        for i in 0..2 >> sy {
                            out.push(Block {
                                plane,
                                x: (at.0 - crop.0) >> sx,
                                y: ((at.1 - crop.1) >> sy) + i * size as i32,
                                size,
                                field: false,
                                dst: false,
                            });
                        }
                    }
                }
            }
            if a.codec == Codec::H264 && subsampling != Subsampling::Cs444 {
                let (x, y) = (cu.rect.x as i32 + crop.0, cu.rect.y as i32 + crop.1);
                let x = ((x & !15) - crop.0) >> sx;
                let y = ((y & !15) - crop.1) >> sy;
                for plane in 1..planes {
                    for i in 0..(16 >> sy) / 2 {
                        out.push(Block {
                            plane,
                            x: x + i % 2 * 4,
                            y: y + i / 2 * 4,
                            size: 4,
                            field: sb.field,
                            dst: false,
                        });
                    }
                }
            }
        }
    }
    out
}

/// Applies `line` to all rows of a square block, or to all columns.
fn lines(block: &mut [i32], size: usize, columns: bool, line: impl Fn(&mut [i32])) {
    let (step, next) = if columns { (size, 1) } else { (1, size) };
    let mut values = vec![0; size];
    for i in 0..size {
        for (j, v) in values.iter_mut().enumerate() {
            *v = block[i * next + j * step];
        }
        line(&mut values);
        for (j, v) in values.iter().enumerate() {
            block[i * next + j * step] = *v;
        }
    }
}

/// H.264 8.5.12.2, one line.
fn h264_4(d: &mut [i32]) {
    let e = [
        d[0] + d[2],
        d[0] - d[2],
        (d[1] >> 1) - d[3],
        d[1] + (d[3] >> 1),
    ];
    d.copy_from_slice(&[e[0] + e[3], e[1] + e[2], e[1] - e[2], e[0] - e[3]]);
}

/// H.264 8.5.13, one line.
fn h264_8(d: &mut [i32]) {
    let e = [
        d[0] + d[4],
        -d[3] + d[5] - d[7] - (d[7] >> 1),
        d[0] - d[4],
        d[1] + d[7] - d[3] - (d[3] >> 1),
        (d[2] >> 1) - d[6],
        -d[1] + d[7] + d[5] + (d[5] >> 1),
        d[2] + (d[6] >> 1),
        d[3] + d[5] + d[1] + (d[1] >> 1),
    ];
    let f = [
        e[0] + e[6],
        e[1] + (e[7] >> 2),
        e[2] + e[4],
        e[3] + (e[5] >> 2),
        e[2] - e[4],
        (e[3] >> 2) - e[5],
        e[0] - e[6],
        e[7] - (e[1] >> 2),
    ];
    d.copy_from_slice(&[
        f[0] + f[7],
        f[2] + f[5],
        f[4] + f[3],
        f[6] + f[1],
        f[6] - f[1],
        f[4] - f[3],
        f[2] - f[5],
        f[0] - f[7],
    ]);
}

/// H.265 8.6.4.2: transMatrix. All its values are in its first column.
fn dct(size: usize, frequency: usize, position: usize) -> i32 {
    const FIRST_COLUMN: [i32; 32] = [
        64, 90, 90, 90, 89, 88, 87, 85, 83, 82, 80, 78, 75, 73, 70, 67, 64, 61, 57, 54, 50, 46, 43,
        38, 36, 31, 25, 22, 18, 13, 9, 4,
    ];
    // Row k is a cosine of k * (2 * position + 1) * pi / 64.
    let angle = frequency * (32 / size) * (2 * position + 1) % 128;
    let angle = angle.min(128 - angle);
    match angle {
        0..=31 => FIRST_COLUMN[angle],
        _ => -FIRST_COLUMN[64 - angle],
    }
}

fn h265_line(d: &mut [i32], dst: bool) {
    const DST: [[i32; 4]; 4] = [
        [29, 55, 74, 84],
        [74, 74, 0, -74],
        [84, -29, -74, 55],
        [55, -84, 74, -29],
    ];
    let coefficients = d.to_vec();
    for (position, out) in d.iter_mut().enumerate() {
        let terms = coefficients.iter().enumerate().map(|(frequency, c)| {
            c * match dst {
                true => DST[frequency][position],
                false => dct(coefficients.len(), frequency, position),
            }
        });
        *out = terms.sum();
    }
}

/// The residual from the coefficients, both row by row.
fn residual(
    codec: Codec,
    block: Block,
    coding: Coding,
    bit_depth: u8,
    coefficients: &[i32],
) -> Vec<i32> {
    let mut r = coefficients.to_vec();
    let size = block.size;
    let shift = 20 - bit_depth;
    match (coding, codec) {
        (Coding::Lossless, _) => {}
        (Coding::TransformSkip, _) => {
            let skip_shift = 5 + size.ilog2();
            for v in &mut r {
                *v = ((*v << skip_shift) + (1 << (shift - 1))) >> shift;
            }
        }
        (Coding::Transform, Codec::H264) => {
            let line = if size == 4 { h264_4 } else { h264_8 };
            lines(&mut r, size, false, line);
            lines(&mut r, size, true, line);
            r.iter_mut().for_each(|v| *v = (*v + 32) >> 6);
        }
        (Coding::Transform, Codec::H265) => {
            lines(&mut r, size, true, |d| h265_line(d, block.dst));
            for v in &mut r {
                *v = ((*v + 64) >> 7).clamp(-32768, 32767);
            }
            lines(&mut r, size, false, |d| h265_line(d, block.dst));
            let round = 1 << (shift - 1);
            r.iter_mut().for_each(|v| *v = (*v + round) >> shift);
        }
    }
    r
}

/// A sample of the picture, where rows of field macroblocks alternate.
/// `None` where the picture is cropped.
fn sample(a: &FrameAnalysis, image: &PlanarImage, block: Block, x: i32, y: i32) -> Option<i32> {
    let (_, sy) = match block.plane {
        0 => (0, 0),
        _ => shifts(image.subsampling),
    };
    let mut y = y;
    if block.field {
        let (crop, rows) = (a.crop_y as i32 >> sy, 16 >> sy);
        let (pair, row) = ((y + crop) / (2 * rows), (y + crop) % (2 * rows));
        y = pair * 2 * rows + row % rows * 2 + row / rows - crop;
    }
    let (width, height) = image.plane_dims(block.plane);
    if !(0..width as i32).contains(&x) || !(0..height as i32).contains(&y) {
        return None;
    }
    let i = y as usize * width as usize + x as usize;
    let plane = &image.planes[block.plane];
    Some(match image.bytes_per_sample() {
        1 => plane[i] as i32,
        _ => u16::from_le_bytes([plane[2 * i], plane[2 * i + 1]]) as i32,
    })
}

/// Checks a block with `predicted(x, y)` as the prediction of its samples.
fn check_block(
    picture: &Picture,
    block: Block,
    coefficients: &[i32],
    codings: &[Coding],
    reconstructed: &PlanarImage,
    predicted: impl Fn(i32, i32) -> Option<i32>,
    checked: &mut Checked,
) {
    let a = &picture.analysis;
    let max = (1 << reconstructed.bit_depth) - 1;
    let mut samples = Vec::with_capacity(coefficients.len());
    for i in 0..coefficients.len() {
        let x = block.x + (i % block.size) as i32;
        let y = block.y + (i / block.size) as i32;
        if let Some(sample) = sample(a, reconstructed, block, x, y) {
            samples.extend(predicted(x, y).map(|p| (i, p, sample)));
        }
    }
    let coding = codings.iter().position(|&coding| {
        let r = residual(
            a.codec,
            block,
            coding,
            reconstructed.bit_depth,
            coefficients,
        );
        let mut samples = samples.iter();
        samples.all(|&(i, p, sample)| (p + r[i]).clamp(0, max) == sample)
    });
    match coding {
        Some(i) if coefficients.iter().any(|&c| c != 0) => {
            checked.blocks[codings[i] as usize] += 1;
        }
        Some(_) => {}
        None => {
            checked.wrong += 1;
            if checked.first_wrong.is_empty() {
                checked.first_wrong = format!("picture {}: {block:?}", picture.tag);
            }
        }
    }
    checked.samples += samples.len();
}

/// All blocks of a picture. Each block has to follow from one of `codings`.
pub fn check(picture: &Picture, codings: &[Coding]) -> Checked {
    let a = &picture.analysis;
    let planes = a.coefficients.as_ref().expect("coefficients");
    let mut checked = Checked::default();
    let mut found = vec![0; planes.len()];
    for block in blocks(a, picture.image.subsampling, planes.len()) {
        let mut coefficients = vec![0; block.size * block.size];
        let size = block.size as i32;
        let (x, y) = (block.x..block.x + size, block.y..block.y + size);
        for c in planes[block.plane].in_rect(x, y) {
            coefficients[((c.y - block.y) * size + c.x - block.x) as usize] = c.value;
            found[block.plane] += 1;
        }
        let copied = copied_neighbours(a, block, picture.image.subsampling);
        // H.264 8.3.2.2.1 smooths the neighbours of 8x8 blocks.
        let smoothed = a.codec == Codec::H264 && size == 8;
        if let (Some(stage), Some(unfiltered)) = (&a.stages.predicted, &a.stages.unfiltered) {
            // H.264 8.5.15: the residual of these lossless blocks adds up, so
            // each sample is the one before it plus its coefficient.
            let adds_up = a.codec == Codec::H264 && codings == [Coding::Lossless];
            let predicted = |x, y| match copied.filter(|_| adds_up) {
                Some((Direction::Vertical, first)) if !(smoothed && y == first) => {
                    sample(a, unfiltered, block, x, y - 1)
                }
                Some((Direction::Horizontal, first)) if !(smoothed && x == first) => {
                    sample(a, unfiltered, block, x - 1, y)
                }
                _ => sample(a, stage, block, x, y),
            };
            check_block(
                picture,
                block,
                &coefficients,
                codings,
                unfiltered,
                predicted,
                &mut checked,
            );
        } else if let Some((direction, first)) = copied.filter(|_| !smoothed && !block.field) {
            // Without captured stages. H.265 8.4.4.2.6 smooths one border.
            let smooth = a.codec == Codec::H265 && size < 32;
            let predicted = |x, y| match direction {
                Direction::Vertical if smooth && x == block.x => None,
                Direction::Horizontal if smooth && y == block.y => None,
                Direction::Vertical => sample(a, &picture.image, block, x, first - 1),
                Direction::Horizontal => sample(a, &picture.image, block, first - 1, y),
            };
            check_block(
                picture,
                block,
                &coefficients,
                codings,
                &picture.image,
                predicted,
                &mut checked,
            );
        }
    }
    // Nothing outside the blocks. In a cropped picture some are not known.
    let coded_height = planes[0].row_starts.len() as u32 - 1;
    if (a.crop_x, a.crop_y, a.height) == (0, 0, coded_height) && a.width.is_multiple_of(16) {
        for (plane, found) in std::iter::zip(planes, found) {
            assert_eq!(plane.values.len(), found, "picture {}", picture.tag);
        }
    }
    checked
}

#[derive(Debug, Clone, Copy)]
enum Direction {
    Vertical,
    Horizontal,
}

/// The direction in which a block copies its neighbours, if its intra mode
/// does, and the first row or column of the prediction. H.264 predicts all
/// blocks of an Intra 16x16 or chroma macroblock together.
fn copied_neighbours(
    a: &FrameAnalysis,
    block: Block,
    chroma: Subsampling,
) -> Option<(Direction, i32)> {
    // Chroma has its own mode, but in H.264 4:4:4.
    let own_mode = block.plane > 0 && !(a.codec == Codec::H264 && chroma == Subsampling::Cs444);
    let (sx, sy) = if own_mode { shifts(chroma) } else { (0, 0) };
    let (x, y) = (block.x << sx, block.y << sy);
    let (x, y) = (x.try_into().ok()?, y.try_into().ok()?);
    let cu = a.cu_at(x, y)?;
    let pu = a.pus_of(cu).iter().find(|pu| pu.rect.contains(x, y))?;
    let intra = pu.intra?;
    // FFmpeg numbers the modes of Intra 16x16 like those of chroma.
    let (mode, vertical, horizontal, whole) = match a.codec {
        Codec::H265 if own_mode => return None,
        Codec::H265 => (intra.luma_mode, 26, 10, false),
        Codec::H264 if own_mode => (intra.chroma_mode, 2, 1, true),
        Codec::H264 if a.pus_of(cu).len() == 1 => (intra.luma_mode, 2, 1, true),
        Codec::H264 => (intra.luma_mode, 0, 1, false),
    };
    let start = |block: i32, cu: u16, shift: i32| if whole { cu as i32 >> shift } else { block };
    match mode {
        m if m == vertical => Some((Direction::Vertical, start(block.y, cu.rect.y, sy))),
        m if m == horizontal => Some((Direction::Horizontal, start(block.x, cu.rect.x, sx))),
        _ => None,
    }
}

pub const CAPTURE: Capture = Capture {
    stages: true,
    loop_filter: false,
    coefficients: true,
};

fn check_file(name: &str, codings: &[Coding]) -> Checked {
    let mut sum = Checked::default();
    for picture in &decode_file(fixture(name), CAPTURE).0 {
        let checked = check(picture, codings);
        assert_eq!(checked.wrong, 0, "{name} {}", checked.first_wrong);
        sum.samples += checked.samples;
        for (sum, n) in std::iter::zip(&mut sum.blocks, checked.blocks) {
            *sum += n;
        }
    }
    println!("{name}: {sum:?}");
    sum
}

#[test]
fn h264_coefficients_give_the_residual() {
    for name in [
        "h264_prog.264",
        "h264_422.264",
        "h264_mbaff.264",
        "h264_field_macroblocks.264",
        "h264_cropped_all_sides.264",
    ] {
        let checked = check_file(name, &[Coding::Transform]);
        assert!(checked.blocks[0] > 1_000, "{name}: {checked:?}");
    }
}

#[test]
fn h265_coefficients_give_the_residual() {
    for name in [
        "hevc_8bit.265",
        "hevc_444.265",
        "hevc_scaling_lists.265",
        "hevc_cropped_all_sides.265",
    ] {
        let checked = check_file(name, &[Coding::Transform]);
        assert!(checked.blocks[0] > 500, "{name}: {checked:?}");
    }
}

/// These have no captured prediction; it is a copy of the neighbours.
#[test]
fn coefficients_of_deep_samples() {
    for name in ["h264_444_10bit.264", "hevc_10bit_unfiltered.265"] {
        let checked = check_file(name, &[Coding::Transform]);
        assert!(checked.blocks[0] > 50, "{name}: {checked:?}");
    }
}

#[test]
fn coefficients_without_a_transform() {
    let codings = [Coding::Transform, Coding::TransformSkip];
    let checked = check_file("hevc_transform_skip.265", &codings);
    assert!(checked.blocks[1] > 100, "{checked:?}");
    for name in ["h264_lossless.264", "hevc_lossless.265"] {
        let checked = check_file(name, &[Coding::Lossless]);
        assert!(checked.blocks[2] > 1_000, "{name}: {checked:?}");
    }
}

/// H.265 7.4.9.8: a coded block has at least one coefficient.
#[test]
fn h265_coded_blocks_have_coefficients() {
    for name in ["hevc_8bit.265", "hevc_10bit.mkv", "hevc_444.265"] {
        let mut coded = [0; 2];
        for picture in &decode_file(fixture(name), CAPTURE).0 {
            let a = &picture.analysis;
            let luma = &a.coefficients.as_ref().expect("coefficients")[0];
            for tu in &a.tus {
                let (x, y) = a.transform_block(tu);
                let found = luma.in_rect(x, y).next().is_some();
                assert_eq!(found, tu.cbf_luma, "{name} {}: {tu:?}", picture.tag);
                coded[found as usize] += 1;
            }
        }
        assert!(coded[0] > 100 && coded[1] > 100, "{name}: {coded:?}");
    }
}
