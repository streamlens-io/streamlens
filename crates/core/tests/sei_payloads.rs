//! Registered user data (ATSC captions and AFD, HDR10+) and H.265 time code
//! have no encoder that writes them, so these tests insert hand-built SEI
//! messages into a fixture and check our fields against what FFmpeg's
//! decoder exports as frame side data.

use streamlens_core::{FieldNode, FieldValue, Session};

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(name)
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn put(&mut self, n: u32, v: u64) -> &mut Self {
        for i in (0..n).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let bit = (v >> i) & 1;
            *self.bytes.last_mut().unwrap() |= (bit as u8) << (7 - self.bits % 8);
            self.bits += 1;
        }
        self
    }

    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        for &x in b {
            self.put(8, x as u64);
        }
        self
    }
}

/// An SEI NAL (`header`) with one message per (type, payload), RBSP
/// trailing bits and emulation prevention.
fn sei_nal(header: &[u8], messages: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut rbsp = Vec::new();
    for (t, payload) in messages {
        rbsp.push(*t);
        rbsp.push(payload.len() as u8);
        rbsp.extend_from_slice(payload);
    }
    rbsp.push(0x80);
    let mut nal = header.to_vec();
    let mut zeros = 0;
    for b in rbsp {
        if zeros >= 2 && b <= 3 {
            nal.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        nal.push(b);
    }
    nal
}

/// `fixture` with `sei` in front of the first slice, as a temp file.
fn with_sei(fixture_name: &str, sei: &[u8], is_vcl: impl Fn(&[u8]) -> bool) -> std::path::PathBuf {
    let data = std::fs::read(fixture(fixture_name)).unwrap();
    let mut out = Vec::new();
    let mut done = false;
    for nal in streamlens_syntax::nal::iter_nals(&data) {
        if !done && is_vcl(nal.bytes) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(sei);
            done = true;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal.bytes);
    }
    let ext = fixture_name.rsplit('.').next().unwrap();
    let path = std::env::temp_dir().join(format!(
        "streamlens-sei-{}-{}.{ext}",
        std::process::id(),
        fixture_name.replace('.', "_")
    ));
    std::fs::write(&path, &out).unwrap();
    path
}

/// `key=value` lines of ffprobe's side data for the first frame.
fn ffprobe_side_data(path: &std::path::Path) -> Vec<(String, String)> {
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_frames"])
        .args(["-read_intervals", "%+#1", "-of", "flat"])
        .arg(path)
        .output()
        .expect("ffprobe available");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains("side_data"))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_string(), v.trim_matches('"').to_string()))
        .collect()
}

/// Every value of the fields named `name` in frame 0's Headers tree.
fn our_values(path: &std::path::Path, name: &str) -> Vec<String> {
    fn walk(n: &FieldNode, name: &str, out: &mut Vec<String>) {
        if n.name == name {
            out.push(match &n.value {
                FieldValue::Derived(s) => s.clone(),
                v => v.to_string(),
            });
        }
        for c in &n.children {
            walk(c, name, out);
        }
    }
    let mut session = Session::open(path, |_| {}).unwrap();
    let mut out = Vec::new();
    for nal in session.headers(0).unwrap().nals {
        for root in &nal.tree.roots {
            walk(root, name, &mut out);
        }
    }
    out
}

#[test]
fn hdr10plus_and_time_code_match_ffmpeg() {
    let mut hdr = BitWriter::default();
    // T.35 header: United States, Samsung, ST 2094-40 application 4.
    hdr.put(8, 0xB5).put(16, 0x003C).put(16, 0x0001).put(8, 4);
    // version, one window, target 400 nits, no peak luminance grid
    hdr.put(8, 1).put(2, 1).put(27, 400).put(1, 0);
    hdr.put(17, 1000).put(17, 2000).put(17, 3000).put(17, 500);
    hdr.put(4, 2)
        .put(7, 50)
        .put(17, 1234)
        .put(7, 99)
        .put(17, 4321);
    hdr.put(10, 5).put(1, 0);
    // tone mapping with two Bezier anchors, no saturation mapping
    hdr.put(1, 1)
        .put(12, 100)
        .put(12, 200)
        .put(4, 2)
        .put(10, 300)
        .put(10, 600);
    hdr.put(1, 0);
    let mut tc = BitWriter::default();
    // one full clock timestamp 01:56:34:12, no time offset
    tc.put(2, 1)
        .put(1, 1)
        .put(1, 0)
        .put(5, 0)
        .put(1, 1)
        .put(1, 0)
        .put(1, 0);
    tc.put(9, 12).put(6, 34).put(6, 56).put(5, 1).put(5, 0);
    let sei = sei_nal(&[0x4E, 0x01], &[(4, hdr.bytes), (136, tc.bytes)]);
    let path = with_sei("hevc_8bit.265", &sei, |n| (n[0] >> 1) & 0x3F < 32);
    let theirs = ffprobe_side_data(&path);

    // ffprobe's names, ours where they differ.
    for (ffprobe, ours) in [
        ("application version", "application_version"),
        ("num_windows", "num_windows"),
        (
            "targeted_system_display_maximum_luminance",
            "targeted_system_display_maximum_luminance",
        ),
        ("maxscl", "maxscl"),
        ("average_maxrgb", "average_maxrgb"),
        (
            "num_distribution_maxrgb_percentiles",
            "num_distribution_maxrgb_percentiles",
        ),
        (
            "distribution_maxrgb_percentage",
            "distribution_maxrgb_percentages",
        ),
        (
            "distribution_maxrgb_percentile",
            "distribution_maxrgb_percentiles",
        ),
        ("fraction_bright_pixels", "fraction_bright_pixels"),
        ("knee_point_x", "knee_point_x"),
        ("knee_point_y", "knee_point_y"),
        ("num_bezier_curve_anchors", "num_bezier_curve_anchors"),
        ("bezier_curve_anchors", "bezier_curve_anchors"),
    ] {
        // Rationals: the numerator is the coded value.
        let expected: Vec<String> = theirs
            .iter()
            .filter(|(k, _)| k.ends_with(&format!(".{ffprobe}")))
            .map(|(_, v)| v.split('/').next().unwrap().to_string())
            .collect();
        assert!(!expected.is_empty(), "ffprobe has no {ffprobe}");
        assert_eq!(our_values(&path, ours), expected, "{ours}");
    }
    let timecode: Vec<String> = theirs
        .iter()
        .filter(|(k, _)| k.ends_with("timecode.0.value"))
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(timecode, ["01:56:34:12"]);
    assert_eq!(our_values(&path, "timecode"), timecode);
}

#[test]
fn atsc_captions_and_afd_match_ffmpeg() {
    let mut cc = BitWriter::default();
    // T.35 header: United States, ATSC, "GA94", cc_data
    cc.put(8, 0xB5).put(16, 0x0031).bytes(b"GA94").put(8, 3);
    // process_em, process_cc, no additional data, two constructs, em_data
    cc.put(1, 1).put(1, 1).put(1, 0).put(5, 2).put(8, 0xFF);
    // field 1 "Hi" with odd parity, then 608 padding; closing marker
    cc.put(5, 0x1F)
        .put(1, 1)
        .put(2, 0)
        .put(8, 0xC8)
        .put(8, 0xE9);
    cc.put(5, 0x1F)
        .put(1, 1)
        .put(2, 0)
        .put(8, 0x80)
        .put(8, 0x80);
    cc.put(8, 0xFF);
    let mut afd = BitWriter::default();
    // "DTG1": active_format_flag set, active_format 9
    afd.put(8, 0xB5).put(16, 0x0031).bytes(b"DTG1");
    afd.put(1, 0).put(1, 1).put(6, 1).put(4, 0xF).put(4, 9);
    let sei = sei_nal(&[0x06], &[(4, cc.bytes), (4, afd.bytes)]);
    let path = with_sei("h264_prog.264", &sei, |n| matches!(n[0] & 0x1F, 1 | 5));
    let theirs = ffprobe_side_data(&path);

    let types: Vec<&str> = theirs
        .iter()
        .filter(|(k, _)| k.ends_with("side_data_type"))
        .map(|(_, v)| v.as_str())
        .collect();
    assert!(
        types.contains(&"ATSC A53 Part 4 Closed Captions"),
        "{types:?}"
    );
    assert_eq!(our_values(&path, "cc_count"), ["2"]);
    assert_eq!(our_values(&path, "cea608_field1_text"), ["Hi"]);
    let active_format: Vec<String> = theirs
        .iter()
        .filter(|(k, _)| k.ends_with(".active_format"))
        .map(|(_, v)| v.clone())
        .collect();
    assert_eq!(active_format, ["9"]);
    assert_eq!(our_values(&path, "active_format"), active_format);
}
