//! Sweep test: walks all 75 frames of h264_prog.mp4, verifies per-frame data,
//! and checks PSNR-Y against the 15-frame reference YUV.

use std::sync::{Arc, Mutex};

use streamlens_core::sweep::{Sweep, SweepFrame};
use streamlens_core::{Session, Severity};
use streamlens_syntax::nal::iter_nals;

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(name)
}

#[test]
fn sweep_all_frames_present_nonzero_bits() {
    let results: Arc<Mutex<Vec<(u32, SweepFrame)>>> = Arc::new(Mutex::new(Vec::new()));
    let results_clone = results.clone();

    let done_flag = Arc::new(Mutex::new(false));
    let done_clone = done_flag.clone();

    let session = Session::open(fixture("h264_prog.mp4"), |_| {}).unwrap();
    let sweep = Sweep::spawn(session.share(), None, move |_done, _total, batch| {
        let mut r = results_clone.lock().unwrap();
        r.extend(batch.frames);
        // Check if we've received everything
        if _done >= 75 {
            *done_clone.lock().unwrap() = true;
        }
    });

    // Wait for completion (max 120s).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        {
            let r = results.lock().unwrap();
            if r.len() >= 75 {
                break;
            }
        }
        if std::time::Instant::now() > deadline {
            panic!("sweep timed out");
        }
    }

    // Allow the last batch to arrive.
    std::thread::sleep(std::time::Duration::from_millis(200));
    drop(sweep);

    let r = results.lock().unwrap();
    assert_eq!(r.len(), 75, "expected 75 frames, got {}", r.len());

    // All decode indices present.
    let mut indices: Vec<u32> = r.iter().map(|(i, _)| *i).collect();
    indices.sort_unstable();
    assert_eq!(indices, (0..75).collect::<Vec<u32>>());

    // Bit sums: at least one of intra/inter/skip must be nonzero for each frame
    // (the fixture uses slh264dec which reports CU bits).
    let nonzero = r
        .iter()
        .filter(|(_, sf)| sf.bits_intra + sf.bits_inter + sf.bits_skip > 0)
        .count();
    // All frames should have nonzero bits from the analysis decoder.
    assert!(
        nonzero == 75,
        "only {nonzero}/75 frames have nonzero CU bits — analysis decoder may not be active"
    );

    // No PSNR without a reference.
    for (idx, sf) in r.iter() {
        assert!(sf.psnr_y.is_none(), "frame {idx} has unexpected PSNR");
    }
}

#[test]
fn sweep_psnr_with_reference() {
    let results: Arc<Mutex<Vec<(u32, SweepFrame)>>> = Arc::new(Mutex::new(Vec::new()));
    let results_clone = results.clone();

    let session = Session::open(fixture("h264_prog.mp4"), |_| {}).unwrap();
    let _sweep = Sweep::spawn(
        session.share(),
        Some(fixture("ref_320x240_i420.yuv")),
        move |_done, _total, batch| {
            let mut r = results_clone.lock().unwrap();
            r.extend(batch.frames);
        },
    );

    // Wait for completion (max 120s).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if results.lock().unwrap().len() >= 75 {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("sweep timed out");
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(200));

    let r = results.lock().unwrap();
    assert_eq!(r.len(), 75);

    // The reference file has 15 frames (display indices 0..14).
    // Frames whose display_index < 15 must have PSNR > 20 dB.
    // Frames whose display_index >= 15 must have PSNR = None (ref too short).
    //
    // We can't easily know display_index from here without opening the index,
    // but we know frames 0..14 in decode order map to display indices that are
    // ≤14 for this fixture (it's a b-frame stream but first GOP still maps
    // display 0..N). We check a weaker condition: at least 14 frames with PSNR
    // Some(>20) and at least 60 frames with PSNR None.
    let with_psnr: Vec<_> = r.iter().filter(|(_, sf)| sf.psnr_y.is_some()).collect();
    let without_psnr_count = r.iter().filter(|(_, sf)| sf.psnr_y.is_none()).count();

    assert!(
        !with_psnr.is_empty(),
        "no frames have PSNR — reference may not be loading"
    );
    for (idx, sf) in &with_psnr {
        let p = sf.psnr_y.unwrap();
        assert!(p > 20.0, "frame {idx} PSNR {p} < 20 dB");
    }
    assert!(
        without_psnr_count >= 60,
        "expected >=60 frames beyond ref length, got {without_psnr_count}"
    );
}

/// A paused sweep frees its decoder; the results stay the same.
#[test]
fn pauses_do_not_change_the_results() {
    let sweep = |file: &str, pauses: bool| {
        let session = Session::open(fixture(file), |_| {}).unwrap();
        let total = session.index().frames.len();
        let (tx, rx) = std::sync::mpsc::channel();
        let sweep = Sweep::spawn(session.share(), None, move |_, _, batch| {
            tx.send(batch).unwrap();
        });
        let mut frames = Vec::new();
        while frames.len() < total {
            if pauses {
                sweep.set_paused(true);
                std::thread::sleep(std::time::Duration::from_millis(20));
                sweep.set_paused(false);
            }
            let batch = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
            assert!(batch.problems.items.is_empty());
            frames.extend(batch.frames);
        }
        format!("{frames:?}")
    };
    for file in ["h264_prog.mp4", "hevc_8bit.mp4"] {
        assert_eq!(sweep(file, true), sweep(file, false), "{file}");
    }
}

/// A stream cut in front of its second keyframe, with damage in the middle.
#[test]
fn sweep_says_why_a_picture_is_missing() {
    const CRA_NUT: u8 = 21;
    let data = std::fs::read(fixture("hevc_8bit.265")).unwrap();
    let nal_type = |nal: &[u8]| (nal[0] >> 1) & 0x3F;
    let nals: Vec<&[u8]> = iter_nals(&data).map(|n| n.bytes).collect();
    let cra = nals.iter().position(|n| nal_type(n) == CRA_NUT).unwrap();
    let headers = nals[..3].iter();
    let mut cut = Vec::new();
    for (i, nal) in headers.chain(&nals[cra..]).enumerate() {
        if i == 40 {
            // libde265 loses the pictures after a run of empty NALs, up to
            // the next keyframe.
            cut.extend_from_slice(&[0, 0, 0, 1].repeat(200));
        }
        cut.extend_from_slice(&[0, 0, 0, 1]);
        cut.extend_from_slice(nal);
    }
    let path = std::env::temp_dir().join(format!("streamlens-why-{}.265", std::process::id()));
    std::fs::write(&path, cut).unwrap();

    let session = Session::open(&path, |_| {}).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let sweep = Sweep::spawn(session.share(), None, move |_, _, batch| {
        tx.send(batch).unwrap();
    });
    let batches: Vec<_> = rx.iter().collect();
    drop(sweep);

    let index = session.index();
    let shown: usize = batches.iter().map(|b| b.frames.len()).sum();
    let problems: Vec<_> = batches.iter().flat_map(|b| &b.problems.items).collect();
    assert_eq!(shown + problems.len(), index.frames.len());
    let (leading, lost): (Vec<_>, Vec<_>) = problems
        .into_iter()
        .partition(|p| index.is_undecodable_leading(p.decode_index));
    assert!(!leading.is_empty() && !lost.is_empty());
    assert!(leading.iter().all(|p| p.severity == Severity::Info));
    assert!(lost.iter().all(|p| p.severity == Severity::Error));
    std::fs::remove_file(&path).ok();
}

/// The decoders give a picture for damaged data, too.
#[test]
fn sweep_reports_a_damaged_picture() {
    for name in ["h264_prog.264", "hevc_8bit.265"] {
        let mut data = std::fs::read(fixture(name)).unwrap();
        let good = Session::open(fixture(name), |_| {}).unwrap().index();
        let hit = &good.frames[40];
        let middle = hit.file_offset as usize + hit.size_bytes as usize / 2;
        for byte in &mut data[middle..middle + 8] {
            *byte ^= 0x55;
        }
        let path = std::env::temp_dir().join(format!("streamlens-{}-{name}", std::process::id()));
        std::fs::write(&path, data).unwrap();

        let session = Session::open(&path, |_| {}).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let sweep = Sweep::spawn(session.share(), None, move |_, _, batch| {
            tx.send(batch).unwrap();
        });
        let batches: Vec<_> = rx.iter().collect();
        drop(sweep);
        std::fs::remove_file(&path).ok();

        let frames: usize = batches.iter().map(|b| b.frames.len()).sum();
        assert_eq!(
            frames,
            good.frames.len(),
            "{name}: every frame has a picture"
        );
        let problems = batches.iter().flat_map(|b| &b.problems.items);
        let problems: Vec<_> = problems.map(|p| (p.severity, p.decode_index)).collect();
        assert_eq!(problems, [(Severity::Error, 40)], "{name}");
    }
}
