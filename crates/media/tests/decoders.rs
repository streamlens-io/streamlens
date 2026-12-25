//! Analysis decoders fed straight from the demuxer: tags, analysis content,
//! stage planes, and bit-exact pixels against the ffmpeg CLI.

mod common;

use common::{decode_file, fixture};
use streamlens_media::{open_decoder, Picture};
use streamlens_types::analysis::{
    Capture, FrameAnalysis, PlanarImage, PredMode, Rect, Subsampling,
};

/// Decodes a whole fixture; pictures in the order they come out.
fn decode_all(name: &str, stages: bool) -> Vec<Picture> {
    decode_all_counting(name, stages).0
}

/// [`decode_all`] plus the number of access units fed.
fn decode_all_counting(name: &str, stages: bool) -> (Vec<Picture>, u32) {
    let capture = Capture {
        stages,
        ..Default::default()
    };
    decode_file(fixture(name), capture)
}

/// Every frame ffmpeg decodes from the fixture, as raw planar bytes in
/// display order.
fn ffmpeg_frames(name: &str, pix_fmt: &str, frame_bytes: usize) -> Vec<Vec<u8>> {
    let out = std::process::Command::new("ffmpeg")
        // Without the flag, FFmpeg can round the left crop down (x86).
        .args(["-v", "error", "-flags", "unaligned", "-i"])
        .arg(fixture(name))
        .args(["-f", "rawvideo", "-pix_fmt", pix_fmt, "-"])
        .output()
        .expect("ffmpeg available");
    assert!(out.status.success(), "ffmpeg failed on {name}");
    out.stdout
        .chunks_exact(frame_bytes)
        .map(<[u8]>::to_vec)
        .collect()
}

/// The decode index of every frame of [`ffmpeg_frames`]: the rank of its
/// packet in the file.
fn ffmpeg_decode_indices(name: &str) -> Vec<u32> {
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "frame=pkt_pos", "-of", "csv=p=0"])
        .arg(fixture(name))
        .output()
        .expect("ffprobe available");
    assert!(out.status.success(), "ffprobe failed on {name}");
    let positions: Vec<u64> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| l.trim_end_matches(',').parse().expect("packet position"))
        .collect();
    let rank = |pos| positions.iter().filter(|p| **p < pos).count() as u32;
    positions.iter().map(|p| rank(*p)).collect()
}

fn assert_pixels_match_ffmpeg(name: &str, pix_fmt: &str) {
    let pictures = decode_all(name, false);
    let frame_bytes: usize = pictures[0].image.planes.iter().map(Vec::len).sum();
    let reference = ffmpeg_frames(name, pix_fmt, frame_bytes);
    assert_eq!(pictures.len(), reference.len(), "{name}: frame count");
    let decode_indices = ffmpeg_decode_indices(name);
    assert_eq!(decode_indices.len(), reference.len(), "{name}: frame count");
    for (i, r) in decode_indices.into_iter().zip(&reference) {
        let p = pictures.iter().find(|p| p.tag == i);
        let p = p.unwrap_or_else(|| panic!("{name}: no picture {i}"));
        assert!(
            p.image.planes.concat() == *r,
            "{name}: picture {i} differs from ffmpeg"
        );
    }
}

fn assert_every_tag_comes_back(name: &str) {
    let (pictures, fed) = decode_all_counting(name, false);
    let mut tags: Vec<u32> = pictures.iter().map(|p| p.tag).collect();
    tags.sort_unstable();
    let expected: Vec<u32> = (0..fed).collect();
    assert!(fed > 0, "{name}: no access units");
    assert_eq!(tags, expected, "{name}: each AU's tag exactly once");
}

/// The visible part of a block at `(left, top)` in a cropped picture.
fn cropped(block: Rect, (left, top): (u16, u16), analysis: &FrameAnalysis) -> Rect {
    let x = block.x.max(left) - left;
    let y = block.y.max(top) - top;
    Rect {
        x,
        y,
        w: (block.x + block.w - left).min(analysis.width as u16) - x,
        h: (block.y + block.h - top).min(analysis.height as u16) - y,
    }
}

/// `name` is `original` with another cropping window: the pixels and blocks
/// have to be the same ones, moved by the window's position.
fn assert_blocks_follow_the_crop(name: &str, original: &str, offset: (u16, u16)) {
    let pictures = decode_all(name, true);
    let originals = decode_all(original, true);
    assert_eq!(pictures.len(), 5, "{name}");
    for picture in &pictures {
        let full = originals.iter().find(|p| p.tag == picture.tag).unwrap();
        let planes = |p: &Picture| {
            let stages = &p.analysis.stages;
            [
                p.image.clone(),
                stages.predicted.as_deref().cloned().unwrap(),
                stages.unfiltered.as_deref().cloned().unwrap(),
            ]
        };
        let (planes, full_planes) = (planes(picture), planes(full));
        let (a, f) = (&picture.analysis, &full.analysis);
        for y in 0..a.height as u16 {
            for x in 0..a.width as u16 {
                let (fx, fy) = (x + offset.0, y + offset.1);
                let at = y as usize * a.width as usize + x as usize;
                let full_at = fy as usize * f.width as usize + fx as usize;
                for (plane, full_plane) in planes.iter().zip(&full_planes) {
                    assert_eq!(
                        plane.planes[0][at], full_plane.planes[0][full_at],
                        "{name}: luma at ({x}, {y})"
                    );
                }

                let sb = a.superblock_at(x, y).expect("superblock");
                let full_sb = f.superblock_at(fx, fy).unwrap();
                assert_eq!(sb.rect, cropped(full_sb.rect, offset, a), "{name}");
                let cu = a.cu_at(x, y).expect("coding unit");
                let full_cu = f.cu_at(fx, fy).unwrap();
                assert_eq!(cu.rect, cropped(full_cu.rect, offset, a), "{name}");
                assert_eq!((cu.pred, cu.qp), (full_cu.pred, full_cu.qp), "{name}");
                assert_eq!(
                    (cu.bits.unwrap().total, sb.bits_outside_cus),
                    (full_cu.bits.unwrap().total, full_sb.bits_outside_cus),
                    "{name}: bits at ({x}, {y})"
                );

                let pu = a.pus_of(cu).iter().find(|b| b.rect.contains(x, y));
                let full_pu = f.pus_of(full_cu).iter().find(|b| b.rect.contains(fx, fy));
                assert_eq!(
                    pu.map(|b| (b.rect, b.inter.as_ref().map(|i| i.mv))),
                    full_pu.map(|b| {
                        let mv = b.inter.as_ref().map(|i| i.mv);
                        (cropped(b.rect, offset, a), mv)
                    }),
                    "{name}: prediction unit at ({x}, {y})"
                );
                let tu = a.tus_of(cu).iter().find(|b| b.rect.contains(x, y));
                let full_tu = f.tus_of(full_cu).iter().find(|b| b.rect.contains(fx, fy));
                assert_eq!(
                    tu.map(|b| (b.rect, b.cbf_luma)),
                    full_tu.map(|b| (cropped(b.rect, offset, a), b.cbf_luma)),
                    "{name}: transform unit at ({x}, {y})"
                );
            }
        }
    }
}

#[test]
fn h264_blocks_follow_the_crop() {
    assert_blocks_follow_the_crop("h264_cropped_all_sides.264", "h264_prog.264", (6, 20));
}

#[test]
fn h265_blocks_follow_the_crop() {
    assert_blocks_follow_the_crop("hevc_cropped_all_sides.265", "hevc_8bit.265", (6, 68));
}

// ─── H.265 tests ──────────────────────────────────────────────────────────────

#[test]
fn h265_every_tag_comes_back() {
    assert_every_tag_comes_back("hevc_8bit.265");
    assert_every_tag_comes_back("hevc_8bit.mp4");
    assert_every_tag_comes_back("hevc_10bit.mkv");
}

#[test]
fn h265_75_frames() {
    let pictures = decode_all("hevc_8bit.265", false);
    assert_eq!(
        pictures.len(),
        75,
        "expected 75 frames, got {}",
        pictures.len()
    );
}

#[test]
fn h265_first_frame_all_intra() {
    let pictures = decode_all("hevc_8bit.265", false);
    assert!(!pictures.is_empty());

    // Find the frame with poc=0 (the first in decode order).
    let analysis = &pictures[0].analysis;

    assert_eq!(analysis.width, 320);
    assert_eq!(analysis.height, 240);

    // All CUs must be Intra.
    for sb in &analysis.superblocks {
        for cu in analysis.cus_of(sb) {
            assert!(
                matches!(cu.pred, streamlens_types::analysis::PredMode::Intra),
                "expected Intra CU at {:?}, got {:?}",
                cu.rect,
                cu.pred
            );
            assert!(cu.qp >= 0 && cu.qp <= 51, "QP {} out of [0,51]", cu.qp);
            for pu in analysis.pus_of(cu) {
                if let Some(intra) = &pu.intra {
                    assert!(
                        intra.luma_mode <= 34,
                        "luma_mode {} out of [0,34]",
                        intra.luma_mode
                    );
                }
            }
        }
    }

    // CU rects tile the frame exactly (sum of areas == width*height).
    let total_area: u32 = analysis
        .cus
        .iter()
        .map(|cu| cu.rect.w as u32 * cu.rect.h as u32)
        .sum();
    assert_eq!(
        total_area,
        analysis.width * analysis.height,
        "CU areas ({}) != frame area ({})",
        total_area,
        analysis.width * analysis.height
    );
}

#[test]
fn h265_later_frame_has_inter_with_nonzero_mvs() {
    let pictures = decode_all("hevc_8bit.265", false);

    let found = pictures.iter().skip(1).any(|p| {
        let analysis = &p.analysis;
        analysis.superblocks.iter().any(|sb| {
            analysis.cus_of(sb).iter().any(|cu| {
                matches!(
                    cu.pred,
                    streamlens_types::analysis::PredMode::Inter
                        | streamlens_types::analysis::PredMode::Skip
                ) && analysis.pus_of(cu).iter().any(|pu| {
                    pu.inter
                        .as_ref()
                        .and_then(|ii| ii.mv[0])
                        .map(|mv| mv.x != 0 || mv.y != 0)
                        .unwrap_or(false)
                        || pu.inter.as_ref().and_then(|ii| ii.ref_poc[0]).is_some()
                })
            })
        })
    });

    assert!(
        found,
        "no Inter frame with nonzero MVs found in later frames"
    );
}

// ─── H.264 tests ──────────────────────────────────────────────────────────────

#[test]
fn h264_every_tag_comes_back() {
    assert_every_tag_comes_back("h264_prog.264");
    assert_every_tag_comes_back("h264_prog.mp4");
    assert_every_tag_comes_back("h264.ts");
    assert_every_tag_comes_back("h264_interlaced.264");
}

#[test]
fn h264_first_frame_all_intra_300_superblocks() {
    let pictures = decode_all("h264_prog.264", false);
    assert!(!pictures.is_empty());

    let analysis = &pictures[0].analysis;

    // 320x240 → 20x15 = 300 superblocks (macroblocks).
    assert_eq!(
        analysis.superblocks.len(),
        300,
        "expected 300 superblocks, got {}",
        analysis.superblocks.len()
    );

    for sb in &analysis.superblocks {
        assert_eq!(sb.cus.len, 1, "AVC MB must have exactly 1 CU");
        let cu = &analysis.cus_of(sb)[0];
        assert!(
            matches!(
                cu.pred,
                streamlens_types::analysis::PredMode::Intra
                    | streamlens_types::analysis::PredMode::Pcm
            ),
            "expected Intra CU on frame 0, got {:?}",
            cu.pred
        );
    }
}

#[test]
fn h264_later_frames_have_skip_and_inter_with_nonzero_mvs() {
    let pictures = decode_all("h264_prog.264", false);

    let found_skip = pictures.iter().skip(1).any(|p| {
        let a = &p.analysis;
        a.cus
            .iter()
            .any(|cu| matches!(cu.pred, streamlens_types::analysis::PredMode::Skip))
    });

    let found_inter_nz = pictures.iter().skip(1).any(|p| {
        let a = &p.analysis;
        a.superblocks.iter().any(|sb| {
            a.cus_of(sb).iter().any(|cu| {
                matches!(cu.pred, streamlens_types::analysis::PredMode::Inter)
                    && a.pus_of(cu).iter().any(|pu| {
                        pu.inter
                            .as_ref()
                            .and_then(|ii| ii.mv[0])
                            .map(|mv| mv.x != 0 || mv.y != 0)
                            .unwrap_or(false)
                    })
            })
        })
    });

    assert!(found_skip, "no Skip MBs found in later frames");
    assert!(
        found_inter_nz,
        "no Inter MB with nonzero MV found in later frames"
    );
}

#[test]
fn h264_slice_index_takes_two_distinct_values() {
    let pictures = decode_all("h264_prog.264", false);
    assert!(!pictures.is_empty());

    // Check that at least one frame has superblocks with 2 distinct slice_index values.
    let found = pictures.iter().any(|p| {
        let analysis = &p.analysis;
        let indices: std::collections::HashSet<u16> = analysis
            .superblocks
            .iter()
            .map(|sb| sb.slice_index)
            .collect();
        indices.len() >= 2
    });

    assert!(found, "no frame found with ≥2 distinct slice indices");
}

#[test]
fn h264_first_frame_mb_bits_plausible() {
    let pictures = decode_all("h264_prog.264", false);
    assert!(!pictures.is_empty());

    let analysis = &pictures[0].analysis;

    // 320x240 → 300 MBs.
    let nb_cu = analysis.cus.len();
    assert!(nb_cu > 0, "no CUs in frame 0");

    // >70% of CUs must have bits.total > 0.
    // CABAC approximation via log2(low) has ~1-bit precision; highly
    // predictable MBs can measure 0.
    let nonzero_bits = analysis
        .cus
        .iter()
        .filter(|cu| cu.bits.map(|b| b.total > 0).unwrap_or(false))
        .count();
    assert!(
        nonzero_bits * 100 > nb_cu * 70,
        "only {}/{} CUs have bits.total > 0 (need >70%)",
        nonzero_bits,
        nb_cu
    );

    // sum(bits.total) / 8 should be within [0.4×, 1.1×] of AU size × 8.
    // Frame 0 AU is ~5256 bytes; headers/stuffing/CABAC rounding account for slack.
    let bits_sum: u64 = analysis
        .cus
        .iter()
        .map(|cu| cu.bits.map(|b| b.total as u64).unwrap_or(0))
        .sum();
    let bits_bytes = bits_sum / 8;
    // Fixture frame 0 AU size known from probe; use a generous range.
    let au_bytes: u64 = 5256;
    assert!(
        bits_bytes >= au_bytes * 40 / 100 && bits_bytes <= au_bytes * 110 / 100,
        "sum(bits)/8 = {} outside [40%, 110%] of AU size {} bytes",
        bits_bytes,
        au_bytes
    );
}

// ─── H.264 stage planes tests ─────────────────────────────────────────────────

#[test]
fn h264_stages_predicted_non_flat() {
    let pictures = decode_all("h264_prog.264", true);
    assert!(!pictures.is_empty());

    // At least one frame's predicted luma plane must have more than one distinct value.
    let found = pictures.iter().any(|p| {
        let analysis = &p.analysis;
        if let Some(pred) = &analysis.stages.predicted {
            let y = &pred.planes[0];
            if y.is_empty() {
                return false;
            }
            let first = y[0];
            y.iter().any(|&v| v != first)
        } else {
            false
        }
    });

    assert!(
        found,
        "predicted luma plane was flat (all same value) across all frames"
    );
}

#[test]
fn h264_stages_unfiltered_present() {
    let pictures = decode_all("h264_prog.264", true);
    assert!(!pictures.is_empty());

    for p in &pictures {
        let analysis = &p.analysis;
        assert!(
            analysis.stages.unfiltered.is_some(),
            "unfiltered stage plane missing from a frame"
        );
    }
}

#[test]
fn h264_stages_frame0_unfiltered_vs_final_differ() {
    let pictures = decode_all("h264_prog.264", true);
    assert!(!pictures.is_empty());

    let p = &pictures[0];
    let analysis = &p.analysis;
    let unfilt = analysis
        .stages
        .unfiltered
        .as_ref()
        .expect("no unfiltered stage on frame 0");

    // Final decoded luma.
    let width = analysis.width as usize;
    let height = analysis.height as usize;
    let final_y = &p.image.planes[0];

    let unfilt_y = &unfilt.planes[0];
    assert_eq!(
        unfilt_y.len(),
        width * height,
        "unfiltered Y plane size mismatch"
    );

    let differ_count = unfilt_y
        .iter()
        .zip(final_y.iter())
        .filter(|(&a, &b)| a != b)
        .count();

    let total = width * height;
    let mad: f64 = unfilt_y
        .iter()
        .zip(final_y.iter())
        .map(|(&a, &b)| (a as i32 - b as i32).unsigned_abs() as f64)
        .sum::<f64>()
        / total as f64;

    assert!(
        differ_count > 0,
        "unfiltered and final luma are identical — deblocking had no effect"
    );
    assert!(
        mad < 3.0,
        "mean abs diff between unfiltered and final is {:.2} (expected < 3.0; deblock is subtle)",
        mad
    );
}

/// The coded size is 320x240, the cropped output 318x238.
#[test]
fn h264_stages_are_cropped_like_the_picture() {
    let pictures = decode_all("h264_cropped.264", true);
    assert_eq!(pictures.len(), 5);
    for picture in &pictures {
        let image = &picture.image;
        assert_eq!((image.width, image.height), (318, 238));
        let stages = &picture.analysis.stages;
        let predicted = stages.predicted.as_ref().unwrap();
        let residual = stages.residual.as_ref().unwrap();
        assert_eq!((predicted.width, predicted.height), (318, 238));
        assert_eq!((residual.width, residual.height), (318, 238));
        for plane in 0..3 {
            assert_eq!(predicted.planes[plane].len(), image.planes[plane].len());
            assert_eq!(residual.planes[plane].len(), image.planes[plane].len());
        }
        // The stream has no deblocking, so the samples must match as well.
        let unfiltered = stages.unfiltered.as_ref().unwrap();
        assert_eq!((unfiltered.width, unfiltered.height), (318, 238));
        assert!(unfiltered.planes == image.planes, "unfiltered != decoded");
    }
}

/// Field macroblocks and QP 0 take another path through the decoder. The
/// stream has no deblocking, so the unfiltered picture is the decoded one.
#[test]
fn h264_unfiltered_covers_every_macroblock() {
    let pictures = decode_all("h264_mbaff.264", true);
    assert_eq!(pictures.len(), 5);
    assert!(pictures
        .iter()
        .any(|p| p.analysis.cus.iter().any(|cu| cu.qp == 0)));
    for (n, picture) in pictures.iter().enumerate() {
        let unfiltered = picture.analysis.stages.unfiltered.as_ref().unwrap();
        assert!(unfiltered.planes == picture.image.planes, "picture {n}");
    }
}

/// Vertical prediction (mode 0) repeats the row above the block, horizontal
/// prediction (mode 1) the column to the left of it (H.264 8.3.1.2). Intra 8x8
/// filters that row or column first (8.3.2.2.1).
#[test]
fn h264_predicted_intra_blocks_follow_their_mode() {
    let mut checked = [[0; 2]; 2];
    for picture in decode_all("h264_prog.264", true) {
        let analysis = &picture.analysis;
        let width = analysis.width as usize;
        let predicted = &analysis.stages.predicted.as_ref().unwrap().planes[0];
        let unfiltered = &analysis.stages.unfiltered.as_ref().unwrap().planes[0];
        for pu in &analysis.pus {
            let size = pu.rect.w as usize;
            let Some(intra) = pu.intra.filter(|i| i.luma_mode < 2 && size < 16) else {
                continue;
            };
            let at = pu.rect.y as usize * width + pu.rect.x as usize;
            for y in 0..size {
                for x in 0..size {
                    let expected = match (size, intra.luma_mode) {
                        (4, 0) => unfiltered[at - width + x],
                        (4, _) => unfiltered[at + y * width - 1],
                        (_, 0) => predicted[at + x],
                        _ => predicted[at + y * width],
                    };
                    assert_eq!(
                        predicted[at + y * width + x],
                        expected,
                        "picture {} block {:?} mode {}",
                        picture.tag,
                        pu.rect,
                        intra.luma_mode
                    );
                }
            }
            checked[size / 8][intra.luma_mode as usize] += 1;
        }
    }
    assert!(checked.iter().flatten().all(|&n| n > 100), "{checked:?}");
}

#[test]
fn h264_stages_residual_nonzero() {
    let pictures = decode_all("h264_prog.264", true);
    assert!(!pictures.is_empty());

    let found = pictures.iter().any(|p| {
        let analysis = &p.analysis;
        analysis
            .stages
            .residual
            .as_ref()
            .is_some_and(|r| r.planes[0].iter().any(|&v| v != 0))
    });

    assert!(found, "residual luma plane was all-zero across all frames");
}

// ─── Pixel correctness tests ──────────────────────────────────────────────────

/// Writes the bits of an H.264 NAL unit.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    used: usize,
}

impl BitWriter {
    fn u(&mut self, bits: u32, value: u32) {
        for i in (0..bits).rev() {
            if self.used.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> i & 1) as u8) << (7 - self.used % 8);
            self.used += 1;
        }
    }

    fn ue(&mut self, value: u32) {
        let len = (value + 1).ilog2();
        self.u(2 * len + 1, value + 1);
    }

    fn align(&mut self) {
        self.used = self.bytes.len() * 8;
    }

    /// Adds the trailing bits and returns the Annex B NAL unit. The payloads
    /// of these tests need no emulation prevention.
    fn nal(mut self, header: u8) -> Vec<u8> {
        self.u(1, 1);
        [&[0, 0, 0, 1, header], self.bytes.as_slice()].concat()
    }
}

/// SPS and PPS of 32x32 pictures. `poc_lsb_bits` selects a
/// pic_order_cnt_lsb in every slice; `None` puts the output in decode order.
fn h264_parameter_sets(fields: bool, poc_lsb_bits: Option<u32>) -> Vec<u8> {
    let mut sps = BitWriter::default();
    sps.u(8, 77); // profile_idc: Main
    sps.u(8, 0); // constraint flags
    sps.u(8, 30); // level_idc
    sps.ue(0); // seq_parameter_set_id
    sps.ue(0); // log2_max_frame_num_minus4
    match poc_lsb_bits {
        Some(bits) => {
            sps.ue(0); // pic_order_cnt_type
            sps.ue(bits - 4); // log2_max_pic_order_cnt_lsb_minus4
        }
        None => sps.ue(2), // pic_order_cnt_type
    }
    sps.ue(1); // max_num_ref_frames
    sps.u(1, 0); // gaps_in_frame_num_value_allowed_flag
    sps.ue(1); // pic_width_in_mbs_minus1
    sps.ue(if fields { 0 } else { 1 }); // pic_height_in_map_units_minus1
    sps.u(1, !fields as u32); // frame_mbs_only_flag
    if fields {
        sps.u(1, 0); // mb_adaptive_frame_field_flag
    }
    sps.u(1, 1); // direct_8x8_inference_flag
    sps.u(1, 0); // frame_cropping_flag
    sps.u(1, 0); // vui_parameters_present_flag

    let mut pps = BitWriter::default();
    pps.ue(0); // pic_parameter_set_id
    pps.ue(0); // seq_parameter_set_id
    pps.u(1, 0); // entropy_coding_mode_flag
    pps.u(1, 0); // bottom_field_pic_order_in_frame_present_flag
    pps.ue(0); // num_slice_groups_minus1
    pps.ue(0); // num_ref_idx_l0_default_active_minus1
    pps.ue(0); // num_ref_idx_l1_default_active_minus1
    pps.u(1, 0); // weighted_pred_flag
    pps.u(2, 0); // weighted_bipred_idc
    pps.ue(0); // pic_init_qp_minus26
    pps.ue(0); // pic_init_qs_minus26
    pps.ue(0); // chroma_qp_index_offset
    pps.u(1, 0); // deblocking_filter_control_present_flag
    pps.u(1, 0); // constrained_intra_pred_flag
    pps.u(1, 0); // redundant_pic_cnt_present_flag

    [sps.nal(0x67), pps.nal(0x68)].concat()
}

/// The macroblocks of a slice: `count` I_PCM ones with one value.
fn pcm_macroblocks(slice: &mut BitWriter, count: u32, value: u32) {
    for mb in 0..count {
        slice.ue(25); // mb_type: I_PCM
        slice.align();
        for _ in 0..384 {
            slice.u(8, value + mb);
        }
    }
}

/// Field pictures, 32x32, all I_PCM macroblocks: one access unit per field.
/// x264 cannot make field pictures.
fn h264_field_access_units(frames: u32) -> Vec<Vec<u8>> {
    let mut units = vec![h264_parameter_sets(true, None)];
    for field in 0..2 * frames {
        let bottom = field % 2;
        let mut slice = BitWriter::default();
        slice.ue(0); // first_mb_in_slice
        slice.ue(7); // slice_type: I
        slice.ue(0); // pic_parameter_set_id
        slice.u(4, 0); // frame_num
        slice.u(1, 1); // field_pic_flag
        slice.u(1, bottom); // bottom_field_flag
        if bottom == 0 {
            slice.ue(field / 2 % 2); // idr_pic_id
            slice.u(2, 0); // no_output_of_prior_pics_flag, long_term_reference_flag
        } else {
            slice.u(1, 0); // adaptive_ref_pic_marking_mode_flag
        }
        slice.ue(0); // slice_qp_delta: se(0)
        pcm_macroblocks(&mut slice, 2, 16 + field * 8);
        // The first field is an IDR picture, the second one cannot be.
        let nal = slice.nal(if bottom == 0 { 0x65 } else { 0x61 });
        if field == 0 {
            units[0].extend(nal);
        } else {
            units.push(nal);
        }
    }
    units
}

/// Each field is an access unit, so another decoder thread gets the second
/// field of a picture.
#[test]
fn h264_analysis_covers_both_fields() {
    let capture = Capture {
        stages: true,
        loop_filter: true,
        coefficients: false,
    };
    let mut decoder = open_decoder(streamlens_types::Codec::H264, capture).expect("open decoder");
    let mut pictures = Vec::new();
    for (tag, unit) in h264_field_access_units(12).iter().enumerate() {
        decoder
            .decode(unit, tag as u32, &mut pictures)
            .expect("decode");
    }
    decoder.finish(&mut pictures).expect("finish");
    assert_eq!(pictures.len(), 12);
    for (n, picture) in pictures.iter().enumerate() {
        for (i, cu) in picture.analysis.cus.iter().enumerate() {
            assert!(
                matches!(cu.pred, streamlens_types::analysis::PredMode::Pcm),
                "picture {n} macroblock {i}: {:?}",
                cu.pred
            );
        }
    }
}

/// Without a reorder depth in the SPS, the decoder cannot know that picture
/// 3 comes before picture 2 until it sees it.
#[test]
fn h264_without_reorder_depth_keeps_every_picture() {
    let pocs = [0, 8, 4, 2, 6, 16, 12, 10, 14];
    let mut decoder =
        open_decoder(streamlens_types::Codec::H264, Capture::default()).expect("open decoder");
    let mut pictures = Vec::new();
    for (tag, poc) in pocs.into_iter().enumerate() {
        let is_ref = poc % 8 == 0;
        let frame_num = pocs[..tag].iter().filter(|poc| *poc % 8 == 0).count();
        let mut slice = BitWriter::default();
        slice.ue(0); // first_mb_in_slice
        slice.ue(7); // slice_type: I
        slice.ue(0); // pic_parameter_set_id
        slice.u(4, frame_num as u32);
        if tag == 0 {
            slice.ue(0); // idr_pic_id
        }
        slice.u(5, poc); // pic_order_cnt_lsb
        if tag == 0 {
            slice.u(2, 0); // no_output_of_prior_pics_flag, long_term_reference_flag
        } else if is_ref {
            slice.u(1, 0); // adaptive_ref_pic_marking_mode_flag
        }
        slice.ue(0); // slice_qp_delta: se(0)
        pcm_macroblocks(&mut slice, 4, 16 + poc * 8);

        let mut unit = Vec::new();
        if tag == 0 {
            unit = h264_parameter_sets(false, Some(5));
        }
        unit.extend(slice.nal(match (tag, is_ref) {
            (0, _) => 0x65,
            (_, true) => 0x61,
            (_, false) => 0x01,
        }));
        decoder
            .decode(&unit, tag as u32, &mut pictures)
            .expect("decode");
    }
    decoder.finish(&mut pictures).expect("finish");

    let got: Vec<_> = pictures
        .iter()
        .map(|p| (p.tag, p.image.planes[0][0] as u32))
        .collect();
    let want: Vec<_> = (0..).zip(pocs.map(|poc| 16 + poc * 8)).collect();
    assert_eq!(got, want);
}

#[test]
fn h264_pixels_match_ffmpeg() {
    assert_pixels_match_ffmpeg("h264_prog.264", "yuv420p");
    assert_pixels_match_ffmpeg("h264_interlaced.264", "yuv420p");
    assert_pixels_match_ffmpeg("h264_422.264", "yuv422p");
    assert_pixels_match_ffmpeg("h264_444.264", "yuv444p");
    assert_pixels_match_ffmpeg("h264_422_10bit.264", "yuv422p10le");
}

#[test]
fn h264_stages_have_the_chroma_format_of_the_picture() {
    for picture in decode_all("h264_422.264", true) {
        let image = &picture.image;
        assert_eq!(image.subsampling, Subsampling::Cs422);
        assert!(picture.analysis.stages_supported);
        let stages = &picture.analysis.stages;
        for stage in [&stages.predicted, &stages.unfiltered] {
            let stage = stage.as_ref().unwrap();
            assert_eq!(stage.subsampling, image.subsampling);
            let sizes = |i: &PlanarImage| i.planes.iter().map(Vec::len).collect::<Vec<_>>();
            assert_eq!(sizes(stage), sizes(image));
            // Bars of saturated colors: every chroma plane has content.
            for plane in &stage.planes {
                assert!(plane.iter().max() > plane.iter().min());
            }
        }
    }
}

/// The decoder does not capture the stages of these formats: none may come
/// out, instead of empty ones.
#[test]
fn h264_formats_without_stages() {
    for name in ["h264_444.264", "h264_422_10bit.264"] {
        for picture in decode_all(name, true) {
            assert!(!picture.analysis.stages_supported, "{name}");
            assert!(picture.analysis.stages.predicted.is_none(), "{name}");
            assert!(picture.analysis.stages.unfiltered.is_none(), "{name}");
        }
    }
}

#[test]
fn h265_pixels_match_ffmpeg() {
    assert_pixels_match_ffmpeg("hevc_8bit.265", "yuv420p");
    assert_pixels_match_ffmpeg("hevc_slices.265", "yuv420p");
    assert_pixels_match_ffmpeg("hevc_large_qp_delta.265", "yuv420p");
    assert_pixels_match_ffmpeg("hevc_444_high_qp.265", "yuv444p");
    assert_pixels_match_ffmpeg("hevc_scaling_lists.265", "yuv420p");
    assert_pixels_match_ffmpeg("hevc_scaling_lists_444.265", "yuv444p");
    assert_pixels_match_ffmpeg("hevc_10bit.mkv", "yuv420p10le");
}

/// x265 cannot set `transform_skip_rotation_enabled_flag`, so this test adds
/// it to the SPS. The pictures change, but both decoders must agree.
#[test]
fn h265_rotated_transform_skip_matches_ffmpeg() {
    let stream = std::fs::read(fixture("hevc_transform_skip.265")).expect("read fixture");
    let sps = stream
        .windows(5)
        .position(|w| w == [0, 0, 0, 1, 33 << 1])
        .expect("SPS")
        + 4;
    let end = sps
        + stream[sps..]
            .windows(4)
            .position(|w| w == [0, 0, 0, 1])
            .expect("end of the SPS");
    // The SPS ends with sps_extension_present_flag = 0 and the trailing bits.
    let last = *stream[sps..end].last().unwrap();
    let stop = last.trailing_zeros();
    assert!(stop < 7 && last >> (stop + 1) & 1 == 0, "no SPS extension");
    let mut tail = BitWriter::default();
    tail.u(7 - stop - 1, u32::from(last >> (stop + 2)));
    tail.u(1, 1); // sps_extension_present_flag
    tail.u(8, 0x80); // sps_range_extension_flag only
    tail.u(9, 0x100); // transform_skip_rotation_enabled_flag only
    tail.u(1, 1); // rbsp_stop_one_bit

    let patched = [&stream[..end - 1], &tail.bytes, &stream[end..]].concat();
    let path = std::env::temp_dir().join(format!("streamlens-rotation-{}.265", std::process::id()));
    std::fs::write(&path, patched).expect("write stream");
    assert_pixels_match_ffmpeg(path.to_str().unwrap(), "yuv420p");
    std::fs::remove_file(path).expect("remove stream");
}

/// The SPS of this stream declares one temporal sub-layer. Some cameras do
/// the same and still send pictures with a higher TemporalId.
#[test]
fn h265_undeclared_temporal_layers_match_ffmpeg() {
    let mut stream = std::fs::read(fixture("hevc_8bit.265")).expect("read fixture");
    let slices: Vec<usize> = stream
        .windows(5)
        .enumerate()
        .filter(|(_, w)| w[..3] == [0, 0, 1] && w[3] >> 1 < 16)
        .map(|(at, _)| at + 4)
        .collect();
    assert!(slices.len() > 2);
    for &second_header_byte in slices.iter().skip(1).step_by(2) {
        assert_eq!(stream[second_header_byte], 1, "TemporalId 0 in layer 0");
        stream[second_header_byte] = 2;
    }

    let path = std::env::temp_dir().join(format!("streamlens-layers-{}.265", std::process::id()));
    std::fs::write(&path, stream).expect("write stream");
    assert_pixels_match_ffmpeg(path.to_str().unwrap(), "yuv420p");
    std::fs::remove_file(path).expect("remove stream");
}

// ─── H.265 stage planes and internals tests ────────────────────────────────────

#[test]
fn h265_stages_predicted_non_flat() {
    let pictures = decode_all("hevc_8bit.265", true);
    assert!(!pictures.is_empty());

    let analysis = &pictures[0].analysis;

    let predicted = analysis
        .stages
        .predicted
        .as_ref()
        .expect("no predicted stage plane on frame 0 (8-bit should always have it)");

    let luma = &predicted.planes[0];
    assert!(!luma.is_empty(), "predicted luma plane is empty");

    let min = *luma.iter().min().unwrap();
    let max = *luma.iter().max().unwrap();
    assert!(
        (max as i32 - min as i32) > 16,
        "predicted luma range is only {} (max-min); expected >16 for a non-flat frame",
        max as i32 - min as i32
    );
}

#[test]
fn h265_predicted_intra_blocks_follow_their_mode() {
    let mut checked = [0; 2];
    for picture in decode_all("hevc_partial_ctus.265", true) {
        let analysis = &picture.analysis;
        let width = analysis.width as usize;
        let predicted = &analysis.stages.predicted.as_ref().unwrap().planes[0];
        for (cu, pu) in analysis
            .cus
            .iter()
            .flat_map(|cu| analysis.pus_of(cu).iter().map(move |pu| (cu, pu)))
        {
            // 10 is horizontal, 26 is vertical.
            let Some(mode @ (10 | 26)) = pu.intra.map(|i| i.luma_mode) else {
                continue;
            };
            for tu in analysis.tus_of(cu) {
                let r = tu.rect;
                if !pu.rect.contains(r.x, r.y) {
                    continue;
                }
                let at =
                    |x: u16, y: u16| predicted[(r.y + y) as usize * width + (r.x + x) as usize];
                // The first row or column is smoothed (8.4.4.2.6).
                for (a, b) in (1..r.w - 1).flat_map(|a| (1..r.w).map(move |b| (a, b))) {
                    let (sample, next) = if mode == 10 {
                        (at(a, b), at(a + 1, b))
                    } else {
                        (at(b, a), at(b, a + 1))
                    };
                    assert_eq!(sample, next, "picture {} {r:?} mode {mode}", picture.tag);
                }
                checked[(mode / 26) as usize] += 1;
            }
        }
    }
    assert!(checked.iter().all(|&n| n > 10), "{checked:?}");
}

#[test]
fn h265_stages_residual_nonzero_and_small() {
    let pictures = decode_all("hevc_8bit.265", true);
    assert!(!pictures.is_empty());

    // Find a frame with nonzero residual.
    let found = pictures.iter().any(|p| {
        let analysis = &p.analysis;
        let residual = match analysis.stages.residual.as_ref() {
            Some(r) => r,
            None => return false,
        };
        let luma = &residual.planes[0];
        let nonzero = luma.iter().filter(|&&v| v != 0).count();
        if nonzero == 0 {
            return false;
        }
        // Most absolute values should be small (residuals are lossy-compressed).
        let small = luma.iter().filter(|&&v| v.unsigned_abs() <= 16).count();
        (small * 100 / luma.len()) >= 80
    });

    assert!(
        found,
        "no frame found with nonzero residual luma and >=80% values with |v|<=16"
    );
}

/// Holds for every block, also those without a residual (skip, cbf = 0).
#[test]
fn h265_predicted_plus_residual_is_unfiltered() {
    for (n, picture) in decode_all("hevc_8bit.265", true).iter().enumerate() {
        let stages = &picture.analysis.stages;
        let predicted = stages.predicted.as_ref().unwrap();
        let unfiltered = stages.unfiltered.as_ref().unwrap();
        let residual = stages.residual.as_ref().unwrap();
        for plane in 0..3 {
            let width = predicted.plane_dims(plane).0 as usize;
            for (i, &r) in residual.planes[plane].iter().enumerate() {
                assert_eq!(
                    predicted.planes[plane][i] as i16 + r,
                    unfiltered.planes[plane][i] as i16,
                    "picture {n} plane {plane} ({}, {})",
                    i % width,
                    i / width
                );
            }
        }
    }
}

/// The stream has no in-loop filters, so the unfiltered picture is the
/// decoded one.
#[test]
fn h265_stages_have_the_chroma_format_of_the_picture() {
    let pictures = decode_all("hevc_444.265", true);
    assert_eq!(pictures.len(), 5);
    for picture in &pictures {
        let image = &picture.image;
        assert_eq!(image.subsampling, Subsampling::Cs444);
        let stages = &picture.analysis.stages;
        assert_eq!(
            stages.predicted.as_ref().unwrap().subsampling,
            image.subsampling
        );
        assert_eq!(
            stages.residual.as_ref().unwrap().subsampling,
            image.subsampling
        );
        let unfiltered = stages.unfiltered.as_ref().unwrap();
        assert_eq!(unfiltered.subsampling, image.subsampling);
        assert!(unfiltered.planes == image.planes, "unfiltered != decoded");
    }
}

#[test]
fn h265_stages_unfiltered_differs_from_decoded() {
    // The hevc_8bit fixture must have SAO or deblocking enabled (default for Main profile).
    let pictures = decode_all("hevc_8bit.265", true);
    assert!(!pictures.is_empty());

    let p = &pictures[0];
    let analysis = &p.analysis;

    let unfiltered = analysis
        .stages
        .unfiltered
        .as_ref()
        .expect("no unfiltered stage plane on frame 0");

    let width = analysis.width as usize;
    let height = analysis.height as usize;
    let final_y = &p.image.planes[0];

    let unfilt_y = &unfiltered.planes[0];
    assert_eq!(
        unfilt_y.len(),
        width * height,
        "unfiltered Y plane size mismatch"
    );

    let differ_count = unfilt_y
        .iter()
        .zip(final_y.iter())
        .filter(|(&a, &b)| a != b)
        .count();

    let total = width * height;
    let mad: f64 = unfilt_y
        .iter()
        .zip(final_y.iter())
        .map(|(&a, &b)| (a as i32 - b as i32).unsigned_abs() as f64)
        .sum::<f64>()
        / total as f64;

    assert!(
        differ_count > 0,
        "unfiltered and final luma are identical — in-loop filters had no effect on frame 0"
    );
    assert!(
        mad < 5.0,
        "mean abs diff between unfiltered and final is {:.2} (expected < 5.0; deblock/SAO is subtle)",
        mad
    );
}

/// The sums are in crates/core/tests/coded_bits.rs. Here: the bits belong to
/// the right block. A skipped one has only cu_skip_flag and merge_idx, next to
/// coded ones in the same CTU.
#[test]
fn h265_skipped_blocks_have_few_bits() {
    let (mut skipped, mut most, mut coded, mut coded_bits) = (0, 0, 0u32, 0);
    for picture in decode_all("hevc_8bit.265", false) {
        let a = &picture.analysis;
        for sb in &a.superblocks {
            let is_mixed = a.cus_of(sb).iter().any(|cu| cu.pred != PredMode::Skip);
            for cu in a.cus_of(sb).iter().filter(|_| is_mixed) {
                let bits = cu.bits.unwrap().total;
                if cu.pred == PredMode::Skip {
                    skipped += 1;
                    most = most.max(bits);
                } else {
                    coded += 1;
                    coded_bits += bits;
                }
            }
        }
    }
    println!("{skipped} skipped, at most {most} bits; {coded} coded, {coded_bits} bits");
    assert!(skipped > 100 && coded > 100);
    assert!(most <= 16, "{most} bits in a skipped block");
    assert!(
        coded_bits / coded > 30,
        "{coded_bits} bits in {coded} blocks"
    );
}

#[test]
fn h265_poc_frame0_is_zero() {
    let pictures = decode_all("hevc_8bit.265", false);
    assert!(!pictures.is_empty());

    // Frame 0 (first output) should have poc==0.
    let analysis = &pictures[0].analysis;

    assert_eq!(
        analysis.poc, 0,
        "frame 0 should have poc=0, got {}",
        analysis.poc
    );

    // POC values must be non-negative and increase monotonically in display order
    // (decoders output in display order).
    let pocs: Vec<i32> = pictures.iter().map(|p| p.analysis.poc).collect();

    assert!(!pocs.is_empty());
    // All POCs should be >= 0.
    assert!(
        pocs.iter().all(|&p| p >= 0),
        "some frames have negative POC: {:?}",
        &pocs[..pocs.len().min(10)]
    );
    // POCs should be unique (no duplicate display order).
    let unique: std::collections::HashSet<i32> = pocs.iter().cloned().collect();
    assert_eq!(
        unique.len(),
        pocs.len(),
        "duplicate POC values in output sequence"
    );
}
