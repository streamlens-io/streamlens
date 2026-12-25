//! An open stream: index + on-demand decoding + cache. The UI-facing API.

use std::sync::Arc;

use streamlens_media::Source;
use streamlens_syntax::analyzer::RecordedNal;
use streamlens_types::Capture;

use crate::cache::{FrameCache, DEFAULT_MEMORY_LIMIT};
use crate::decode::{DecodeService, DecodedFrame, Pumped};
use crate::index::{IndexHandle, IndexProgress, StreamIndex};
use crate::indexer::{self, Indexer, Indexing, SharedAnalyzer};
use crate::source::AuReader;
use crate::Error;

/// Frames that a session decodes again after a [`Session::rest`], at most.
const MAX_REDECODE: u32 = 300;

/// Estimated bytes of one decoded frame of this stream: the planes plus
/// roughly half again for the per-block analysis arenas, plus the stage
/// planes (predicted, unfiltered, i16 residual), the loop filter (a byte
/// per 4x4 block and at most as much for SAO) and the coefficients (6 bytes
/// each, at most 1.5 per coded byte in 9 of 10 conformance streams) when they
/// are captured.
pub fn estimated_frame_bytes(index: &StreamIndex, capture: Capture) -> usize {
    let info = &index.info;
    let bps = if info.bit_depth > 8 { 2 } else { 1 };
    let luma = info.width as usize * info.height as usize;
    let samples = luma * 3 / 2;
    let image = samples * bps;
    let stage_planes = if capture.stages {
        2 * image + 2 * samples
    } else {
        0
    };
    let loop_filter = if capture.loop_filter { luma / 8 } else { 0 };
    let coefficients = if capture.coefficients {
        9 * index.video_bytes as usize / index.frames.len().max(1)
    } else {
        0
    };
    image * 3 / 2 + stage_planes + loop_filter + coefficients
}

/// The access unit of a frame as the decoder gets it (Annex B), with the
/// syntax trees of its NALs.
#[derive(Debug, Default)]
pub struct RecordedAu {
    pub data: Vec<u8>,
    pub nals: Vec<RecordedNal>,
}

impl RecordedAu {
    /// The bytes of a NAL, without its start code.
    pub fn bytes(&self, nal: &RecordedNal) -> &[u8] {
        &self.data[nal.offset + nal.prefix..nal.offset + nal.size]
    }
}

pub struct Session {
    index: IndexHandle,
    decode: DecodeService,
    cache: FrameCache,
    /// Reader for header re-parses, opened on first use (separate from the
    /// decoder's, which stays positioned for playback).
    headers_reader: Option<AuReader>,
    /// Analyzer with the latest parameter-set state, for Headers-panel
    /// re-parses.
    analyzer: SharedAnalyzer,
    /// Background indexing this session owns; dropping it stops indexing.
    _indexing: Option<Indexing>,
}

impl Session {
    /// Indexes all of `path` and prepares decoding. Blocking; run on a
    /// worker thread and forward `progress` to the UI.
    pub fn open(
        source: impl Into<Source>,
        progress: impl FnMut(IndexProgress),
    ) -> Result<Self, Error> {
        let (index, analyzer) = Indexer.index(source, progress)?;
        let analyzer = Arc::new(std::sync::Mutex::new(analyzer));
        Ok(Self::new(IndexHandle::new(Arc::new(index)), analyzer, None))
    }

    /// Starts indexing `path` in the background and returns as soon as the
    /// first frames are indexed. `on_publish` sees every new snapshot of
    /// the growing index (the first one included); [`Self::index`] always
    /// returns the newest. With `start_ns`, indexing starts at the keyframe
    /// at or before that timestamp (MPEG-TS: possibly the one after), which
    /// becomes frame 0.
    pub fn open_progressive(
        source: &Source,
        start_ns: Option<i64>,
        progress: impl FnMut(IndexProgress) + Send + 'static,
        on_publish: impl Fn(&Arc<StreamIndex>) + Send + 'static,
    ) -> Result<Self, Error> {
        let (handle, analyzer, indexing) = indexer::start(source, start_ns, progress, on_publish)?;
        Ok(Self::new(handle, analyzer, Some(indexing)))
    }

    /// Another session on the same index (growing with it) and analyzer,
    /// with its own decoder. It is for requests in decode order: it keeps no
    /// frames behind the requested one.
    pub fn share(&self) -> Self {
        Self {
            cache: FrameCache::sequential(),
            ..Self::new(self.index.clone(), self.analyzer.clone(), None)
        }
    }

    fn new(index: IndexHandle, analyzer: SharedAnalyzer, indexing: Option<Indexing>) -> Self {
        Self {
            decode: DecodeService::new(index.clone()),
            index,
            cache: FrameCache::new(DEFAULT_MEMORY_LIMIT),
            headers_reader: None,
            analyzer,
            _indexing: indexing,
        }
    }

    /// The newest snapshot of the index.
    pub fn index(&self) -> Arc<StreamIndex> {
        self.index.get()
    }

    /// The given frame's AU with the field-level syntax trees of its NALs.
    pub fn headers(&mut self, decode_index: u32) -> Result<RecordedAu, Error> {
        if self.headers_reader.is_none() {
            self.headers_reader = Some(AuReader::open(self.index.clone())?);
        }
        let reader = self.headers_reader.as_mut().expect("opened above");
        reader.seek(decode_index)?;
        let au = reader.next_au()?;
        let analyzer = self.analyzer.lock().unwrap_or_else(|e| e.into_inner());
        let mut nals = analyzer.record_au(decode_index, &au.data);
        // Parameter sets the index inserted for decoding are not in the file.
        let index = self.index.get();
        if let Some(summary) = index.analysis.get(decode_index as usize) {
            for nal in &mut nals {
                nal.inserted = summary
                    .nals
                    .iter()
                    .any(|s| s.inserted && s.offset == nal.offset);
            }
        }
        Ok(RecordedAu {
            data: au.data,
            nals,
        })
    }

    /// Returns the decoded frame at `decode_index`. On a miss the streaming
    /// decoder advances just far enough to emit it; everything emitted on
    /// the way fills the cache, so forward stepping costs one AU per step.
    pub fn frame(&mut self, decode_index: u32) -> Result<Arc<DecodedFrame>, Error> {
        // Stale requests (e.g. queued for a previously opened file) must
        // error, not index out of bounds.
        let n = self.index.get().frames.len();
        if decode_index as usize >= n {
            return Err(Error::Pipeline(format!(
                "frame {decode_index} out of range (stream has {n} frames)"
            )));
        }
        // Explicit requests define the user position; eviction keeps the
        // cache centered on it.
        self.cache.set_pivot(decode_index);
        if let Some(f) = self.cache.get(decode_index) {
            return Ok(f);
        }
        let (frames, state) = self.decode.pump(decode_index, None)?;
        for frame in frames {
            self.cache.insert(frame);
        }
        if state == Pumped::Missing {
            return Err(Error::NoPicture(decode_index));
        }
        self.cache
            .get(decode_index)
            .ok_or_else(|| Error::Pipeline(format!("decoder produced no frame {decode_index}")))
    }

    /// Budgeted cache warm-up: advances the streaming decoder toward
    /// `decode_index` for at most `budget`, caching everything emitted, and
    /// returns whether that is done: the frame is cached, or known to be
    /// missing. Decoding continues on the
    /// pipeline's own thread between calls, so callers can hide decodes far
    /// longer than one budget inside idle gaps.
    pub fn warm_toward(
        &mut self,
        decode_index: u32,
        budget: std::time::Duration,
    ) -> Result<bool, Error> {
        let n = self.index.get().frames.len();
        if decode_index as usize >= n {
            return Err(Error::Pipeline(format!(
                "frame {decode_index} out of range (stream has {n} frames)"
            )));
        }
        if self.cache.contains(decode_index) {
            return Ok(true);
        }
        let (frames, state) = self.decode.pump(decode_index, Some(budget))?;
        for frame in frames {
            self.cache.insert(frame);
        }
        Ok(state == Pumped::Emitted || self.decode.is_missing(decode_index))
    }

    /// Frees the decoder and the cache of a session that pauses before
    /// `next`. At a long distance from the keyframe it keeps them: the way
    /// back would take too long.
    pub(crate) fn rest(&mut self, next: u32) {
        let index = self.index.get();
        let near = |keyframe| next - keyframe <= MAX_REDECODE;
        if (next as usize) < index.frames.len() && index.start_keyframe(next).is_some_and(near) {
            self.decode.stop();
            self.cache.clear();
        }
    }

    /// Changes which costly parts of the analysis are captured. Cached
    /// frames were decoded with the old setting, so the cache is dropped.
    pub fn set_capture(&mut self, capture: Capture) {
        if self.decode.capture() != capture {
            self.decode.set_capture(capture);
            self.cache.clear();
        }
    }

    /// Whether a decoded frame is already cached (no decode needed).
    pub fn is_cached(&self, decode_index: u32) -> bool {
        self.cache.contains(decode_index)
    }

    /// Whether the decoder is known to produce no picture for the frame.
    pub fn is_missing(&self, decode_index: u32) -> bool {
        self.decode.is_missing(decode_index)
    }

    /// How many frames playback decodes ahead.
    pub(crate) fn warm_ahead(&self) -> u32 {
        self.cache.warm_ahead()
    }

    /// Limits the memory (bytes) of the decoded frames kept around the
    /// playhead. What playback needs is kept in any case.
    pub fn set_memory_limit(&mut self, limit: usize) {
        self.cache.set_limit(limit);
    }
}
