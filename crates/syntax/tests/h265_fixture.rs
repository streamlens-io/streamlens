//! End-to-end syntax test against the committed x265 fixture
//! (320x240, Main profile 8-bit, bframes=2, keyint=25, 3 s @ 25 fps = 75 frames).

use streamlens_syntax::analyzer::RecordedNal;
use streamlens_syntax::bitread::BitReader;
use streamlens_syntax::diag::{Diagnostics, Severity};
use streamlens_syntax::h265::{
    pps::parse_pps, slice::parse_slice_header, sps::parse_sps, H265Analyzer, NalHeader, NalType,
};
use streamlens_syntax::nal::{iter_nals, unescape_rbsp};
use streamlens_syntax::{AuAnalyzer, AuSummary};
use streamlens_types::FrameType;

fn fixture() -> Vec<u8> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/hevc_8bit.265");
    std::fs::read(path).expect("fixture missing — run fixtures/generate.sh")
}

/// HEVC AU splitter for tests.
/// New AU starts when:
///   (a) A non-VCL NAL of type VPS/SPS/PPS/AUD/PREFIX_SEI follows a VCL NAL, or
///   (b) A VCL NAL with first_slice_segment_in_pic_flag==1 (bit 7 of byte 2) follows a VCL.
fn split_aus(data: &[u8]) -> Vec<&[u8]> {
    let mut aus = Vec::new();
    let mut au_start: Option<usize> = None;
    let mut saw_vcl = false;

    for nal in iter_nals(data) {
        if nal.bytes.len() < 2 {
            continue;
        }
        let raw_type = (nal.bytes[0] >> 1) & 0x3F;
        let nal_type = NalType::from_raw(raw_type);
        let is_vcl = nal_type.is_vcl();

        // first_slice_segment_in_pic_flag is the first bit of the byte after the 2-byte header.
        let first_slice = is_vcl && nal.bytes.get(2).is_some_and(|b| b & 0x80 != 0);

        // AUD (35), VPS (32), SPS (33), PPS (34), PREFIX_SEI (39) after VCL start a new AU.
        let non_vcl_boundary = saw_vcl
            && !is_vcl
            && matches!(
                nal_type,
                NalType::Aud | NalType::Vps | NalType::Sps | NalType::Pps | NalType::PrefixSei
            );

        let starts_new = non_vcl_boundary || (saw_vcl && first_slice);
        if starts_new {
            aus.push(&data[au_start.unwrap()..nal.start_code_offset]);
            au_start = Some(nal.start_code_offset);
            saw_vcl = false;
        }
        au_start.get_or_insert(nal.start_code_offset);
        if is_vcl {
            saw_vcl = true;
        }
    }
    if let Some(s) = au_start {
        aus.push(&data[s..]);
    }
    aus
}

fn analyze_all() -> (Vec<AuSummary>, Diagnostics) {
    let data = fixture();
    let aus = split_aus(&data);
    let mut analyzer = H265Analyzer::new();
    let mut diags = Diagnostics::default();
    let mut summaries = Vec::new();
    for (i, au) in aus.iter().enumerate() {
        if let Some(s) = analyzer.analyze(i as u32, au, &mut diags) {
            summaries.push(s);
        }
    }
    (summaries, diags)
}

#[test]
fn analyzes_full_stream() {
    let (frames, diags) = analyze_all();

    // Zero Error-severity diagnostics.
    let errors: Vec<_> = diags
        .items
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected errors: {:?}", errors);

    assert_eq!(frames.len(), 75, "3 s @ 25 fps = 75 frames");

    let f0 = &frames[0];
    assert_eq!(f0.frame_type, FrameType::I, "frame 0 is I");
    assert!(f0.is_idr, "frame 0 is IDR");
    assert!(f0.is_keyframe, "frame 0 is keyframe");
    assert_eq!(f0.poc, 0, "frame 0 POC = 0");
    assert!(
        f0.ref_frames[0].is_empty() && f0.ref_frames[1].is_empty(),
        "IDR has no refs"
    );

    // x265 bframes=2 → stream contains B and P frames.
    assert!(
        frames.iter().any(|f| f.frame_type == FrameType::P),
        "no P frames found"
    );
    assert!(
        frames.iter().any(|f| f.frame_type == FrameType::B),
        "no B frames found"
    );

    // Every P/B frame must have at least one L0 reference.
    for f in &frames {
        if f.frame_type != FrameType::I {
            assert!(
                !f.ref_frames[0].is_empty(),
                "P/B frame poc={} has empty L0",
                f.poc
            );
        }
        if f.frame_type == FrameType::B {
            assert!(
                !f.ref_frames[1].is_empty(),
                "B frame poc={} has empty L1",
                f.poc
            );
        }
    }

    // POCs within the first GOP (25 frames) are unique.
    let mut pocs: Vec<i32> = frames.iter().take(25).map(|f| f.poc).collect();
    pocs.sort_unstable();
    pocs.dedup();
    assert_eq!(pocs.len(), 25, "duplicate POCs in first GOP");
}

#[test]
fn sps_geometry_matches_fixture() {
    let data = fixture();
    let aus = split_aus(&data);
    let mut analyzer = H265Analyzer::new();
    let mut diags = Diagnostics::default();
    analyzer.analyze(0, aus[0], &mut diags);

    let sps = analyzer.sps(0).expect("SPS id 0");

    // x265 320x240 → coded 320x240 (no padding needed since 240 is divisible by 8).
    assert_eq!(sps.coded_width(), 320, "coded width");
    assert_eq!(sps.coded_height(), 240, "coded height");
    assert_eq!(sps.display_width(), 320, "display width");
    assert_eq!(sps.display_height(), 240, "display height");

    assert_eq!(sps.chroma_format_idc, 1, "4:2:0");
    assert_eq!(sps.bit_depth_luma, 8, "8-bit luma");
    assert_eq!(sps.bit_depth_chroma, 8, "8-bit chroma");

    assert_eq!(sps.profile_name(), "Main", "Main profile");

    // x265 default CTB size is 64.
    assert!(
        matches!(sps.ctb_size_y(), 16 | 32 | 64),
        "CTB size {} not 16/32/64",
        sps.ctb_size_y()
    );

    let (num, den) = sps.frame_rate().expect("VUI timing info");
    let fps = num as f64 / den as f64;
    assert!((fps - 25.0).abs() < 0.01, "frame rate {fps} ≠ 25");
}

#[test]
fn nal_inventory_is_complete() {
    let (frames, _) = analyze_all();
    // First AU must contain VPS, SPS, PPS.
    let names: Vec<&str> = frames[0].nals.iter().map(|n| n.name).collect();
    assert!(names.contains(&"VPS"), "missing VPS in AU 0");
    assert!(names.contains(&"SPS"), "missing SPS in AU 0");
    assert!(names.contains(&"PPS"), "missing PPS in AU 0");
    // NAL offsets are strictly increasing within each AU.
    for f in &frames {
        for w in f.nals.windows(2) {
            assert!(
                w[0].offset < w[1].offset,
                "NAL offsets not increasing: {} >= {}",
                w[0].offset,
                w[1].offset
            );
        }
    }
}

/// The reference lists have num_ref_idx_active entries, so a damaged count in
/// the PPS took gigabytes of memory.
#[test]
fn damaged_reference_count_is_an_error() {
    let ue = |v: u32| {
        let bits = 32 - (v + 1).leading_zeros() as usize;
        format!("{:0width$b}", v + 1, width = 2 * bits - 1)
    };
    let pps = |default_active_minus1: u32| {
        // The ids, five flags with num_extra_slice_header_bits, the count.
        let bits = format!("11{}{}1", "0".repeat(7), ue(default_active_minus1));
        let bits = format!("{bits:0<width$}", width = bits.len() + 64);
        bits.as_bytes()
            .chunks(8)
            .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 2).unwrap())
            .collect::<Vec<u8>>()
    };
    let error = |default_active_minus1| {
        let data = pps(default_active_minus1);
        let result = parse_pps(&mut BitReader::new(&data));
        result.err().map(|e| e.to_string()).unwrap_or_default()
    };
    assert!(!error(14).contains("num_ref_idx_l0"), "{}", error(14));
    assert!(error(15).contains("num_ref_idx_l0"), "{}", error(15));
    assert!(error(4_000_000_000).contains("num_ref_idx_l0"));
}

/// Another layer (second view, alpha) in the same access units: here a copy
/// of the parameter sets and slices with other contents.
#[test]
fn ignores_other_layers() {
    let base = fixture();
    let other = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/hevc_transform_skip.265"
    ))
    .unwrap();
    let others = split_aus(&other);

    let mut expected = H265Analyzer::new();
    let mut analyzer = H265Analyzer::new();
    let mut diags = Diagnostics::default();
    for (i, au) in split_aus(&base).into_iter().take(others.len()).enumerate() {
        let mut both = au.to_vec();
        for nal in iter_nals(others[i]) {
            both.extend_from_slice(&[0, 0, 0, 1]);
            both.extend_from_slice(nal.bytes);
            let header = both.len() - nal.bytes.len();
            both[header + 1] |= 1 << 3; // nuh_layer_id = 1
        }
        let i = i as u32;
        let want = expected.analyze(i, au, &mut diags).unwrap();
        let got = analyzer.analyze(i, &both, &mut diags).unwrap();
        assert_eq!(got.slice_count, want.slice_count);
        assert_eq!((got.poc, got.slice_qp), (want.poc, want.slice_qp));
        assert!(got.nals.len() > want.nals.len());

        let trees = |nals: Vec<RecordedNal>| -> Vec<String> {
            nals.iter()
                .map(|n| format!("{:?} {:?}", n.tree, n.error))
                .collect()
        };
        let want = trees(expected.record_au(i, au));
        let got = trees(analyzer.record_au(i, &both));
        assert_eq!(got[..want.len()], want);
        assert!(got.iter().all(|t| t.ends_with(" None")));
    }
    assert!(diags.items.is_empty());
}

#[test]
fn a_layer_above_the_declared_ones_is_a_warning() {
    let mut data = fixture();
    let start = iter_nals(&data)
        .filter(|n| NalType::from_raw((n.bytes[0] >> 1) & 0x3F).is_vcl())
        .nth(1)
        .unwrap()
        .start_code_offset;
    let header = start + data[start..].iter().position(|&b| b == 1).unwrap() + 1;
    data[header + 1] = 3; // nuh_temporal_id_plus1

    let mut analyzer = H265Analyzer::new();
    let mut diags = Diagnostics::default();
    for (i, au) in split_aus(&data).into_iter().enumerate() {
        analyzer.analyze(i as u32, au, &mut diags);
    }
    assert_eq!(diags.items.len(), 1, "{:?}", diags.items);
    let found = &diags.items[0];
    assert_eq!((found.decode_index, found.severity), (1, Severity::Warning));
    assert!(found.message.starts_with("TemporalId 2 is higher"));
}

/// 7.3.6.1: the entry points and the header extension come after the part that
/// a dependent slice segment leaves out.
#[test]
fn dependent_slice_segment_header_has_entry_points() {
    let data = fixture();
    let payload = |wanted| {
        let nal = iter_nals(&data).find(|n| (n.bytes[0] >> 1) & 0x3F == wanted);
        unescape_rbsp(&nal.unwrap().bytes[2..]).0
    };
    let sps = parse_sps(&mut BitReader::new(&payload(33))).unwrap();
    let mut pps = parse_pps(&mut BitReader::new(&payload(34))).unwrap();
    pps.dependent_slice_segments_enabled_flag = true;
    pps.entropy_coding_sync_enabled_flag = true;
    pps.slice_segment_header_extension_present_flag = true;

    let fields = [
        "0",        // first_slice_segment_in_pic_flag
        "1",        // slice_pic_parameter_set_id 0
        "1",        // dependent_slice_segment_flag
        "00101",    // slice_segment_address 5, of 20 CTBs
        "011",      // num_entry_point_offsets 2
        "0001000",  // offset_len_minus1 7
        "01100100", // entry_point_offset_minus1
        "01100101", "010", // slice_segment_header_extension_length 1
        "10101010", "100", // byte_alignment()
    ];
    let bits: Vec<u8> = fields.concat().bytes().map(|b| b - b'0').collect();
    let bytes: Vec<u8> = bits
        .chunks(8)
        .map(|byte| byte.iter().fold(0, |n, bit| n << 1 | bit))
        .collect();
    let mut r = BitReader::new(&bytes);
    let nal = NalHeader {
        nal_type: NalType::TrailR,
        nuh_layer_id: 0,
        temporal_id: 0,
    };
    let header = parse_slice_header(&mut r, nal, &sps, &pps).unwrap();
    assert!(header.dependent);
    assert_eq!(r.bit_pos(), bits.len() - 3);
}
