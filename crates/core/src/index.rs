//! The stream index: everything known about every frame after the index
//! pass, and what it takes to read each frame back from the file.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use streamlens_syntax::diag::Diagnostic;
use streamlens_syntax::AuSummary;
use streamlens_types::{Codec, FrameRecord, StreamInfo};

use crate::chunked::Chunked;

/// Progress reported by the indexer while it runs.
#[derive(Debug, Clone)]
pub struct IndexProgress {
    pub frames_indexed: u32,
    /// 0.0..=1.0 when the source duration is known.
    pub fraction: Option<f32>,
}

/// Parameter sets to insert into a keyframe that has none in-band, at
/// byte offset `at` of its Annex B access unit.
#[derive(Debug, Clone)]
pub struct ParamInsertion {
    pub at: u32,
    pub bytes: Arc<[u8]>,
}

/// Everything indexed so far about one video stream: a snapshot. While
/// indexing runs, newer snapshots extend it (see [`IndexHandle`]); every
/// frame in a snapshot is final, display position included.
///
/// NAL offsets in `analysis` are relative to each frame's Annex B access
/// unit as [`crate::source::AuReader`] produces it (insertions applied).
#[derive(Debug)]
pub struct StreamIndex {
    pub codec: Codec,
    pub info: StreamInfo,
    pub frames: Chunked<FrameRecord>,
    /// Per-frame syntax analysis (same order as `frames`).
    pub analysis: Chunked<AuSummary>,
    /// Decode index at each display position (inverse of
    /// `FrameRecord::display_index`). Precomputed: the chart, ruler and
    /// playback look this up per bar/frame, and an O(n) scan there melts
    /// the UI on six-figure frame counts.
    pub display_to_decode: Chunked<u32>,
    /// (min, max) slice QP across the stream, for chart scaling.
    pub qp_range: (i8, i8),
    /// Whole-stream aggregates for the Stats panel (computed once here so
    /// the panel doesn't rescan every frame record per redraw).
    pub stats: StreamStats,
    /// Problems of the published frames, in the order they were found.
    pub diagnostics: Chunked<Diagnostic>,
    /// The analyzed file or URL; decoding reads the frames back from it.
    pub source: streamlens_media::Source,
    /// The pass started at this timestamp (ns) instead of the beginning:
    /// frame 0 is the first keyframe the demuxer reached from there.
    pub start_ns: Option<i64>,
    /// Start time and duration of the whole input in ns, when the
    /// container reports a duration.
    pub span_ns: Option<(i64, i64)>,
    /// Total size of the video track's frames in the file.
    pub video_bytes: u64,
    /// Keyframes that get parameter sets inserted (decode index → what).
    pub insertions: HashMap<u32, ParamInsertion>,
    /// The whole file has been indexed; no snapshot will follow.
    pub complete: bool,
}

/// The newest snapshot of an index that may still be growing. Cheap to
/// clone; every holder sees each new snapshot.
#[derive(Debug, Clone)]
pub struct IndexHandle(Arc<RwLock<Arc<StreamIndex>>>);

impl IndexHandle {
    pub(crate) fn new(index: Arc<StreamIndex>) -> Self {
        Self(Arc::new(RwLock::new(index)))
    }

    pub fn get(&self) -> Arc<StreamIndex> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn set(&self, index: Arc<StreamIndex>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = index;
    }
}

/// Whole-stream aggregates shown in the Stats panel.
#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    /// Frame count and total coded bytes per type, indexed I/P/B.
    pub type_counts: [u32; 3],
    pub type_bytes: [u64; 3],
    /// (min, avg, max) distance between random access points, when the
    /// stream has at least two.
    pub keyframe_distance: Option<(u32, f32, u32)>,
}

impl StreamIndex {
    /// Decode-order index of the closest random access point at or before
    /// `decode_index`.
    pub fn keyframe_before(&self, decode_index: u32) -> u32 {
        self.frames
            .iter_rev_to(decode_index as usize)
            .find(|f| f.is_keyframe)
            .map(|f| f.decode_index)
            .unwrap_or(0)
    }

    /// Keyframe to start a fresh decoder at to get `decode_index`: the one
    /// before it, or for pictures that a decode from there cannot produce
    /// (`is_rasl`) an earlier one from which decoding is correct before the
    /// next keyframe. `None` when the stream has no such keyframe.
    pub fn start_keyframe(&self, decode_index: u32) -> Option<u32> {
        let mut keyframe = self.keyframe_before(decode_index);
        if !self.frames[decode_index as usize].is_rasl {
            return Some(keyframe);
        }
        while keyframe > 0 {
            let previous = self.keyframe_before(keyframe - 1);
            if self
                .frames
                .iter_from(previous as usize)
                .take_while(|f| f.decode_index < keyframe)
                .any(|f| !f.is_rasl)
            {
                return Some(previous);
            }
            keyframe = previous;
        }
        None
    }

    /// True for pictures whose references precede the start of the stream —
    /// no decoder can produce them.
    pub fn is_undecodable_leading(&self, decode_index: u32) -> bool {
        self.start_keyframe(decode_index).is_none()
    }

    /// The frames that a player shows, in display order: without those that
    /// the container trims.
    pub fn shown(&self) -> impl DoubleEndedIterator<Item = &FrameRecord> + '_ {
        let frames = self.display_to_decode.iter();
        let frames = frames.map(|&d| &self.frames[d as usize]);
        frames.filter(|f| !f.is_trimmed)
    }

    /// Decode index shown at a display position.
    pub fn decode_for_display(&self, display_index: u32) -> Option<u32> {
        self.display_to_decode.get(display_index as usize).copied()
    }
}
