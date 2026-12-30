//! `image`: the colors, the part of the picture and the overlays.

mod common;

use std::path::PathBuf;
use std::process::Command;

use common::{fixture, json, text};

struct Image {
    width: usize,
    rgb: Vec<u8>,
}

impl Image {
    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let at = (y * self.width + x) * 3;
        self.rgb[at..at + 3].try_into().unwrap()
    }
}

/// Runs the command and reads its file, which is deleted.
fn image(name: &str, frame: &str, args: &[&str]) -> Image {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file = format!("streamlens-cli-image-{}-{n}.png", std::process::id());
    let path: PathBuf = std::env::temp_dir().join(file);
    let file = fixture(name);
    let command = ["image", &file, frame, "-o", path.to_str().unwrap()];
    let report = json(&[&command, args].concat());

    let data = std::io::Cursor::new(std::fs::read(&path).unwrap());
    std::fs::remove_file(&path).ok();
    let mut reader = png::Decoder::new(data).read_info().unwrap();
    let mut rgb = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut rgb).unwrap();
    assert_eq!(report["image_width"], info.width);
    assert_eq!(report["image_height"], info.height);
    Image {
        width: info.width as usize,
        rgb,
    }
}

/// The colors of the first frame: FFmpeg decodes it, and the BT.709 formula
/// (limited range) converts it. FFmpeg 9.1 converts subsampled video wrongly.
fn expected_colors(name: &str, width: usize, format: &str) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        // Without the flag, FFmpeg can round the left crop down (x86).
        .args(["-v", "error", "-flags", "unaligned", "-i", &fixture(name)])
        .args(["-frames:v", "1", "-f", "rawvideo", "-pix_fmt", format, "-"])
        .output()
        .expect("ffmpeg available");
    let samples: Vec<f64> = if format.ends_with("10le") {
        let (pairs, _) = output.stdout.as_chunks();
        pairs
            .iter()
            .map(|&s| f64::from(u16::from_le_bytes(s)) / 4.0)
            .collect()
    } else {
        output.stdout.iter().map(|&s| f64::from(s)).collect()
    };
    let (sub_x, sub_y) = match &format[..7] {
        "yuv420p" => (2, 2),
        "yuv422p" => (2, 1),
        _ => (1, 1),
    };
    let luma = samples.len() * sub_x * sub_y / (sub_x * sub_y + 2);
    let chroma = luma / (sub_x * sub_y);
    let color = |i: usize| {
        let at = luma + i / width / sub_y * (width / sub_x) + i % width / sub_x;
        let y = (samples[i] - 16.0) * 255.0 / 219.0;
        let cb = (samples[at] - 128.0) * 255.0 / 224.0;
        let cr = (samples[at + chroma] - 128.0) * 255.0 / 224.0;
        [
            y + 1.5748 * cr,
            y - 0.187324 * cb - 0.468124 * cr,
            y + 1.8556 * cb,
        ]
    };
    // The cast keeps the value in 0..=255.
    (0..luma).flat_map(color).map(|v| v.round() as u8).collect()
}

#[test]
fn colors_follow_the_formula() {
    for (name, format) in [
        ("h264_prog.264", "yuv420p"),
        ("h264_cropped_all_sides.264", "yuv420p"),
        ("h264_422_10bit.264", "yuv422p10le"),
        ("h264_444.264", "yuv444p"),
        ("hevc_10bit.mkv", "yuv420p10le"),
    ] {
        let ours = image(name, "disp:0", &[]);
        let expected = expected_colors(name, ours.width, format);
        assert_eq!(ours.rgb.len(), expected.len(), "{name}");
        let difference = ours.rgb.iter().zip(&expected);
        let difference = difference.map(|(a, b)| a.abs_diff(*b)).max();
        assert!(difference <= Some(1), "{name}: {difference:?}");
    }
}

#[test]
fn a_crop_is_a_part_of_the_picture() {
    let name = "h264_prog.mp4";
    let all = image(name, "30", &[]);
    // It ends at the edge of the picture.
    let part = image(name, "30", &["--crop", "301,51,100,20", "--zoom", "3"]);
    assert_eq!((part.width, part.rgb.len()), (19 * 3, 19 * 20 * 9 * 3));
    for y in 0..60 {
        for x in 0..57 {
            assert_eq!(part.at(x, y), all.at(301 + x / 3, 51 + y / 3), "{x},{y}");
        }
    }
}

#[test]
fn overlays_are_on_their_blocks() {
    let name = "hevc_8bit.mp4";
    let list = json(&["blocks", &fixture(name), "30", "--limit", "0"]);
    let zoomed = |args: &[&str]| image(name, "30", &[&["--zoom", "4"], args].concat());
    let plain = zoomed(&[]);
    let types = zoomed(&["--overlay", "type"]);
    let lines = zoomed(&["--overlay", "partitions"]);
    let values = zoomed(&["--overlay", "values"]);
    let mut seen = Vec::new();
    for row in list["rows"].as_array().unwrap() {
        let value = |name: &str| row[name].as_u64().unwrap() as usize * 4;
        let (x, y) = (value("x"), value("y"));

        let kind = row["type"].as_str().unwrap();
        let color = match kind {
            "intra" => Some(([0.9, 0.2, 0.2], 0.3575)),
            "skip" => Some(([0.45, 0.45, 0.45], 0.2145)),
            _ => None,
        };
        let corners = [(x, y), (x + value("width") - 1, y + value("height") - 1)];
        for ((x, y), (color, alpha)) in corners.into_iter().zip(color.into_iter().cycle()) {
            for (c, color) in color.into_iter().enumerate() {
                let expected = 255.0 * color * alpha + plain.at(x, y)[c] as f64 * (1.0 - alpha);
                let drawn = types.at(x, y)[c] as f64;
                assert!((drawn - expected).abs() <= 1.0, "{row} {drawn} {expected}");
            }
            seen.push(kind);
        }

        // A line of one pixel at the edge, and nothing next to it.
        assert!(lines.at(x, y).iter().all(|&c| c >= 229), "{row}");
        assert_eq!(lines.at(x + 2, y + 2), plain.at(x + 2, y + 2), "{row}");

        // The digits stay in the block.
        let is_digit = |&(x, y): &(usize, usize)| values.at(x, y) != plain.at(x, y);
        let rows = y..y + value("height");
        let pixels = rows.flat_map(|y| (x..x + value("width")).map(move |x| (x, y)));
        let digits: Vec<_> = pixels.filter(is_digit).collect();
        assert!(digits.len() > 20, "{row}");
        assert!(digits.iter().all(|p| p.1 < y + 4 * 8 + 1), "{row}");
    }
    assert!(seen.contains(&"intra") && seen.contains(&"skip"));
}

#[test]
fn wrong_arguments_write_no_file() {
    let path = std::env::temp_dir().join("streamlens-cli-image-none.png");
    let output = path.to_str().unwrap();
    let file = fixture("h264_prog.mp4");
    for args in [
        ["--overlay", "size"],
        ["--overlay", "values"],
        ["--overlay", "sao"],
        ["--crop", "320,0,8,8"],
        ["--crop", "0,0,0,8"],
        ["--zoom", "0"],
    ] {
        let args = [&["image", &file, "30", "-o", output], &args[..]].concat();
        assert_eq!(text(&args).0, 2, "{args:?}");
        assert!(!path.exists(), "{args:?}");
    }
    let args = ["image", &file, "30", "-o", "video.mp4"];
    assert_eq!(text(&args).0, 2);
    let args = ["image", &file, "30", "-o", "/no-such-folder/a.png"];
    assert_eq!(text(&args).0, 3);
}
