//! Rebuilds the H.264 luma prediction from the exported motion vectors and
//! reference indices, and compares it with the decoder's predicted plane.

use std::sync::Arc;

use streamlens_core::{DecodedFrame, Session};
use streamlens_types::{Capture, PlanarImage};

fn sample(img: &PlanarImage, x: i32, y: i32) -> i32 {
    let (w, h) = (img.width as i32, img.height as i32);
    img.planes[0][(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize] as i32
}

fn six_tap(at: impl Fn(i32) -> i32) -> i32 {
    at(-2) - 5 * at(-1) + 20 * at(0) + 20 * at(1) - 5 * at(2) + at(3)
}

/// Luma sample interpolation, H.264 8.4.2.2.1. `b`, `h` and `j` are the
/// half-sample positions of figure 8-4.
fn interpolate(img: &PlanarImage, x: i32, y: i32, (mvx, mvy): (i32, i32)) -> i32 {
    let (x, y) = (x + (mvx >> 2), y + (mvy >> 2));
    let g = |dx, dy| sample(img, x + dx, y + dy);
    let clip = |v: i32| v.clamp(0, 255);
    let b = |dy| clip((six_tap(|i| g(i, dy)) + 16) >> 5);
    let h = |dx| clip((six_tap(|i| g(dx, i)) + 16) >> 5);
    let j = || clip((six_tap(|k| six_tap(|i| g(i, k))) + 512) >> 10);
    let avg = |p: i32, q: i32| (p + q + 1) >> 1;
    match (mvx & 3, mvy & 3) {
        (0, 0) => g(0, 0),
        (2, 0) => b(0),
        (0, 2) => h(0),
        (2, 2) => j(),
        (fx, 0) => avg(g(fx / 2, 0), b(0)),
        (0, fy) => avg(g(0, fy / 2), h(0)),
        (2, fy) => avg(b(fy / 2), j()),
        (fx, 2) => avg(h(fx / 2), j()),
        (fx, fy) => avg(b(fy / 2), h(fx / 2)),
    }
}

#[test]
fn h264_motion_vectors_rebuild_the_prediction() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/h264_partitions.mp4"
    );
    let mut session = Session::open(std::path::Path::new(path), |_| {}).unwrap();
    session.set_capture(Capture {
        stages: true,
        ..Default::default()
    });
    let index = session.index();
    let frames: Vec<Arc<DecodedFrame>> = (0..index.frames.len() as u32)
        .map(|i| session.frame(i).unwrap())
        .collect();

    let mut sizes = std::collections::BTreeSet::new();
    let (mut checked, mut bi) = (0, 0);
    for (n, frame) in frames.iter().enumerate() {
        let record = &index.frames[n];
        let analysis = &frame.analysis;
        let predicted = analysis.stages.predicted.as_ref().unwrap();
        for cu in &analysis.cus {
            let pus = analysis.pus_of(cu);
            if pus.iter().any(|pu| pu.inter.is_none()) {
                continue;
            }
            let area = |r: streamlens_types::Rect| r.w as u32 * r.h as u32;
            assert_eq!(
                pus.iter().map(|pu| area(pu.rect)).sum::<u32>(),
                area(cu.rect),
                "frame {n}: partitions do not tile {:?}",
                cu.rect
            );
            for pu in pus {
                let inter = pu.inter.as_ref().unwrap();
                let refs: Vec<(&PlanarImage, (i32, i32))> = (0..2)
                    .filter_map(|list| {
                        let mv = inter.mv[list]?;
                        let idx = inter.ref_idx[list].expect("vector without a reference");
                        let decode_index = record.ref_frames[list][idx as usize];
                        let img = &frames[decode_index as usize].image;
                        Some((img, (mv.x as i32, mv.y as i32)))
                    })
                    .collect();
                assert!(!refs.is_empty(), "frame {n}: no vector at {:?}", pu.rect);
                let r = pu.rect;
                // The output picture lacks the cropped rows that these use
                // (the filter reaches 3 rows down).
                let below = |mvy: i32| (r.y + r.h) as i32 + (mvy >> 2) + 3;
                if refs.iter().any(|(img, mv)| below(mv.1) > img.height as i32) {
                    continue;
                }
                for y in r.y as i32..(r.y + r.h) as i32 {
                    for x in r.x as i32..(r.x + r.w) as i32 {
                        let sum: i32 = refs.iter().map(|(i, mv)| interpolate(i, x, y, *mv)).sum();
                        let expected = if refs.len() == 2 { (sum + 1) >> 1 } else { sum };
                        assert_eq!(
                            expected,
                            sample(predicted, x, y),
                            "frame {n} ({x}, {y}) in {r:?}: {inter:?}"
                        );
                    }
                }
                sizes.insert((r.w, r.h));
                checked += 1;
                bi += (refs.len() == 2) as u32;
            }
        }
    }
    // The fixture must keep covering what it is there for.
    for size in [(16, 16), (16, 8), (8, 16), (8, 8), (8, 4), (4, 8), (4, 4)] {
        assert!(sizes.contains(&size), "no {size:?} partition checked");
    }
    assert!(checked > 1000 && bi > 100, "checked {checked}, bi {bi}");
}
