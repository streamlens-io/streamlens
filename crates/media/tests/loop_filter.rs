//! The captured loop filter decisions against the pixels that the filters
//! changed, and against the block types that the strengths follow from.

mod common;

use common::{decode_file, fixture};
use streamlens_media::Picture;
use streamlens_types::{Capture, Codec, DeblockedEdge, FrameAnalysis, PredMode, Sao};

#[derive(Debug, Default)]
pub struct Checked {
    /// Luma samples that the filters changed.
    pub changed: usize,
    /// Of them, those next to a deblocked edge.
    pub deblocked: usize,
    /// Edges per strength.
    pub edges: [usize; 5],
    /// Superblocks with SAO on luma.
    pub sao: usize,
    pub field_macroblocks: usize,
}

fn is_intra(a: &FrameAnalysis, x: i32, y: i32) -> Option<bool> {
    let cu = a.cu_at(x.try_into().ok()?, y.try_into().ok()?)?;
    Some(matches!(cu.pred, PredMode::Intra | PredMode::Pcm))
}

/// Whether the row belongs to a pair of field macroblocks.
fn is_field(a: &FrameAnalysis, x: i32, y: i32) -> bool {
    let at = |x: i32, y: i32| a.superblock_at(x.try_into().ok()?, y.try_into().ok()?);
    at(x, y).is_some_and(|sb| sb.field)
}

/// The rows of the picture that the filter can change across an edge, or, for
/// a vertical edge, the rows along it. Rows of field macroblocks alternate.
fn rows(a: &FrameAnalysis, e: &DeblockedEdge, reach: i32) -> Vec<i32> {
    let (x, y, crop) = (e.x as i32, e.y as i32, a.crop_y as i32);
    let (pair, row) = ((y + crop) & !31, (y + crop) & 31);
    let field = is_field(a, x, y);
    let (first, step) = match field {
        true => (pair + row % 16 * 2 + row / 16 - crop, 2),
        false => (y, 1),
    };
    if e.vertical {
        (0..e.len as i32).map(|i| first + i * step).collect()
    } else if !field && row == 0 && is_field(a, x, y - 1) {
        // Filtered once per field (H.264 8.7.1), so twice as far.
        (y - 2 * reach..y + 2 * reach).collect()
    } else {
        (-reach..reach).map(|i| first + i * step).collect()
    }
}

/// The luma samples that the deblocking filter can have changed.
fn deblocked_samples(a: &FrameAnalysis) -> Vec<bool> {
    let (width, height) = (a.width as i32, a.height as i32);
    let mut samples = vec![false; (width * height) as usize];
    for e in a.deblocked_edges() {
        // H.264 8.7.2: bS below 4 changes two samples on each side, others
        // three. H.265 8.7.2: three at most.
        let weak = a.codec == Codec::H264 && e.strength < 4;
        let reach = if weak { 2 } else { 3 };
        let x = e.x as i32;
        let cols = match e.vertical {
            true => x - reach..x + reach,
            false => x..x + e.len as i32,
        };
        for y in rows(a, &e, reach)
            .into_iter()
            .filter(|y| (0..height).contains(y))
        {
            for x in cols.clone().filter(|x| (0..width).contains(x)) {
                samples[(y * width + x) as usize] = true;
            }
        }
    }
    samples
}

/// Every luma sample that differs between the unfiltered and the decoded
/// picture is near a deblocked edge, or its CTU has SAO on.
fn check_changed_samples(picture: &Picture, checked: &mut Checked) {
    let a = &picture.analysis;
    let Some(unfiltered) = &a.stages.unfiltered else {
        return;
    };
    let (width, height) = (a.width as i32, a.height as i32);
    let near = deblocked_samples(a);
    // Edges in the part that is cropped off can reach into the picture, and
    // of a pair of field macroblocks the lower one can be cropped off.
    let cropped = |at: i32, crop: u32| crop > 0 && at < 6;
    let pair_rows = (height + a.crop_y as i32) / 32 * 32 - a.crop_y as i32;
    for (i, (u, d)) in std::iter::zip(&unfiltered.planes[0], &picture.image.planes[0]).enumerate() {
        let (x, y) = (i as i32 % width, i as i32 / width);
        if u == d || cropped(x, a.crop_x) || cropped(y, a.crop_y) || x >= width - 3 {
            continue;
        }
        if y >= pair_rows - 4 && is_field(a, x, pair_rows) || y >= height - 3 {
            continue;
        }
        let sao = a.sao_at(x as u16, y as u16);
        let sao = sao.is_some_and(|sao| sao[0] != Sao::Off);
        assert!(near[i] || sao, "picture {}: ({x}, {y})", picture.tag);
        checked.changed += 1;
        checked.deblocked += near[i] as usize;
    }
}

/// H.264 8.7.2.1, H.265 8.7.2: the largest strengths follow from the block
/// types on both sides of an edge alone.
fn check_strengths(picture: &Picture, checked: &mut Checked) {
    let a = &picture.analysis;
    for e in a.deblocked_edges() {
        checked.edges[e.strength as usize] += 1;
        let (x, y) = (e.x as i32, e.y as i32);
        let coded = (x + a.crop_x as i32, y + a.crop_y as i32);
        let at = format!("picture {}: {e:?}", picture.tag);
        let across = if e.vertical { coded.0 } else { coded.1 };
        let field = is_field(a, x, y);
        // The blocks on the other side; one per field if only that side is a
        // pair of field macroblocks (H.264 6.4.12.2).
        let (pair, row) = (y - coded.1 % 32, coded.1 % 32);
        let mut others = Vec::new();
        if a.codec == Codec::H265 || across % 16 != 0 {
            others.push(if e.vertical { (x - 1, y) } else { (x, y - 1) });
        } else if e.vertical {
            match (field, is_field(a, x - 1, y)) {
                (true, false) => others.push((x - 1, pair + row % 16 / 8 * 16)),
                (false, true) => others.extend([(x - 1, pair), (x - 1, pair + 16)]),
                _ => others.push((x - 1, y)),
            }
        } else if field {
            match is_field(a, x, pair - 1) {
                true => others.push((x, pair + row - 17)),
                false => others.push((x, pair - 1)),
            }
        } else {
            others.push((x, y - 1));
            if row == 0 && is_field(a, x, y - 1) {
                others.push((x, y - 17));
            }
        }
        let others: Option<Vec<bool>> = others.iter().map(|&(x, y)| is_intra(a, x, y)).collect();
        let Some(others) = others else {
            continue; // in the part that is cropped off
        };
        let intra = others.contains(&true) || is_intra(a, x, y).unwrap();
        if a.codec == Codec::H265 {
            assert_eq!(across % 8, 0, "{at}");
            assert_eq!(e.strength == 2, intra, "{at}");
            assert!(e.strength <= 2, "{at}");
            continue;
        }
        let per_field = field || is_field(a, x, y - 1) && row == 0;
        let strongest = if across % 16 != 0 || !e.vertical && per_field {
            3
        } else {
            4
        };
        assert_eq!(e.strength == strongest, intra, "{at}");
        assert!(e.strength <= if intra { strongest } else { 2 }, "{at}");
    }
}

pub fn check(picture: &Picture) -> Checked {
    let mut checked = Checked::default();
    check_changed_samples(picture, &mut checked);
    check_strengths(picture, &mut checked);
    let sao = &picture.analysis.loop_filter.as_ref().unwrap().sao;
    let superblocks = &picture.analysis.superblocks;
    checked.field_macroblocks = superblocks.iter().filter(|sb| sb.field).count();
    checked.sao = sao.iter().filter(|sao| sao[0] != Sao::Off).count();
    checked
}

pub const CAPTURE: Capture = Capture {
    stages: true,
    loop_filter: true,
    coefficients: false,
};

fn check_fixture(name: &str) -> Checked {
    let mut sum = Checked::default();
    for picture in &decode_file(fixture(name), CAPTURE).0 {
        let checked = check(picture);
        sum.changed += checked.changed;
        sum.deblocked += checked.deblocked;
        sum.edges = std::array::from_fn(|i| sum.edges[i] + checked.edges[i]);
        sum.sao += checked.sao;
        sum.field_macroblocks += checked.field_macroblocks;
    }
    println!("{name}: {sum:?}");
    sum
}

#[test]
fn h264_filtered_samples_are_near_edges() {
    for name in [
        "h264_prog.264",
        "h264_interlaced.264",
        "h264_field_macroblocks.264",
        "h264_partitions.mp4",
        "h264_422.264",
        "h264_cropped_all_sides.264",
    ] {
        let checked = check_fixture(name);
        assert!(checked.changed > 10_000, "{name}: {checked:?}");
        assert!(checked.edges[1..].iter().all(|n| *n > 0), "{name}");
        let fields = name == "h264_field_macroblocks.264";
        assert_eq!(checked.field_macroblocks > 0, fields, "{name}");
    }
}

/// The decoder has no unfiltered picture of these formats.
#[test]
fn h264_strengths_without_stages() {
    for name in ["h264_444.264", "h264_422_10bit.264"] {
        let checked = check_fixture(name);
        assert!(checked.edges[1..].iter().all(|n| *n > 0), "{name}");
    }
}

#[test]
fn h265_filtered_samples_are_near_edges_or_have_sao() {
    for name in [
        "hevc_8bit.265",
        "hevc_slices.265",
        "hevc_cropped_all_sides.265",
        "hevc_scaling_lists_444.265",
    ] {
        let checked = check_fixture(name);
        assert!(checked.deblocked > 10_000, "{name}: {checked:?}");
        assert!(checked.edges[1] > 0 && checked.edges[2] > 0, "{name}");
        assert!(checked.sao > 0, "{name}");
    }
    let checked = check_fixture("hevc_10bit.mkv");
    assert!(checked.edges[1] > 0 && checked.edges[2] > 0 && checked.sao > 0);
}

/// The streams were made without deblocking and SAO.
#[test]
fn no_strengths_when_the_filters_are_off() {
    for name in ["h264_mbaff.264", "h264_cropped.264", "hevc_444.265"] {
        let checked = check_fixture(name);
        assert_eq!(checked.edges, [0; 5], "{name}");
        assert_eq!((checked.changed, checked.sao), (0, 0), "{name}");
    }
}

/// Without a slice or tile that turns the filter off, an intra block has the
/// largest strength at all its edges inside the picture.
#[test]
fn intra_blocks_have_the_largest_strength_on_all_edges() {
    for (name, strongest) in [("h264_prog.264", 4), ("hevc_8bit.265", 2)] {
        let mut blocks = 0;
        for picture in &decode_file(fixture(name), CAPTURE).0 {
            let a = &picture.analysis;
            for cu in a.cus.iter().filter(|cu| cu.pred == PredMode::Intra) {
                let (x, y) = (cu.rect.x, cu.rect.y);
                for i in (0..cu.rect.w.min(cu.rect.h)).step_by(4) {
                    let left = a.edge_strengths_at(x, y + i).unwrap().left;
                    let top = a.edge_strengths_at(x + i, y).unwrap().top;
                    assert_eq!(left, if x == 0 { 0 } else { strongest }, "{name}");
                    assert_eq!(top, if y == 0 { 0 } else { strongest }, "{name}");
                    if a.codec == Codec::H264 {
                        let left = a.edge_strengths_at(x + 8, y + i).unwrap().left;
                        let top = a.edge_strengths_at(x + i, y + 8).unwrap().top;
                        assert_eq!((left, top), (3, 3), "{name}");
                    }
                }
                blocks += 1;
            }
        }
        assert!(blocks > 1000, "{name}: {blocks}");
    }
}

/// H.265 8.7.3, for samples whose surroundings are not deblocked: there, the
/// unfiltered picture is the input of SAO. The encoder turned the filters off
/// at the borders of slices.
#[test]
fn h265_sao_parameters_give_the_decoded_samples() {
    let (mut band, mut edge) = (0, 0);
    for picture in &decode_file(fixture("hevc_slices.265"), CAPTURE).0 {
        let a = &picture.analysis;
        let deblocked = deblocked_samples(a);
        let unfiltered = &a.stages.unfiltered.as_ref().unwrap().planes[0];
        let (width, height) = (a.width as usize, a.height as usize);
        for i in (1..height - 1).flat_map(|y| y * width + 1..(y + 1) * width - 1) {
            let around = [i - width, i, i + width].map(|i| &deblocked[i - 1..=i + 1]);
            let slice = |i| {
                let sb = a.superblock_at((i % width) as u16, (i / width) as u16);
                sb.unwrap().slice_index
            };
            if around.concat().contains(&true) || slice(i - width) != slice(i + width) {
                continue;
            }
            let sample = unfiltered[i] as i32;
            let offset = match a.sao_at((i % width) as u16, (i / width) as u16).unwrap()[0] {
                Sao::Off => 0,
                Sao::Band { position, offsets } => {
                    let index = (sample as usize / 8 + 32 - position as usize) % 32;
                    offsets.get(index).copied().unwrap_or(0)
                }
                Sao::Edge { class, offsets } => {
                    let step = [1, width, width + 1, width - 1][class as usize];
                    let sign = |i: usize| (sample - unfiltered[i] as i32).signum();
                    let [min, concave, convex, max] = offsets;
                    let shapes = [min, concave, 0, convex, max];
                    shapes[(sign(i - step) + sign(i + step) + 2) as usize]
                }
            };
            let expected = (sample + offset as i32).clamp(0, 255);
            assert_eq!(picture.image.planes[0][i] as i32, expected, "sample {i}");
            match a.sao_at((i % width) as u16, (i / width) as u16).unwrap()[0] {
                Sao::Band { .. } if offset != 0 => band += 1,
                Sao::Edge { .. } if offset != 0 => edge += 1,
                _ => {}
            }
        }
    }
    println!("band offset {band} samples, edge offset {edge}");
    assert!(band > 100 && edge > 100, "band {band}, edge {edge}");
}
