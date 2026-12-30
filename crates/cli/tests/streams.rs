//! `info`, `check` and `frames`.

mod common;

use common::{column, fixture, json, run, text, Broken};
use serde_json::{json, Value};

#[test]
fn info_describes_the_stream() {
    let info = json(&["info", &fixture("h264_prog.mp4")]);
    for (name, value) in [
        ("schema", json!(1)),
        ("codec", json!("H.264")),
        ("width", json!(320)),
        ("frames", json!(75)),
        ("sps_frame_rate", json!(25.0)),
        ("real_frame_rate", json!(25.0)),
        ("i_frames", json!(3)),
        ("keyframe_distance", json!([25, 25])),
        ("tier", Value::Null),
        ("errors", json!(0)),
    ] {
        assert_eq!(info[name], value, "{name}");
    }
    // A raw stream has no timestamps: that is not known, not 0.
    let info = json(&["info", &fixture("h264_prog.264")]);
    assert_eq!(info["duration"], Value::Null);
    assert_eq!(info["bitrate"], Value::Null);
}

#[test]
fn frames_shows_the_selected_columns_and_says_what_is_left() {
    let file = fixture("h264_prog.mp4");
    let all = json(&["frames", &file]);
    assert_eq!(all["rows"].as_array().unwrap().len(), 50);
    assert_eq!(all["remaining"], 25);
    let all = json(&["frames", &file, "--limit", "0"]);
    assert_eq!(all["remaining"], 0);
    let sizes = column(&all, "size");
    assert_eq!(sizes.len(), 75);

    let sorted = json(&["frames", &file, "--sort", "size", "--limit", "3"]);
    let mut largest: Vec<_> = sizes.iter().map(|s| s.as_u64().unwrap()).collect();
    largest.sort_by_key(|&s| std::cmp::Reverse(s));
    assert_eq!(column(&sorted, "size"), largest[..3]);

    let some = json(&["frames", &file, "key:2..26", "--show", "qp_mean,qp_range"]);
    let rows = some["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let names: Vec<_> = rows[0].as_object().unwrap().keys().collect();
    assert_eq!(names, ["frame", "type", "qp_mean", "qp_range"]);
    assert_eq!(rows[0]["frame"], 25);
    let mean = rows[0]["qp_mean"].as_f64().unwrap();
    let range = rows[0]["qp_range"].as_array().unwrap();
    assert!(range[0].as_f64().unwrap() < mean && mean < range[1].as_f64().unwrap());

    // The text has the same names.
    let (code, out) = text(&["frames", &file, "25", "--show", "qp_mean,qp_range"]);
    assert_eq!(code, 0);
    let header: Vec<_> = out.lines().next().unwrap().split_whitespace().collect();
    assert_eq!(header, names);
    let (_, out) = text(&["frames", &file]);
    assert!(out.contains("25 more rows"));
}

#[test]
fn a_sort_by_a_decoded_value_decodes_every_frame() {
    let file = fixture("hevc_8bit.mp4");
    let args = ["frames", &file, "--show", "skip", "--limit"];
    let all = json(&[&args[..], &["0"]].concat());
    let mut skip: Vec<_> = column(&all, "skip");
    skip.sort_by(|a, b| b.as_f64().unwrap().total_cmp(&a.as_f64().unwrap()));
    let top = json(&[&args[..], &["4", "--sort", "skip"]].concat());
    assert_eq!(column(&top, "skip"), skip[..4]);
    let low = json(&[&args[..], &["1", "--sort", "skip", "--reverse"]].concat());
    assert_eq!(column(&low, "skip"), skip[74..]);
    // Texts have two directions, too.
    let first = |args: &[&str]| {
        let args = [&["frames", &file, "--limit", "1", "--sort", "type"], args].concat();
        column(&json(&args), "type")
    };
    assert_eq!(
        (first(&[]), first(&["--reverse"])),
        (vec!["B".into()], vec!["P".into()])
    );
}

#[test]
fn groups_are_complete_and_cover_the_stream() {
    let file = fixture("h264_prog.mp4");
    let sizes = json(&["frames", &file, "--limit", "0", "--show", "size,qp_mean"]);
    let sizes: Vec<_> = sizes["rows"].as_array().unwrap().clone();
    let gops = json(&[
        "frames",
        &file,
        "--by",
        "gop",
        "--show",
        "last,frames,size,bitrate,qp_mean",
    ]);
    let gops = gops["rows"].as_array().unwrap();
    assert_eq!(gops.len(), 3);
    for (n, gop) in gops.iter().enumerate() {
        let frames = &sizes[n * 25..(n + 1) * 25];
        let size: u64 = frames.iter().map(|f| f["size"].as_u64().unwrap()).sum();
        let qp: f64 = frames.iter().map(|f| f["qp_mean"].as_f64().unwrap()).sum();
        assert_eq!(gop["gop"], n + 1);
        assert_eq!(
            (&gop["first"], &gop["last"]),
            (&json!(n * 25), &json!(n * 25 + 24))
        );
        assert_eq!(gop["size"], size);
        // One second per GOP.
        assert_eq!(gop["bitrate"], size as f64 * 8.0 / 1000.0);
        assert!((gop["qp_mean"].as_f64().unwrap() - qp / 25.0).abs() < 1e-5);
    }
    // One frame selects its whole group.
    let gop = json(&["frames", &file, "30", "--by", "gop"]);
    assert_eq!(column(&gop, "frames"), [25]);
    let seconds = json(&["frames", &file, "--by", "second"]);
    assert_eq!(column(&seconds, "second"), [0, 1, 2]);
    assert_eq!(column(&seconds, "frames"), [25, 25, 25]);
    let raw = fixture("h264_prog.264");
    assert_eq!(text(&["frames", &raw, "--by", "second"]).0, 2);
    let gops = json(&["frames", &raw, "--by", "gop"]);
    assert_eq!(
        column(&gops, "bitrate"),
        [Value::Null, Value::Null, Value::Null]
    );
}

#[test]
fn check_finds_damage_that_only_the_decoder_sees() {
    let good = json(&["check", &fixture("h264_prog.264")]);
    assert_eq!(good["checked"]["pictures"], 75);
    assert_eq!((&good["errors"], &good["warnings"]), (&json!(0), &json!(0)));
    assert_eq!(text(&["check", &fixture("h264_prog.264")]).0, 0);

    let broken = Broken::frame_40();
    let file = broken.path();
    let check = json(&["check", file]);
    assert_eq!(check["errors"], 1);
    assert_eq!(column(&check, "frames"), [json!([40])]);
    assert_eq!(text(&["check", file]).0, 1);
    // The headers are good, and so are the other frames.
    let fast = json(&["check", file, "--fast"]);
    assert_eq!(
        (&fast["errors"], &fast["checked"]["pictures"]),
        (&json!(0), &Value::Null)
    );
    assert_eq!(text(&["check", file, "--fast"]).0, 0);
    assert_eq!(text(&["check", file, "..39"]).0, 0);
    assert_eq!(text(&["check", file, "40"]).0, 1);
    let frames = json(&["frames", file, "--sort", "damaged", "--limit", "2"]);
    assert_eq!(column(&frames, "frame"), [40, 0]);
    let frames = json(&["frames", file, "39..40", "--show", "problem,damaged"]);
    assert_eq!(column(&frames, "problem"), [Value::Null, Value::Null]);
    assert_eq!(column(&frames, "damaged"), [false, true]);
    let gops = json(&["frames", file, "--by", "gop", "--show", "damaged"]);
    assert_eq!(column(&gops, "damaged"), [0, 1, 0]);
}

#[test]
fn a_missing_end_is_a_warning() {
    let cut = Broken::new("hevc_10bit.mkv", |data| data.truncate(data.len() / 2));
    let check = json(&["check", cut.path()]);
    assert_eq!(check["errors"], 0);
    let messages = column(&check, "message");
    let mut messages = messages.iter().map(|m| m.as_str().unwrap());
    assert!(messages.any(|m| m.starts_with("the video ends")));
    assert_eq!(text(&["check", cut.path()]).0, 0);
    assert_eq!(text(&["check", cut.path(), "--strict"]).0, 1);
}

#[test]
fn failures_have_their_own_exit_code_and_leave_stdout_empty() {
    let file = fixture("h264_prog.mp4");
    for (code, args) in [
        (2, &["frames", &file, "75"][..]),
        (2, &["frames", &file, "abc"]),
        (2, &["frames", &file, "--show", "sise"]),
        (2, &["frames", &file, "--sort", "sise"]),
        (2, &["frames"]),
        (3, &["info", "/no/such/file"]),
        (3, &["info", &fixture("generate.sh")]),
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert!(output.stdout.is_empty() && !output.stderr.is_empty());
    }
    let wrong = run(&["frames", &file, "--show", "sise"]);
    let message = String::from_utf8(wrong.stderr).unwrap();
    assert!(message.contains("\"sise\"") && message.contains("slice_qp"));
}

/// `streamlens-cli … | head -1`
#[test]
fn a_reader_that_stops_early_is_no_error() {
    use std::process::{Command, Stdio};
    let broken = Broken::frame_40();
    // The exit code still tells what `check` found.
    for (code, args) in [
        (0, ["frames", broken.path()]),
        (1, ["check", broken.path()]),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_streamlens-cli"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert!(output.stderr.is_empty());
    }
}
