//! The Headers panel against ffmpeg's `trace_headers` bitstream filter:
//! every syntax element ffmpeg reports must be in our tree at the same bit
//! offset with the same value. Names are not compared (ffmpeg shortens some,
//! like `gaps_in_frame_num_allowed_flag`).

use streamlens_core::{FieldNode, FieldValue, Session};

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(name)
}

/// (bit offset, name, value) of one syntax element.
type Field = (u32, String, i64);

/// Per packet, per NAL: ffmpeg's fields. A NAL starts at its
/// `forbidden_zero_bit`.
fn ffmpeg_fields(path: &std::path::Path, frames: usize) -> Vec<Vec<Vec<Field>>> {
    // -nostats: ffmpeg 6.1 ends its progress line with '\r', so the next
    // `Packet:` log line would not start at a line start.
    let out = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-nostats", "-loglevel", "trace", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-frames:v"])
        .arg(frames.to_string())
        .args(["-c", "copy", "-bsf:v", "trace_headers", "-f", "null", "-"])
        .output()
        .expect("ffmpeg available");
    assert!(out.status.success(), "ffmpeg failed on {}", path.display());
    let log = String::from_utf8_lossy(&out.stderr);
    let mut packets: Vec<Vec<Vec<Field>>> = Vec::new();
    // Bit lengths of the current NAL's fields.
    let mut lengths: Vec<u32> = Vec::new();
    for line in log.lines() {
        let Some(rest) = line
            .strip_prefix("[trace_headers @ ")
            .and_then(|l| l.split_once("] "))
            .map(|(_, r)| r)
        else {
            continue;
        };
        if rest.starts_with("Packet:") {
            packets.push(Vec::new());
            continue;
        }
        // Extradata (MP4/MKV parameter sets) precedes the first packet.
        let Some(packet) = packets.last_mut() else {
            continue;
        };
        let parts: Vec<&str> = rest.split_whitespace().collect();
        let [offset, name, bits, "=", value] = parts[..] else {
            continue;
        };
        let (Ok(offset), Ok(value)) = (offset.parse::<u32>(), value.parse::<i64>()) else {
            continue;
        };
        if !bits.chars().all(|c| c == '0' || c == '1') {
            continue;
        }
        // An SEI payload ffmpeg does not parse (ffmpeg 6.1: H.264 frame
        // packing arrangement) comes as raw bytes: nothing to compare.
        if name.starts_with("payload_byte[") {
            continue;
        }
        if name == "forbidden_zero_bit" && offset == 0 {
            packet.push(Vec::new());
            lengths.clear();
        }
        let Some(nal) = packet.last_mut() else {
            continue;
        };
        // ffmpeg prints fields over 32 bits (`*_reserved_zero_35bits`) in
        // pieces: join them. Repeated fields like `ff_byte` stay apart.
        if let (Some((o, n, v)), Some(len)) = (nal.last_mut(), lengths.last_mut()) {
            if n == name && name.ends_with("bits") && *o + *len == offset {
                *v = (*v << bits.len()) | value;
                *len += bits.len() as u32;
                continue;
            }
        }
        nal.push((offset, name.to_string(), value));
        lengths.push(bits.len() as u32);
    }
    packets
}

fn our_fields(node: &FieldNode, out: &mut Vec<Field>) {
    match &node.value {
        _ if !node.children.is_empty() => {
            for c in &node.children {
                our_fields(c, out);
            }
        }
        FieldValue::Bytes(bytes) => {
            for (i, &b) in bytes.iter().enumerate() {
                out.push((node.bit_offset + 8 * i as u32, node.name.clone(), b as i64));
            }
        }
        FieldValue::Uint(v) if node.bit_width > 0 => {
            out.push((node.bit_offset, node.name.clone(), *v as i64))
        }
        FieldValue::Int(v) if node.bit_width > 0 => {
            out.push((node.bit_offset, node.name.clone(), *v))
        }
        FieldValue::Flag(v) => out.push((node.bit_offset, node.name.clone(), *v as i64)),
        _ => {}
    }
}

#[test]
fn headers_match_ffmpeg_trace() {
    const FRAMES: usize = 24;
    let mut failures = Vec::new();
    for name in [
        "h264_prog.mp4",
        "h264_prog.264",
        "h264.ts",
        "h264_opengop.ts",
        "h264_interlaced.264",
        "hevc_8bit.mp4",
        "hevc_8bit.265",
        "hevc_10bit.mkv",
        "h264_sei.264",
        "hevc_sei.265",
    ] {
        let path = fixture(name);
        let theirs = ffmpeg_fields(&path, FRAMES);
        let mut session = Session::open(&path, |_| {}).unwrap();
        for (frame, packet) in theirs.iter().enumerate() {
            // Parameter sets inserted for decoding are not in the packet.
            let nals: Vec<_> = session
                .headers(frame as u32)
                .unwrap()
                .nals
                .into_iter()
                .filter(|n| !n.inserted)
                .collect();
            if nals.len() != packet.len() {
                failures.push(format!(
                    "{name} frame {frame}: {} NALs, ffmpeg {}",
                    nals.len(),
                    packet.len()
                ));
                continue;
            }
            for (nal, ff) in nals.iter().zip(packet) {
                let mut ours = Vec::new();
                for root in &nal.tree.roots {
                    our_fields(root, &mut ours);
                }
                for (offset, field, value) in ff {
                    if !ours.iter().any(|(o, _, v)| o == offset && v == value) {
                        let at = ours.iter().find(|(o, _, _)| o == offset);
                        failures.push(format!(
                            "{name} frame {frame} {}: ffmpeg {field} = {value} @ {offset}, ours {:?}",
                            nal.name, at
                        ));
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Both parts of a joined stream use the same parameter set ids with other
/// contents. Each frame keeps the headers that it has in its own file.
#[test]
fn headers_use_the_parameter_sets_of_their_frame() {
    let headers = |path: &std::path::Path| -> Vec<String> {
        let mut session = Session::open(path, |_| {}).expect("open");
        let frames = session.index().frames.len() as u32;
        (0..frames)
            .map(|i| format!("{:#?}", session.headers(i).unwrap().nals))
            .collect()
    };
    for (first, second) in [
        ("h264_interlaced.264", "h264_prog.264"),
        ("hevc_444.265", "hevc_8bit.265"),
    ] {
        let (first, second) = (fixture(first), fixture(second));
        let joined = [&first, &second]
            .map(|p| std::fs::read(p).unwrap())
            .concat();
        let path = std::env::temp_dir().join(format!(
            "streamlens-joined-{}-{}",
            std::process::id(),
            second.file_name().unwrap().to_str().unwrap()
        ));
        std::fs::write(&path, joined).unwrap();
        let actual = headers(&path);
        std::fs::remove_file(&path).unwrap();
        let expected = [headers(&first), headers(&second)].concat();
        assert_eq!(actual.len(), expected.len());
        for (i, (a, e)) in actual.iter().zip(&expected).enumerate() {
            assert!(a == e, "{path:?} frame {i}: {a}\nexpected: {e}");
        }
    }
}
