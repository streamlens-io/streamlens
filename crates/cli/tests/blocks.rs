//! `blocks`: the list, the maps and one block tell the same.

mod common;

use common::{column, fixture, json, text};
use serde_json::{json, Value};

const FILES: [&str; 2] = ["h264_prog.mp4", "hevc_8bit.mp4"];

fn numbers(report: &Value, name: &str) -> Vec<f64> {
    let values = column(report, name);
    values.iter().map(|v| v.as_f64().unwrap()).collect()
}

/// The parts of a map, row by row.
fn cells(map: &Value) -> Vec<Value> {
    let rows = column(map, "cells");
    let rows = rows.iter().map(|row| row.as_array().unwrap().clone());
    rows.flatten().collect()
}

#[test]
fn the_list_covers_the_picture_and_has_the_qp_of_the_frame() {
    for name in FILES {
        let file = fixture(name);
        let list = json(&["blocks", &file, "30", "--limit", "0"]);
        let areas = numbers(&list, "width");
        let areas = areas.iter().zip(numbers(&list, "height"));
        let areas: Vec<f64> = areas.map(|(w, h)| w * h).collect();
        assert_eq!(areas.iter().sum::<f64>(), 320.0 * 240.0, "{name}");

        let qp = numbers(&list, "qp");
        let sum: f64 = qp.iter().zip(&areas).map(|(qp, area)| qp * area).sum();
        let frame = json(&["frame", &file, "30"]);
        let mean = frame["qp_mean"].as_f64().unwrap();
        assert!((sum / (320.0 * 240.0) - mean).abs() < 1e-3, "{name}");
        assert_eq!(frame["blocks"], qp.len(), "{name}");

        let sorted = json(&["blocks", &file, "30", "--sort", "bits", "--limit", "3"]);
        let mut bits = numbers(&list, "bits");
        bits.sort_by(|a, b| b.total_cmp(a));
        assert_eq!(numbers(&sorted, "bits"), bits[..3], "{name}");
        assert_eq!(sorted["remaining"], qp.len() - 3, "{name}");
    }
}

#[test]
fn a_map_has_the_values_of_the_list() {
    for name in FILES {
        let file = fixture(name);
        let list = json(&["blocks", &file, "30", "--limit", "0"]);
        let map = |kind, size| json(&["blocks", &file, "30", "--map", kind, "--cell", size]);

        // One part for the whole picture, and parts smaller than a block.
        let bits: f64 = numbers(&list, "bits").iter().sum();
        assert_eq!(cells(&map("bits", "320")), [json!(bits)], "{name}");
        let parts = cells(&map("bits", "40"));
        assert_eq!(parts.len(), 8 * 6);
        let sum: f64 = parts.iter().map(|v| v.as_f64().unwrap()).sum();
        assert!((sum - bits).abs() < 1e-3, "{name}");

        let (qp, types) = (cells(&map("qp", "8")), cells(&map("type", "8")));
        for row in list["rows"].as_array().unwrap() {
            let value = |name: &str| row[name].as_u64().unwrap() as usize;
            let part = value("y") / 8 * 40 + value("x") / 8;
            assert_eq!(qp[part].as_f64(), row["qp"].as_f64(), "{name} {row}");
            let letter = match row["type"].as_str().unwrap() {
                "intra" => "I",
                "inter" => "P",
                "skip" => ".",
                "direct" => "D",
                _ => "M",
            };
            assert_eq!(types[part], letter, "{name} {row}");
        }
    }
}

#[test]
fn at_describes_the_block_of_the_pixel() {
    for name in FILES {
        let file = fixture(name);
        let list = json(&["blocks", &file, "30", "--sort", "bits", "--limit", "1"]);
        let row = &list["rows"][0];
        let edge = |at: &str, size: &str| row[at].as_u64().unwrap() + row[size].as_u64().unwrap();
        let last = format!("{},{}", edge("x", "width") - 1, edge("y", "height") - 1);
        let block = json(&["blocks", &file, "30", "--at", &last, "--coefficients"]);
        for (column, value) in row.as_object().unwrap() {
            assert_eq!(&block[column], value, "{name} {column}");
        }
        let rows = |name: &str| block[name].as_array().unwrap().clone();
        assert_eq!(rows("predictions").len(), row["pus"], "{name}");
        assert_eq!(rows("transforms").len(), row["tus"], "{name}");
        let coefficients = rows("coefficients");
        assert!(!coefficients.is_empty(), "{name}");
        for row in coefficients {
            // The last columns can be left out.
            let count = row["values"].as_array().unwrap().len() as u64;
            assert!((1..=row["size"].as_u64().unwrap()).contains(&count));
        }
    }
}

#[test]
fn wrong_arguments_say_what_is_right() {
    let file = fixture("h264_prog.mp4");
    for args in [
        &["--at", "320,0"][..],
        &["--at", "12"],
        &["--at", "1,1", "--map", "qp"],
        &["--coefficients"],
        &["--map", "qp", "--cell", "0"],
        &["--sort", "size"],
    ] {
        let args = [&["blocks", &file, "30"], args].concat();
        assert_eq!(text(&args).0, 2, "{args:?}");
    }
}
