//! Checks over the frames of the whole stream.

use std::sync::Arc;

use streamlens_syntax::diag::{Diagnostics, Severity};
use streamlens_types::FrameRecord;

use crate::chunked::Chunked;
use crate::decode::DecodedFrame;
use crate::index::StreamIndex;
use crate::Error;

/// Rounding of the timestamps in the container (MKV: 1 ms).
const ROUNDING_NS: i64 = 1_100_000;

/// Compares the timestamps of the shown frames, in display order, with each
/// other and with the frame rate in the parameter sets.
pub(crate) fn timestamps(
    frames: &Chunked<FrameRecord>,
    display_to_decode: &Chunked<u32>,
    declared: Option<(u32, u32)>,
    diags: &mut Diagnostics,
) {
    // The step in front of each frame.
    let mut steps: Vec<(u32, i64)> = Vec::with_capacity(frames.len());
    let mut previous = None;
    for &d in display_to_decode.iter() {
        if frames[d as usize].is_trimmed {
            continue;
        }
        let pts = frames[d as usize].pts;
        if let Some((pts, previous)) = pts.zip(previous) {
            steps.push((d, pts - previous));
        }
        previous = pts;
    }
    for &(d, step) in steps.iter().filter(|(_, step)| *step <= 0) {
        let message = format!(
            "timestamp is not after the picture before it ({:.1} ms)",
            step as f64 / 1e6
        );
        diags.push(d, Severity::Warning, message);
    }

    // The rest needs a constant frame rate.
    if steps.len() < 10 {
        return;
    }
    let mut sorted: Vec<i64> = steps.iter().map(|s| s.1).collect();
    sorted.sort_unstable();
    let median = sorted[sorted.len() / 2];
    let tolerance = ROUNDING_NS.max(median / 50);
    let is_regular = |step: i64| (step - median).abs() <= tolerance;
    let regular: Vec<i64> = sorted.iter().copied().filter(|&s| is_regular(s)).collect();
    if median <= 2 * ROUNDING_NS || regular.len() * 20 < steps.len() * 19 {
        return;
    }
    let step = regular.iter().sum::<i64>() as f64 / regular.len() as f64;

    if let Some((num, den)) = declared.filter(|(num, den)| *num > 0 && *den > 0) {
        let (declared, real) = (num as f64 / den as f64, 1e9 / step);
        if (declared / real - 1.0).abs() > 0.02 {
            let message =
                format!("the SPS says {declared:.2} fps, the timestamps say {real:.2} fps");
            diags.push(0, Severity::Warning, message);
        }
    }
    // A wrong timestamp makes one step short and the next one long, so look
    // at runs of irregular steps.
    for run in steps.chunk_by(|a, b| !is_regular(a.1) && !is_regular(b.1)) {
        let (d, gap) = (run[0].0, run.iter().map(|s| s.1).sum::<i64>());
        let lost = (gap as f64 / step).round() as i64 - run.len() as i64;
        if lost > 0 {
            let ms = gap as f64 / 1e6;
            let message = format!("gap of {ms:.1} ms in the timestamps: room for {lost} more");
            diags.push(d, Severity::Warning, message);
        } else if run.iter().all(|s| s.1 > 0 && !is_regular(s.1)) {
            let (ms, usual) = (run[0].1 as f64 / 1e6, step / 1e6);
            let message = format!("uneven timestamps: a step of {ms:.1} ms, not {usual:.1} ms");
            diags.push(d, Severity::Info, message);
        }
    }
}

/// Compares the end of the last frame with the end of the container, both in
/// ns: a file that was cut off still declares its full length.
pub(crate) fn missing_end(last: u32, frames_end: i64, span: (i64, i64), diags: &mut Diagnostics) {
    /// Other tracks can be a little longer than the video.
    const TOLERANCE_NS: i64 = 1_000_000_000;
    let missing = span.0 + span.1 - frames_end;
    if missing > TOLERANCE_NS {
        let message = format!(
            "the video ends {:.1} s before the end that the container declares",
            missing as f64 / 1e9
        );
        diags.push(last, Severity::Warning, message);
    }
}

/// What is wrong with the decoded picture of a frame.
pub fn picture_problem(
    index: &StreamIndex,
    decode_index: u32,
    picture: &Result<Arc<DecodedFrame>, Error>,
) -> Option<(Severity, String)> {
    match picture {
        Ok(frame) if frame.is_damaged => {
            let message = "the picture has errors: the decoder could not read all of its blocks";
            Some((Severity::Error, message.into()))
        }
        Ok(_) => None,
        Err(e) => Some(without_picture(index, decode_index, e)),
    }
}

/// How bad it is that a frame has no picture, and why.
fn without_picture(index: &StreamIndex, decode_index: u32, error: &Error) -> (Severity, String) {
    /// Pictures a decoder can hold back (sps_max_dec_pic_buffering).
    const MAX_HELD: usize = 16;
    let i = decode_index as usize;
    let keyframe = index.keyframe_before(decode_index) as usize;
    let starts_sequence = index.analysis[keyframe].restarts_poc;
    if index.is_undecodable_leading(decode_index) || (index.frames[i].is_rasl && starts_sequence) {
        let why = "not decodable: refers to pictures before the start of the sequence";
        return (Severity::Info, why.into());
    }
    if !matches!(error, Error::NoPicture(_)) {
        return (Severity::Error, error.to_string());
    }
    if index.analysis[i].is_hidden {
        return (Severity::Info, "not shown: pic_output_flag is 0".into());
    }
    let mut after = index.analysis.iter_from(i + 1).take(MAX_HELD);
    if after.any(|a| a.discards_prior) {
        let why = "not shown: discarded by the start of the next sequence";
        return (Severity::Info, why.into());
    }
    (Severity::Error, "the decoder produced no picture".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Problems of a stream with these timestamps (ms), in display order.
    fn problems(pts_ms: &[f64], declared: Option<(u32, u32)>) -> Vec<(u32, String)> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/h264_prog.mp4");
        let (index, _) = crate::Indexer
            .index(std::path::Path::new(path), |_| {})
            .unwrap();
        let frames = (0..pts_ms.len()).map(|i| FrameRecord {
            pts: Some((pts_ms[i] * 1e6) as i64),
            ..index.frames[0].clone()
        });
        let mut diags = Diagnostics::default();
        let order = (0..pts_ms.len() as u32).collect();
        timestamps(&frames.collect(), &order, declared, &mut diags);
        let problems = diags.items.into_iter();
        problems.map(|d| (d.decode_index, d.message)).collect()
    }

    #[test]
    fn compares_the_timestamps_with_the_declared_rate() {
        // 30 fps with the rounding of MKV.
        let mut pts: Vec<f64> = (0..120)
            .map(|i| (i as f64 * 1000.0 / 30.0).round())
            .collect();
        assert_eq!(problems(&pts, Some((30, 1))), []);
        assert_eq!(problems(&pts, None), []);
        let wrong = "the SPS says 60.00 fps, the timestamps say 30.00 fps";
        let found = problems(&pts, Some((60, 1)));
        assert_eq!(found, [(0, wrong.to_string())]);

        // Two pictures lost, and one that has the time of the one before.
        pts.drain(20..22);
        pts[40] = pts[39];
        let found = problems(&pts, Some((30, 1)));
        let frames: Vec<u32> = found.iter().map(|(d, _)| *d).collect();
        assert_eq!(frames, [40, 20]);
        assert!(found[1].1.ends_with(": room for 2 more"), "{found:?}");
    }

    #[test]
    fn a_late_picture_is_uneven() {
        let mut pts: Vec<f64> = (0..60).map(|i| i as f64 * 40.0).collect();
        pts[30] += 20.0;
        let uneven = "uneven timestamps: a step of 60.0 ms, not 40.0 ms";
        assert_eq!(problems(&pts, None), [(30, uneven.to_string())]);
    }

    #[test]
    fn trimmed_frames_have_other_timestamps() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/h264_prog.mp4");
        let (index, _) = crate::Indexer
            .index(std::path::Path::new(path), |_| {})
            .unwrap();
        // The recording was 20 frames longer at its start.
        let frames = |is_marked| {
            (0..60).map(move |i| FrameRecord {
                pts: Some(if i < 20 { i } else { i - 20 } * 40_000_000),
                is_trimmed: is_marked && i < 20,
                ..index.frames[0].clone()
            })
        };
        for (is_marked, count) in [(true, 0), (false, 1)] {
            let frames = frames.clone()(is_marked).collect();
            let mut diags = Diagnostics::default();
            timestamps(&frames, &(0..60).collect(), None, &mut diags);
            assert_eq!(diags.items.len(), count, "{:?}", diags.items);
        }
    }

    #[test]
    fn a_variable_frame_rate_is_no_problem() {
        let pts: Vec<f64> = (0..60).map(|i| (i * i) as f64 + i as f64 * 20.0).collect();
        assert_eq!(problems(&pts, Some((60, 1))), []);
    }
}
