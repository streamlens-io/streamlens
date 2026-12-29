//! Decoded frames kept around the playhead, keyed by decode index.
//!
//! The cache fills up to a memory limit, then drops the frames farthest from
//! the pivot (the last explicitly requested frame — the playhead). Recency is
//! the wrong signal here: during playback the just-played frame is the most
//! recently touched while the prefetched frames ahead of the playhead are the
//! oldest, so LRU evicts exactly the frames that are about to be displayed.
//!
//! What playback still needs is never dropped, not even above the limit:
//! those frames would be decoded again at once.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::decode::{DecodedFrame, REORDER_AHEAD};

/// Default memory limit of the decoded frames.
pub const DEFAULT_MEMORY_LIMIT: usize = 2 << 30;

/// A decoded frame waits for its display behind at most this many frames
/// that follow it in decode order: the largest picture buffer of both codecs
/// (H.264 A.3.1, H.265 A.4.2).
const KEEP_BEHIND: u32 = 16;

pub struct FrameCache {
    frames: BTreeMap<u32, Arc<DecodedFrame>>,
    /// Memory of `frames`.
    bytes: usize,
    limit: usize,
    keep_behind: u32,
    /// Decode index of the last explicitly requested frame.
    pivot: u32,
}

impl FrameCache {
    pub fn new(limit: usize) -> Self {
        Self {
            frames: BTreeMap::new(),
            bytes: 0,
            limit,
            keep_behind: KEEP_BEHIND,
            pivot: 0,
        }
    }

    /// For requests in decode order only: keeps nothing behind the pivot.
    pub fn sequential() -> Self {
        Self {
            keep_behind: 0,
            ..Self::new(0)
        }
    }

    /// Marks the user-facing position. Frames are dropped at the next
    /// insert: this runs on the frame-delivery path, where freeing a 4K frame
    /// measurably delays emission (p99 +3 ms at 4K30), while inserts happen
    /// in the decode-ahead gaps.
    pub fn set_pivot(&mut self, decode_index: u32) {
        self.pivot = decode_index;
    }

    pub fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.evict();
    }

    /// How many frames playback decodes ahead: up to a third of what fits.
    pub fn warm_ahead(&self) -> u32 {
        let fitting = (self.limit * self.frames.len()).checked_div(self.bytes);
        (fitting.unwrap_or(0) / 3).clamp(8, 64) as u32
    }

    pub fn get(&self, decode_index: u32) -> Option<Arc<DecodedFrame>> {
        self.frames.get(&decode_index).cloned()
    }

    pub fn contains(&self, decode_index: u32) -> bool {
        self.frames.contains_key(&decode_index)
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
    }

    /// Stores a frame, and drops the farthest ones above the limit.
    pub fn insert(&mut self, frame: DecodedFrame) {
        self.bytes += frame.bytes();
        if let Some(old) = self.frames.insert(frame.decode_index, Arc::new(frame)) {
            self.bytes -= old.bytes();
        }
        self.evict();
    }

    fn evict(&mut self) {
        // The decoder emits frames up to REORDER_AHEAD past the warmed one.
        let keep_ahead = self.warm_ahead() + REORDER_AHEAD;
        while self.bytes > self.limit {
            let Some((&first, &last)) = self.frames.keys().next().zip(self.frames.keys().last())
            else {
                return;
            };
            let behind = self.pivot.saturating_sub(first);
            let ahead = last.saturating_sub(self.pivot);
            let farthest = if ahead > keep_ahead && ahead > behind {
                last
            } else if behind > self.keep_behind {
                first
            } else {
                return;
            };
            if let Some(frame) = self.frames.remove(&farthest) {
                self.bytes -= frame.bytes();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use streamlens_types::{Codec, FrameAnalysis, PlanarImage, StagePlanes, Subsampling};

    fn frame(idx: u32, bytes: usize) -> DecodedFrame {
        DecodedFrame {
            decode_index: idx,
            image: PlanarImage {
                width: 0,
                height: 0,
                bit_depth: 8,
                subsampling: Subsampling::Cs420,
                planes: vec![vec![0; bytes]],
            },
            analysis: Arc::new(FrameAnalysis {
                codec: Codec::H264,
                width: 0,
                height: 0,
                crop_x: 0,
                crop_y: 0,
                superblock_size: 16,
                poc: 0,
                superblocks: Vec::new(),
                cus: Vec::new(),
                pus: Vec::new(),
                tus: Vec::new(),
                stages_supported: true,
                stages: StagePlanes::default(),
                loop_filter: None,
                coefficients: None,
            }),
            is_damaged: false,
        }
    }

    fn kept(cache: &FrameCache) -> Vec<u32> {
        cache.frames.keys().copied().collect()
    }

    #[test]
    fn drops_the_farthest_frames_above_the_limit() {
        let mut cache = FrameCache::new(1000);
        for i in 0..150 {
            cache.set_pivot(i);
            cache.insert(frame(i, 10));
        }
        assert_eq!(kept(&cache), (50..150).collect::<Vec<_>>());

        // After a jump back, the frames far ahead go first.
        cache.set_pivot(20);
        cache.insert(frame(20, 10));
        let ahead: Vec<u32> = (50..149).collect();
        assert_eq!(kept(&cache), [vec![20], ahead].concat());
    }

    #[test]
    fn keeps_what_playback_needs_above_the_limit() {
        let mut cache = FrameCache::new(1);
        cache.set_pivot(20);
        for i in 0..50 {
            cache.insert(frame(i, 10));
        }
        assert_eq!(kept(&cache), (4..50).collect::<Vec<_>>());
        assert_eq!(cache.warm_ahead(), 8);

        let mut cache = FrameCache::sequential();
        cache.set_pivot(20);
        for i in 0..50 {
            cache.insert(frame(i, 10));
        }
        assert_eq!(kept(&cache), (20..50).collect::<Vec<_>>());
    }

    #[test]
    fn a_frame_again_does_not_count_twice() {
        let mut cache = FrameCache::new(100);
        cache.insert(frame(0, 10));
        cache.insert(frame(0, 30));
        assert_eq!(cache.bytes, 30);
        cache.clear();
        assert_eq!(cache.bytes, 0);
    }
}
