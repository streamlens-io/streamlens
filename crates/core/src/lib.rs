//! Session orchestration: stream indexing, on-demand decoding, caching,
//! thumbnails and metrics. This is the only crate the UI talks to.

pub mod block_stats;
pub mod cache;
mod checks;
pub mod chunked;
pub mod coefficients;
pub mod color;
pub mod decode;
pub mod goto;
pub mod index;
pub mod indexer;
pub mod metrics;
pub mod overlays;
pub mod playback;
pub mod problems;
pub mod session;
mod source;
pub mod sweep;

pub use block_stats::BlockStats;
pub use cache::DEFAULT_MEMORY_LIMIT;
pub use checks::picture_problem;
pub use decode::{DecodeService, DecodedFrame};
pub use index::{IndexProgress, StreamIndex};
pub use indexer::Indexer;
pub use playback::{Playback, Step};
pub use problems::{ProblemGroup, Problems};
pub use session::{estimated_frame_bytes, RecordedAu, Session};
pub use streamlens_media::{silence_ffmpeg, Source};
/// The decoded picture buffer, in [`StreamIndex::analysis`].
pub use streamlens_syntax::analyzer::HeldPicture;
/// The problems the index found.
pub use streamlens_syntax::diag::{Diagnostic, Severity};
/// Syntax trees for the Headers panel; re-exported so the UI depends on
/// core only.
pub use streamlens_syntax::{analyzer::RecordedNal, FieldNode, FieldValue};
pub use sweep::{Sweep, SweepBatch, SweepFrame};

/// Errors surfaced to the UI.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("media: {0}")]
    Media(#[from] streamlens_media::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("no H.264/H.265 video stream found in {0}")]
    NoVideoStream(String),
    #[error("pipeline error: {0}")]
    Pipeline(String),
    #[error("the decoder produced no picture for frame {0}")]
    NoPicture(u32),
    #[error("unsupported codec: {0}")]
    UnsupportedCodec(String),
}
