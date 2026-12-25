//! The recorded fields against the raw bytes of the access unit: the link
//! between the Headers panel and the Bytes panel.

use streamlens_core::{FieldNode, FieldValue, RecordedNal, Session};

/// Fields checked, by where the emulation prevention bytes are.
#[derive(Debug, Default)]
struct Checked {
    fields: usize,
    behind: usize,
    across: usize,
}

fn leaves<'a>(
    nodes: &'a [FieldNode],
    path: &mut Vec<usize>,
    out: &mut Vec<(Vec<usize>, &'a FieldNode)>,
) {
    for (i, node) in nodes.iter().enumerate() {
        path.push(i);
        if node.bit_len() > 0 {
            out.push((path.clone(), node));
        }
        leaves(&node.children, path, out);
        path.pop();
    }
}

/// Whether these bits are the value: as `u(n)`, `i(n)` or bytes, or as one
/// Exp-Golomb code. The tree does not say how a field was coded.
fn reads_as(bits: &[u8], value: &FieldValue) -> bool {
    let number = |bits: &[u8]| bits.iter().fold(0u128, |n, &b| n << 1 | u128::from(b));
    let raw = number(bits);
    let zeros = bits.iter().take_while(|&&b| b == 0).count();
    let code = (bits.len() == 2 * zeros + 1).then(|| raw as i128 - 1);
    match value {
        FieldValue::Flag(v) => bits == [u8::from(*v)],
        FieldValue::Uint(v) => raw == u128::from(*v) || code == Some(i128::from(*v)),
        FieldValue::Int(v) => {
            let v = i128::from(*v);
            let signed = raw as i128 - (i128::from(bits[0]) << bits.len());
            v == signed || code == Some(if v > 0 { 2 * v - 1 } else { -2 * v })
        }
        FieldValue::Bytes(v) => bits
            .chunks(8)
            .map(|b| number(b) as u8)
            .eq(v.iter().copied()),
        FieldValue::Derived(_) => false,
    }
}

fn check_nal(nal: &RecordedNal, raw: &[u8], checked: &mut Checked, at: &str) {
    let mut fields = Vec::new();
    leaves(&nal.tree.roots, &mut Vec::new(), &mut fields);
    let removed = &nal.emulation_prevention;
    let is_removed = |byte: usize| removed.binary_search(&(byte as u32)).is_ok();
    for (path, field) in fields {
        let what = format!("{at} {} {}", nal.name, field.name);
        let bytes = nal.bytes_of(field);
        let kept: Vec<usize> = bytes.clone().filter(|&b| !is_removed(b)).collect();
        let first = field.bit_offset as usize % 8;
        let bits: Vec<u8> = kept
            .iter()
            .flat_map(|&b| (0..8).rev().map(move |shift| raw[b] >> shift & 1))
            .skip(first)
            .take(field.bit_len() as usize)
            .collect();
        assert!(reads_as(&bits, &field.value), "{what}: {bits:?}");

        // Back from each byte: this field, or one before it that ends in
        // the same byte.
        assert_eq!(
            nal.field(&path).map(|f| f.bit_offset),
            Some(field.bit_offset)
        );
        for &byte in &kept {
            let found = nal.field_at(byte).expect("a field");
            let start = nal.field(&found).expect("its node").bit_offset;
            assert!(
                nal.bytes_of(nal.field(&found).unwrap()).contains(&byte),
                "{what}"
            );
            assert!(start <= field.bit_offset, "{what}");
            assert!(found == path || byte == bytes.start, "{what}");
        }
        assert!(bytes.end <= nal.parsed_bytes(), "{what}");

        checked.fields += 1;
        checked.behind += usize::from(removed.iter().any(|&r| (r as usize) < bytes.start));
        checked.across += usize::from(kept.len() < bytes.len());
    }
    for &byte in removed {
        assert_eq!(raw[byte as usize], 3, "{at}");
        assert_eq!(nal.field_at(byte as usize), None, "{at}");
    }
}

fn check(path: &std::path::Path, frames: u32) -> Checked {
    let mut checked = Checked::default();
    let mut session = Session::open(path, |_| {}).expect("open");
    let count = session.index().frames.len() as u32;
    for frame in 0..count.min(frames) {
        let au = session.headers(frame).expect("headers");
        for nal in &au.nals {
            let at = format!("{} frame {frame}", path.display());
            check_nal(nal, au.bytes(nal), &mut checked, &at);
        }
    }
    checked
}

#[test]
fn every_field_reads_its_value_from_the_raw_bytes() {
    let mut total = Checked::default();
    for name in [
        "h264_prog.mp4",
        "h264_prog.264",
        "h264_sei.264",
        "h264_interlaced.264",
        "h264.ts",
        "hevc_8bit.mp4",
        "hevc_10bit.mkv",
        "hevc_sei.265",
        "hevc_slices.265",
        "hevc_scaling_lists.265",
    ] {
        let path = format!("{}/../../fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let checked = check(path.as_ref(), u32::MAX);
        println!("{name}: {checked:?}");
        assert!(checked.fields > 100, "{name}: {checked:?}");
        total.behind += checked.behind;
        total.across += checked.across;
    }
    assert!(total.behind > 0 && total.across > 0, "{total:?}");
}
