//! `frame` and `headers`.

mod common;

use common::{column, fixture, json, run, text, Broken};
use serde_json::{json, Value};

#[test]
fn frame_agrees_with_the_list_of_frames() {
    let file = fixture("hevc_8bit.mp4");
    let names = "disp,time,size,poc,slice_qp,refs_l0,qp_mean,qp_range,skip";
    let list = json(&["frames", &file, "--limit", "0", "--show", names]);
    let rows = list["rows"].as_array().unwrap();
    let frame = json(&["frame", &file, "30"]);
    for (name, value) in rows[30].as_object().unwrap() {
        assert_eq!(&frame[name], value, "{name}");
    }
    assert_eq!(frame["problems"], json!([]));

    // Exactly the frames that refer to it.
    let refs = json(&["frames", &file, "--limit", "0", "--show", "refs_l0,refs_l1"]);
    let lists = column(&refs, "refs_l0")
        .into_iter()
        .zip(column(&refs, "refs_l1"));
    let has_it = |list: &Value| list.as_array().unwrap().contains(&json!(30));
    let users: Vec<usize> = lists
        .enumerate()
        .filter(|(_, (l0, l1))| has_it(l0) || has_it(l1))
        .map(|(i, _)| i)
        .collect();
    assert!(!users.is_empty());
    assert_eq!(frame["used_by"], json!(users));

    // The same frame, by its place on the screen.
    let disp = format!("disp:{}", frame["disp"]);
    assert_eq!(json(&["frame", &file, &disp])["frame"], 30);
}

#[test]
fn a_damaged_frame_says_so() {
    let broken = Broken::frame_40();
    let frame = json(&["frame", broken.path(), "40"]);
    let problems = frame["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0]["severity"], "error");
    let frame = json(&["frame", broken.path(), "39"]);
    assert_eq!(frame["problems"], json!([]));
}

#[test]
fn headers_give_the_values_of_the_syntax() {
    let file = fixture("h264_prog.mp4");
    let sps = json(&["headers", &file, "key:1", "--nal", "sps"]);
    let nal = &sps["nals"][0];
    assert_eq!(sps["nals"].as_array().unwrap().len(), 1);
    // An MP4 has it in its own header.
    assert_eq!(
        (&nal["name"], &nal["in_file"]),
        (&json!("SPS"), &json!(false))
    );
    let value = |field: &str| {
        let rows = sps["rows"].as_array().unwrap();
        let row = rows
            .iter()
            .find(|r| r["field"].as_str().unwrap().ends_with(field));
        row.unwrap_or_else(|| panic!("no {field}"))["value"].clone()
    };
    assert_eq!(value("profile_idc"), 100);
    assert_eq!(value("pic_width_in_mbs_minus1"), 19);
    assert_eq!(value("vui_parameters.time_scale"), 50);
    assert_eq!(sps["remaining"], 0);

    let qp = json(&["headers", &file, "30", "--field", "slice_qp"]);
    let rows = qp["rows"].as_array().unwrap();
    assert!(!rows.is_empty());
    let one = json(&["headers", &file, "30", "--limit", "1"]);
    assert_eq!(one["rows"].as_array().unwrap().len(), 1);
    assert!(one["remaining"].as_u64().unwrap() > 0);

    // Only a keyframe has parameter sets.
    assert_eq!(text(&["headers", &file, "30", "--nal", "SPS"]).0, 2);
    // An option without its value explains itself.
    let missing = run(&["frames", &file, "--show"]);
    let stderr = String::from_utf8(missing.stderr).unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(stderr.starts_with("error: a value is required for '--show"));
    assert!(stderr.contains("slice_qp"), "{stderr}");
    let help = text(&["frames", &file, "--show", "--help"]);
    assert_eq!(help, text(&["frames", "--help"]));
    // A list needs `frames`.
    assert_eq!(text(&["headers", &file, "1..3"]).0, 2);
}

#[test]
fn headers_suggest_the_names() {
    for (name, slice) in [("h264_prog.mp4", "Coded slice"), ("hevc_8bit.mp4", "TRAIL")] {
        let file = fixture(name);
        let list = json(&["headers", &file, "key:1", "--nal"]);
        let nals = list["nals"].as_array().unwrap();
        assert!(nals.iter().any(|nal| nal["name"] == "SPS"));
        assert_eq!(list["rows"], Value::Null);

        let list = json(&["headers", &file, "key:1", "--nal", "SPS", "--field"]);
        let names = column(&list, "field");
        let has = |field: &str| names.contains(&json!(field));
        assert!(has("level_idc") || has("general_level_idc"), "{name}");
        assert!(column(&list, "name").iter().all(|nal| nal == "SPS"));

        let slices = json(&["headers", &file, "30", "--nal", "slice"]);
        let nal = slices["nals"][0]["name"].as_str().unwrap();
        assert!(nal.starts_with(slice), "{nal}");

        // The names in the help.
        let fields = "width height profile level bit_depth time_scale qp \
                      slice_type order_cnt num_ref deblocking";
        for field in fields.split_whitespace() {
            let found = json(&["headers", &file, "key:1", "--field", field]);
            assert!(!column(&found, "value").is_empty(), "{name} {field}");
        }

        let wrong = run(&["headers", &file, "key:1", "--field", "heigth"]);
        let stderr = String::from_utf8(wrong.stderr).unwrap();
        assert_eq!(wrong.status.code(), Some(2));
        assert!(stderr.contains("height"), "{stderr}");
    }
}
