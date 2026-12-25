//! Decode service test: index + decode specific frames, verify pixel
//! geometry and GOP-cache behavior.

use streamlens_core::{HeldPicture, Session};

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(name)
}

#[test]
fn decodes_frames_via_session() {
    let mut session = Session::open(fixture("h264_prog.mp4"), |_| {}).unwrap();
    assert_eq!(session.index().frames.len(), 75);

    // A mid-GOP frame: exercises decode-from-keyframe.
    let f10 = session.frame(10).unwrap();
    assert_eq!(f10.decode_index, 10);
    assert_eq!(f10.image.width, 320);
    assert_eq!(f10.image.height, 240);
    assert_eq!(f10.image.planes.len(), 3);
    assert_eq!(f10.image.planes[0].len(), 320 * 240);
    assert_eq!(f10.image.planes[1].len(), 160 * 120);

    // Luma content sanity: testsrc2 frames are not flat.
    let y = &f10.image.planes[0];
    let (min, max) = y
        .iter()
        .fold((255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    assert!(max - min > 32, "flat luma suggests broken decode");

    // Whole GOP got cached: stepping back is a cache hit (no re-decode →
    // Arc pointer equality on repeated access).
    let f5_a = session.frame(5).unwrap();
    let f5_b = session.frame(5).unwrap();
    assert!(std::sync::Arc::ptr_eq(&f5_a, &f5_b));

    // Frame in a later GOP decodes too.
    let f60 = session.frame(60).unwrap();
    assert_eq!(f60.decode_index, 60);
}

#[test]
fn decoded_pixels_match_ffmpeg_reference() {
    // Compare frame 0 (IDR, display order == decode order 0) against
    // ffmpeg's decode of the same fixture.
    let mut session = Session::open(fixture("h264_prog.264"), |_| {}).unwrap();
    let f0 = session.frame(0).unwrap();

    let out = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            fixture("h264_prog.264").to_str().unwrap(),
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-",
        ])
        .output()
        .expect("ffmpeg available");
    let reference = &out.stdout[..320 * 240];
    assert_eq!(
        &f0.image.planes[0][..],
        reference,
        "luma of frame 0 differs from ffmpeg"
    );
}

#[test]
fn analysis_meta_flows_through_session_h264() {
    let mut session = Session::open(fixture("h264_prog.264"), |_| {}).unwrap();
    let f0 = session.frame(0).unwrap();
    let a = &*f0.analysis;
    assert_eq!(a.superblock_size, 16);
    assert_eq!(a.superblocks.len(), 20 * 15);
    assert!(a
        .cus
        .iter()
        .all(|cu| cu.pred == streamlens_types::PredMode::Intra
            || cu.pred == streamlens_types::PredMode::Pcm));

    // Inter frame has MVs.
    let f3 = session.frame(3).unwrap();
    let a3 = &*f3.analysis;
    let mvs = a3
        .pus
        .iter()
        .filter_map(|pu| pu.inter.as_ref())
        .filter(|i| i.mv[0].is_some_and(|mv| mv.x != 0 || mv.y != 0))
        .count();
    assert!(mvs > 0, "no nonzero MVs on inter frame");

    // TU coded-ness comes from the exported CBP: skip MBs carry no coded
    // residual and therefore no TUs, while coded MBs do.
    let skip_cus: Vec<_> = a3
        .cus
        .iter()
        .filter(|cu| cu.pred == streamlens_types::PredMode::Skip)
        .collect();
    assert!(!skip_cus.is_empty(), "inter frame has no skip MBs");
    assert!(
        skip_cus.iter().all(|cu| a3.tus_of(cu).is_empty()),
        "skip MB has TUs despite carrying no residual"
    );
    assert!(
        a3.cus.iter().any(|cu| !a3.tus_of(cu).is_empty()),
        "no coded TUs on inter frame"
    );
}

#[test]
fn backward_seek_before_pipeline_start_rebuilds() {
    // Regression: a pipeline that started at a later keyframe was "reused"
    // for targets before its start keyframe and waited forever for a frame
    // it could never emit (playback froze, seeking back hung).
    let mut session = Session::open(fixture("h264_prog.mp4"), |_| {}).unwrap();
    let k = session
        .index()
        .frames
        .iter()
        .filter(|f| f.is_keyframe)
        .nth(1)
        .map(|f| f.decode_index)
        .expect("fixture needs at least two keyframes");

    let t = std::time::Instant::now();
    // Fresh service: the pipeline starts at keyframe `k`.
    let f = session.frame(k + 1).unwrap();
    assert_eq!(f.decode_index, k + 1);
    // Backward seek to before the pipeline's start must rebuild, not wait.
    let f = session.frame(1).unwrap();
    assert_eq!(f.decode_index, 1);
    assert!(
        t.elapsed() < std::time::Duration::from_secs(10),
        "backward seek stalled"
    );
}

#[test]
fn hevc_open_gop_seek_handles_rasl() {
    // Open-GOP HEVC: a decode started at a CRA drops that CRA's RASL
    // leading pictures. The emission schedule must not expect them (label
    // desync froze playback mid-file), and a RASL target must decode from
    // one keyframe earlier so its references exist.
    let mut session = Session::open(fixture("hevc_8bit.mp4"), |_| {}).unwrap();
    let index = session.index();
    let Some(r) = index
        .frames
        .iter()
        .find(|f| f.is_rasl && index.keyframe_before(f.decode_index) > 0)
        .map(|f| f.decode_index)
    else {
        eprintln!("fixture has no mid-stream RASL frames; nothing to test");
        return;
    };
    // Fresh seek directly to the RASL frame.
    let f = session.frame(r).unwrap();
    assert_eq!(f.decode_index, r);

    // Fresh seek to its CRA, then step to a trailing (non-RASL) frame.
    let cra = index.keyframe_before(r);
    let trailing = (cra + 1..index.frames.len() as u32)
        .find(|&i| !index.frames[i as usize].is_rasl)
        .unwrap();
    let mut s2 = Session::open(fixture("hevc_8bit.mp4"), |_| {}).unwrap();
    assert_eq!(s2.frame(cra).unwrap().decode_index, cra);
    assert_eq!(s2.frame(trailing).unwrap().decode_index, trailing);
}

#[test]
fn hevc_end_to_end() {
    let mut session = Session::open(fixture("hevc_8bit.mp4"), |_| {}).unwrap();
    assert_eq!(session.index().codec, streamlens_types::Codec::H265);
    assert_eq!(session.index().frames.len(), 75);
    assert_eq!(session.index().info.width, 320);
    assert_eq!(session.index().info.height, 240);

    let f0 = session.frame(0).unwrap();
    assert_eq!(f0.image.width, 320);
    let a = &*f0.analysis;
    assert!(a.superblock_size >= 16);
    // CU rects tile the picture.
    let area: u64 = a
        .cus
        .iter()
        .map(|cu| cu.rect.w as u64 * cu.rect.h as u64)
        .sum();
    assert_eq!(area, 320 * 240);

    // Mid-GOP frame decodes.
    let f7 = session.frame(7).unwrap();
    assert_eq!(f7.decode_index, 7);
}

/// Every frame of `path` decoded by ffmpeg, in display order (luma only,
/// 8-bit or 10-bit little endian like the decoded planes).
fn ffmpeg_luma_frames(path: &std::path::Path, w: usize, h: usize, bit_depth: u8) -> Vec<Vec<u8>> {
    let (pix_fmt, bps) = if bit_depth > 8 {
        ("yuv420p10le", 2)
    } else {
        ("yuv420p", 1)
    };
    let out = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "rawvideo", "-pix_fmt", pix_fmt, "-"])
        .output()
        .expect("ffmpeg available");
    assert!(out.status.success(), "ffmpeg failed on {}", path.display());
    out.stdout
        .chunks_exact(w * h * 3 / 2 * bps)
        .map(|f| f[..w * h * bps].to_vec())
        .collect()
}

/// Seeks to every keyframe with a fresh session, then walks that keyframe's
/// segment in display order. Every frame at or after the keyframe in
/// display order must carry exactly the pixels ffmpeg decodes at that
/// display position — a frame labelled with the wrong decode index fails
/// here even when its geometry and analysis look plausible.
fn assert_seek_labels_match_ffmpeg(name: &str) {
    assert_seek_labels_match_ffmpeg_at(&fixture(name));
}

fn assert_seek_labels_match_ffmpeg_at(path: &std::path::Path) {
    let name = path.display();
    let probe = Session::open(path, |_| {}).unwrap();
    let (w, h) = (
        probe.index().info.width as usize,
        probe.index().info.height as usize,
    );
    let reference = ffmpeg_luma_frames(path, w, h, probe.index().info.bit_depth);
    assert_eq!(reference.len(), probe.index().frames.len());
    let keyframes: Vec<u32> = probe
        .index()
        .frames
        .iter()
        .filter(|f| f.is_keyframe)
        .map(|f| f.decode_index)
        .collect();
    drop(probe);

    for (n, &k) in keyframes.iter().enumerate() {
        let mut session = Session::open(path, |_| {}).unwrap();
        let index = session.index();
        let end = keyframes
            .get(n + 1)
            .copied()
            .unwrap_or(index.frames.len() as u32);
        let start_display = index.frames[k as usize].display_index;
        let mut targets: Vec<u32> = (k..end)
            .filter(|&i| index.frames[i as usize].display_index >= start_display)
            .collect();
        targets.sort_by_key(|&i| index.frames[i as usize].display_index);
        for t in targets {
            let display = index.frames[t as usize].display_index as usize;
            let f = session
                .frame(t)
                .unwrap_or_else(|e| panic!("{name}: seek to keyframe {k}, frame {t}: {e}"));
            assert!(
                f.image.planes[0] == reference[display],
                "{name}: after seeking to keyframe {k}, frame {t} (display {display}) \
                 does not match ffmpeg's frame at that display position"
            );
        }
    }

    // A direct seek to a leading picture must decode it from the previous
    // keyframe, not drop or mislabel it.
    let probe = Session::open(path, |_| {}).unwrap();
    let leading: Vec<u32> = probe
        .index()
        .frames
        .iter()
        .filter(|f| f.is_rasl && !probe.index().is_undecodable_leading(f.decode_index))
        .map(|f| f.decode_index)
        .collect();
    drop(probe);
    for t in leading {
        let mut session = Session::open(path, |_| {}).unwrap();
        let display = session.index().frames[t as usize].display_index as usize;
        let f = session
            .frame(t)
            .unwrap_or_else(|e| panic!("{name}: seek to leading frame {t}: {e}"));
        assert!(
            f.image.planes[0] == reference[display],
            "{name}: leading frame {t} (display {display}) does not match ffmpeg"
        );
    }
}

#[test]
fn seek_labels_match_ffmpeg_h264_closed_gop() {
    assert_seek_labels_match_ffmpeg("h264_prog.mp4");
}

#[test]
fn seek_labels_match_ffmpeg_h264_open_gop() {
    let index = Session::open(fixture("h264_opengop.ts"), |_| {})
        .unwrap()
        .index()
        .clone();
    assert!(
        index
            .frames
            .iter()
            .any(|f| f.is_rasl && !index.is_undecodable_leading(f.decode_index)),
        "fixture must contain mid-stream open-GOP leading pictures"
    );
    assert_seek_labels_match_ffmpeg("h264_opengop.ts");
}

/// The recovery points themselves and the pictures of the refresh that
/// follows need a decode from an earlier keyframe.
#[test]
fn seek_labels_match_ffmpeg_h264_intra_refresh() {
    let index = Session::open(fixture("h264_intra_refresh.264"), |_| {})
        .unwrap()
        .index()
        .clone();
    let recovering = |f: &&streamlens_types::FrameRecord| f.is_rasl && f.is_keyframe;
    assert_eq!(index.frames.iter().filter(recovering).count(), 2);
    assert_seek_labels_match_ffmpeg("h264_intra_refresh.264");
}

#[test]
fn seek_labels_match_ffmpeg_hevc() {
    assert_seek_labels_match_ffmpeg("hevc_8bit.mp4");
}

#[test]
fn hls_playlist_opens_and_seeks() {
    // fMP4 HLS: init segment plus 1 s media segments, read through
    // libavformat's HLS demuxer; seeks land on segment boundaries.
    let name = "hls/playlist.m3u8";
    let session = Session::open(fixture(name), |_| {}).unwrap();
    let index = session.index();
    assert_eq!(index.frames.len(), 75);
    assert_eq!(index.info.container, "m3u8");
    assert_eq!(index.frames.iter().filter(|f| f.is_keyframe).count(), 3);
    drop(session);
    assert_seek_labels_match_ffmpeg(name);
}

#[test]
fn index_can_start_mid_stream() {
    // A pass that starts at a timestamp: frame 0 is a keyframe near it, and
    // every frame from there matches the full index, decoded pixels too.
    for name in [
        "h264_prog.mp4",
        "h264.ts",
        "hevc_8bit.mp4",
        "hls/playlist.m3u8",
    ] {
        let mut full = Session::open(fixture(name), |_| {}).unwrap();
        let full_index = full.index();
        let keyframe = full_index
            .frames
            .iter()
            .filter(|f| f.is_keyframe)
            .nth(1)
            .unwrap()
            .clone();
        let start = keyframe.pts.unwrap() + 500_000_000;

        let source = streamlens_core::Source::from(fixture(name));
        let mut part = Session::open_progressive(&source, Some(start), |_| {}, |_| {}).unwrap();
        let t = std::time::Instant::now();
        while !part.index().complete {
            assert!(t.elapsed().as_secs() < 30, "{name}: indexing stalled");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let index = part.index();
        assert_eq!(index.start_ns, Some(start), "{name}");
        let first = &index.frames[0];
        assert!(first.is_keyframe, "{name}");
        // MP4 and HLS seek to the keyframe before the target; MPEG-TS
        // seeks by timestamp search and starts at the next keyframe.
        assert!(
            (first.pts.unwrap() - start).abs() <= 1_000_000_000,
            "{name}"
        );
        let offset = full_index
            .frames
            .iter()
            .position(|f| f.pts == first.pts)
            .unwrap();
        assert_eq!(
            index.frames.len(),
            full_index.frames.len() - offset,
            "{name}"
        );
        for f in index.frames.iter() {
            let g = &full_index.frames[offset + f.decode_index as usize];
            assert_eq!(
                (f.pts, f.size_bytes, f.frame_type, f.poc),
                (g.pts, g.size_bytes, g.frame_type, g.poc),
                "{name} frame {}",
                f.decode_index
            );
        }
        // Forward, then back: the backward seek reads from the index start.
        // An open GOP's leading pictures at the start (HEVC fixture) have
        // no references, as at the start of a file.
        let last = index.frames.len() as u32 - 1;
        let second = (1..last)
            .find(|&i| !index.is_undecodable_leading(i))
            .unwrap();
        for i in [0, 7, last, second] {
            let a = part.frame(i).unwrap();
            let b = full.frame(offset as u32 + i).unwrap();
            assert!(a.image.planes == b.image.planes, "{name} frame {i}");
        }
    }
}

#[test]
fn seek_labels_match_ffmpeg_every_container() {
    // Seeking reads the frames back from the file: by byte position for
    // raw ES, by timestamp for MP4/MKV/TS.
    for name in [
        "h264_prog.264",
        "h264.ts",
        "h264_interlaced.264",
        "hevc_8bit.265",
        "hevc_10bit.mkv",
    ] {
        assert_seek_labels_match_ffmpeg(name);
    }
}

#[test]
fn seek_into_raw_es_with_parameter_sets_only_at_start() {
    // Raw Annex B where SPS/PPS precede only the first IDR: a decode that
    // starts at a later keyframe needs the indexer to re-insert them.
    let data = std::fs::read(fixture("h264_prog.264")).unwrap();
    let mut out = Vec::new();
    let mut seen_slice = false;
    for nal in streamlens_syntax::nal::iter_nals(&data) {
        let t = nal.bytes[0] & 0x1F;
        seen_slice |= t == 1 || t == 5;
        if seen_slice && (t == 7 || t == 8) {
            continue;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal.bytes);
    }
    let path = std::env::temp_dir().join(format!(
        "streamlens-headers-once-{}.264",
        std::process::id()
    ));
    std::fs::write(&path, &out).unwrap();

    let session = Session::open(&path, |_| {}).unwrap();
    let keyframes = session
        .index()
        .frames
        .iter()
        .filter(|f| f.is_keyframe)
        .count();
    assert!(keyframes > 1, "fixture needs mid-stream keyframes");
    drop(session);
    assert_seek_labels_match_ffmpeg_at(&path);
    std::fs::remove_file(&path).ok();
}

/// Without adaptive quantization every block has the QP of its slice header.
/// libavcodec counts the block QP of 10-bit video from -12, not from 0.
#[test]
fn block_qp_of_10bit_h264_matches_the_slice_header() {
    let mut s = Session::open(fixture("h264_422_10bit.264"), |_| {}).unwrap();
    assert_eq!(s.index().frames.len(), 5);
    for i in 0..5 {
        let slice_qp = s.index().frames[i as usize].slice_qp;
        let frame = s.frame(i).unwrap();
        assert!(!frame.analysis.cus.is_empty());
        for cu in &frame.analysis.cus {
            assert_eq!(cu.qp, slice_qp, "frame {i}, block {:?}", cu.rect);
        }
    }
}

/// The second part of the FLV file has its own sequence header with the same
/// parameter set ids and other contents.
#[test]
fn decodes_after_a_change_of_the_parameter_sets() {
    let parts = ["h264_prog.mp4", "h264_partitions.mp4"];
    let mut joined = Vec::new();
    let mut expected = Vec::new();
    for (i, name) in parts.into_iter().enumerate() {
        let out = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(fixture(name))
            .args(["-c", "copy", "-output_ts_offset", &(i * 10).to_string()])
            .args(["-f", "flv", "-"])
            .output()
            .expect("ffmpeg available");
        assert!(out.status.success());
        // One file header (9 bytes and a tag size) is enough.
        joined.extend_from_slice(&out.stdout[if i == 0 { 0 } else { 13 }..]);

        let mut session = Session::open(fixture(name), |_| {}).unwrap();
        for i in 0..session.index().frames.len() as u32 {
            expected.push(session.frame(i).unwrap().image.planes.clone());
        }
    }
    let path = std::env::temp_dir().join(format!("streamlens-joined-{}.flv", std::process::id()));
    std::fs::write(&path, joined).unwrap();
    let mut session = Session::open(&path, |_| {}).unwrap();
    assert_eq!(session.index().frames.len(), expected.len());
    // From the end: each part also decodes after a jump.
    for (i, planes) in expected.iter().enumerate().rev() {
        let frame = session.frame(i as u32).unwrap();
        assert!(frame.image.planes == *planes, "frame {i}");
    }
    // Windows refuses while the decoder thread has the file open.
    std::fs::remove_file(&path).ok();
}

/// Zeros in place of a sample (a hole in the file) read as NALs of length 0.
#[test]
fn decodes_after_a_sample_of_zeros() {
    let name = "hevc_8bit.mp4";
    let mut data = std::fs::read(fixture(name)).unwrap();
    let session = Session::open(fixture(name), |_| {}).unwrap();
    let index = session.index();
    let hole = &index.frames[40];
    let start = hole.file_offset as usize;
    data[start..start + hole.size_bytes as usize].fill(0);
    let path = std::env::temp_dir().join(format!("streamlens-hole-{}.mp4", std::process::id()));
    std::fs::write(&path, data).unwrap();

    let mut session = Session::open(&path, |_| {}).unwrap();
    let damaged = session.index();
    assert_eq!(damaged.frames.len(), index.frames.len() - 1);
    // The hole itself, the pictures that refer to it, and the gap that it
    // leaves in the timestamps.
    let problems: Vec<_> = damaged.diagnostics.iter().collect();
    assert_eq!(problems[0].decode_index, 40);
    let (gap, missing) = problems[1..].split_last().unwrap();
    let after_gap = damaged.frames[gap.decode_index as usize].display_index;
    assert_eq!(after_gap, hole.display_index);
    assert!(gap.message.ends_with("room for 1 more"));
    let lost = format!(
        "the reference picture with PicOrderCntVal {} is missing",
        hole.poc
    );
    assert!(!missing.is_empty() && missing.iter().all(|p| p.message == lost));
    for i in 0..damaged.frames.len() as u32 {
        assert!(session.frame(i).is_ok(), "frame {i}");
    }
    // Windows refuses while the decoder thread has the file open.
    std::fs::remove_file(&path).ok();
}

/// libde265 names the picture of every motion vector; the index has it in the
/// DPB of that frame.
#[test]
fn h265_motion_vectors_refer_to_held_pictures() {
    let mut session = Session::open(fixture("hevc_8bit.265"), |_| {}).unwrap();
    let index = session.index();
    let mut checked = 0;
    for n in 0..index.frames.len() {
        let held = index.analysis[n].held.iter().map(|h| match h {
            HeldPicture::Decoded { decode_index, .. } => index.frames[*decode_index as usize].poc,
            HeldPicture::Missing { .. } => panic!("frame {n}: {h:?}"),
        });
        let held: Vec<i32> = held.collect();
        let frame = session.frame(n as u32).unwrap();
        for inter in frame.analysis.pus.iter().filter_map(|pu| pu.inter.as_ref()) {
            for poc in inter.ref_poc.iter().flatten() {
                assert!(held.contains(poc), "frame {n}: POC {poc} not in {held:?}");
                checked += 1;
            }
        }
    }
    assert!(checked > 1000, "{checked}");
}
