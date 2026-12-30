//! Runs the program like a user does.

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;

pub fn fixture(name: &str) -> String {
    format!("{}/../../fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

pub fn run(args: &[&str]) -> Output {
    let program = env!("CARGO_BIN_EXE_streamlens-cli");
    Command::new(program).args(args).output().unwrap()
}

/// Exit code and stdout.
pub fn text(args: &[&str]) -> (i32, String) {
    let output = run(args);
    let stdout = String::from_utf8(output.stdout).unwrap();
    (output.status.code().unwrap(), stdout)
}

pub fn json(args: &[&str]) -> Value {
    let output = run(&[args, &["--json"]].concat());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.is_empty(), "{args:?}: {stderr}");
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}"))
}

/// The values of one column.
#[allow(dead_code)]
pub fn column(report: &Value, name: &str) -> Vec<Value> {
    let rows = report["rows"].as_array().unwrap();
    rows.iter().map(|row| row[name].clone()).collect()
}

/// A changed copy of a fixture; the file is deleted at the end.
#[allow(dead_code)]
pub struct Broken(pub PathBuf);

#[allow(dead_code)]
impl Broken {
    pub fn new(name: &str, change: impl FnOnce(&mut Vec<u8>)) -> Self {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = format!("streamlens-cli-{}-{n}-{name}", std::process::id());
        let path = std::env::temp_dir().join(file);
        let mut data = std::fs::read(fixture(name)).unwrap();
        change(&mut data);
        std::fs::write(&path, data).unwrap();
        Self(path)
    }

    /// Wrong bytes in the slices of frame 40 of `h264_prog.264`.
    pub fn frame_40() -> Self {
        let good = fixture("h264_prog.264");
        let frame = json(&["frames", &good, "40", "--show", "offset,size"]);
        let value = |name| column(&frame, name)[0].as_u64().unwrap() as usize;
        let middle = value("offset") + value("size") / 2;
        Self::new("h264_prog.264", |data| {
            data[middle..middle + 8].iter_mut().for_each(|b| *b ^= 0x55)
        })
    }

    pub fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Broken {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}
