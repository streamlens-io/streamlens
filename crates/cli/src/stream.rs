//! The opened stream and what the commands ask about it.

use std::collections::HashMap;
use std::sync::Arc;

use streamlens_core::{
    goto, picture_problem, BlockStats, DecodedFrame, Error, RecordedAu, Session, Severity, Source,
    StreamIndex,
};
use streamlens_types::Capture;

use crate::output::{Failure, Progress};

pub struct Stream {
    pub index: Arc<StreamIndex>,
    session: Session,
    /// The timestamp that times count from.
    origin: Option<i64>,
    /// Problems of the frames that the index found, the worst one first.
    problems: HashMap<u32, Vec<(Severity, String)>>,
}

/// What the decoder says about one frame.
pub struct Decoded {
    /// `None` without a picture.
    pub stats: Option<BlockStats>,
    pub problem: Option<(Severity, String)>,
}

pub fn severity_name(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Info => "info",
    }
}

impl Stream {
    /// Reads the headers of the whole stream.
    pub fn open(file: &str) -> Result<Self, Failure> {
        let mut progress = Progress::new("reading");
        let session = Session::open(Source::parse(file), |p| {
            progress.show(|| match p.fraction {
                Some(f) => format!("{:.0}%", f * 100.0),
                None => format!("{} frames", p.frames_indexed),
            })
        })
        .map_err(|e| match e {
            Error::NoVideoStream(_) => Failure::Read(e.to_string()),
            e => Failure::Read(format!("{file}: {e}")),
        })?;
        drop(progress);
        let index = session.index();
        let mut problems: HashMap<u32, Vec<_>> = HashMap::new();
        for d in index.diagnostics.iter() {
            let list = problems.entry(d.decode_index).or_default();
            list.push((d.severity, d.message.clone()));
        }
        for list in problems.values_mut() {
            list.sort_by_key(|p| std::cmp::Reverse(p.0));
        }
        Ok(Self {
            origin: goto::origin(&index),
            index,
            session,
            problems,
        })
    }

    pub fn problems(&self, frame: u32) -> &[(Severity, String)] {
        self.problems.get(&frame).map_or(&[], Vec::as_slice)
    }

    /// When the frame is shown, in ns from the start of the stream. `None`
    /// for a trimmed frame, too.
    pub fn time(&self, frame: u32) -> Option<i64> {
        let frame = &self.index.frames[frame as usize];
        let pts = frame.pts.filter(|_| !frame.is_trimmed);
        pts.zip(self.origin).map(|(pts, origin)| pts - origin)
    }

    /// When the last picture ends, in ns from the start.
    pub fn end(&self) -> Option<i64> {
        let ends = self.index.shown().filter_map(|f| {
            let end = f.pts? + f.duration.unwrap_or(0);
            Some(end - self.origin?)
        });
        ends.max()
    }

    /// Time in ns between this picture and the one shown before it.
    pub fn step(&self, frame: u32) -> Option<i64> {
        let time = self.time(frame)?;
        let shown = self.index.frames[frame as usize].display_index;
        let before = (0..shown).rev();
        let mut before = before.filter_map(|d| self.index.decode_for_display(d));
        let before = before.find(|&d| !self.index.frames[d as usize].is_trimmed)?;
        Some(time - self.time(before)?)
    }

    /// Number of the GOP of a frame, as in `key:3`; 0 before the first
    /// keyframe.
    pub fn gop(&self, frame: u32) -> i64 {
        let before = self.index.frames.iter().take(frame as usize + 1);
        before.filter(|f| f.is_keyframe).count() as i64
    }

    /// The syntax of the headers of a frame.
    pub fn headers(&mut self, frame: u32) -> Result<RecordedAu, Failure> {
        Ok(self.session.headers(frame)?)
    }

    /// The picture of a frame and its blocks.
    pub fn picture(&self, frame: u32, capture: Capture) -> Result<Arc<DecodedFrame>, Failure> {
        let mut session = self.session.share();
        session.set_capture(capture);
        let picture = session.frame(frame);
        picture.map_err(|e| Failure::Read(format!("frame {frame} has no picture: {e}")))
    }

    /// Decodes `frames` (ascending) and calls `each` for every one of them.
    pub fn decode(&self, frames: &[u32], mut each: impl FnMut(u32, Decoded)) {
        let mut session = self.session.share();
        let mut progress = Progress::new("decoding");
        for (n, &frame) in frames.iter().enumerate() {
            progress.show(|| format!("{n} of {} frames", frames.len()));
            let picture = session.frame(frame);
            let decoded = Decoded {
                problem: picture_problem(&self.index, frame, &picture),
                stats: picture.ok().and_then(|p| BlockStats::of(&p.analysis)),
            };
            each(frame, decoded);
        }
    }
}
