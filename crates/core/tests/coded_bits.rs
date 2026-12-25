//! The measured bits of the blocks against the size of the slice data, which
//! the decoder does not take part in.

use streamlens_core::{FieldNode, FieldValue, RecordedAu, Session};

/// Bits that ivlOffset is ahead of the decoded symbols (9.3.2.5). The encoder
/// writes them at the end of each substream; the last one is the stop bit.
const OFFSET_BITS: u32 = 9;

fn is_set(nodes: &[FieldNode], name: &str) -> bool {
    nodes
        .iter()
        .any(|n| n.name == name && n.value == FieldValue::Flag(true) || is_set(&n.children, name))
}

/// Bytes of slice data per slice, without the emulation prevention bytes and
/// the cabac_zero_words.
fn slice_data(au: &RecordedAu) -> Vec<usize> {
    let slices = au.nals.iter().filter(|nal| nal.is_vcl);
    slices
        .map(|nal| {
            let bytes = au.bytes(nal);
            let is_kept = |b: &usize| !nal.emulation_prevention.contains(&(*b as u32));
            let kept = (nal.parsed_bytes()..bytes.len()).filter(is_kept);
            let data: Vec<u8> = kept.map(|b| bytes[b]).collect();
            data.iter().rposition(|&b| b != 0).unwrap() + 1
        })
        .collect()
}

fn check(name: &str) -> (usize, usize) {
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"));
    let mut session = Session::open(path.join(name), |_| {}).unwrap();
    let headers = session.headers(0).unwrap();
    let has_flag = |flag| headers.nals.iter().any(|n| is_set(&n.tree.roots, flag));
    assert!(!has_flag("tiles_enabled_flag") && !has_flag("dependent_slice_segments_enabled_flag"));
    let row_is_substream = has_flag("entropy_coding_sync_enabled_flag");

    let (mut slices, mut substreams) = (0, 0);
    for i in 0..session.index().frames.len() as u32 {
        let expected = slice_data(&session.headers(i).unwrap());
        let frame = session.frame(i).unwrap();
        let a = &frame.analysis;
        // (slice, row, bits) of each substream.
        let mut parts: Vec<(u16, u16, u32)> = Vec::new();
        for sb in &a.superblocks {
            let in_cus: u32 = a.cus_of(sb).iter().map(|cu| cu.bits.unwrap().total).sum();
            let row = if row_is_substream { sb.rect.y } else { 0 };
            match parts.last_mut() {
                Some((slice, r, bits)) if (*slice, *r) == (sb.slice_index, row) => {
                    *bits += in_cus + sb.bits_outside_cus;
                }
                _ => parts.push((sb.slice_index, row, in_cus + sb.bits_outside_cus)),
            }
        }
        let mut measured = vec![0; expected.len()];
        for (slice, _, bits) in &parts {
            measured[*slice as usize] += (bits + OFFSET_BITS).div_ceil(8) as usize;
        }
        assert_eq!(measured, expected, "{name}, frame {i}");
        slices += expected.len();
        substreams += parts.len();
    }
    (slices, substreams)
}

#[test]
fn h265_bits_add_up_to_the_slice_data() {
    for name in [
        "hevc_8bit.265",
        "hevc_10bit_unfiltered.265",
        "hevc_444.265",
        "hevc_lossless.265",
        "hevc_slices.265",
        "hevc_transform_skip.265",
    ] {
        println!("{name}: (slices, substreams) = {:?}", check(name));
    }
}
