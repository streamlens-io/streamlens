use std::path::{Path, PathBuf};

use streamlens_media::{open_decoder, Demuxer, Picture};
use streamlens_types::Capture;

pub fn fixture(name: &str) -> PathBuf {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(name)
}

/// Decodes a whole file; pictures in the order they come out. Each AU is
/// tagged with its decode index. Also returns the number of AUs.
pub fn decode_file(path: PathBuf, capture: Capture) -> (Vec<Picture>, u32) {
    let mut demuxer = Demuxer::open(&path.into()).expect("open file");
    let mut decoder = open_decoder(demuxer.codec(), capture).expect("open decoder");
    // Out-of-band parameter sets (MP4/MKV) go in front of the first AU, as
    // the decoder has to see them before any slice.
    let mut pending = demuxer.config_nals().to_vec();
    let mut out = Vec::new();
    let mut tag = 0;
    while let Some(au) = demuxer.read().expect("demux") {
        if pending.is_empty() {
            decoder.decode(au.data, tag, &mut out).expect("decode");
        } else {
            pending.extend_from_slice(au.data);
            decoder.decode(&pending, tag, &mut out).expect("decode");
            pending.clear();
        }
        tag += 1;
    }
    decoder.finish(&mut out).expect("finish");
    (out, tag)
}
