use serde_json::Value;
use std::{path::PathBuf, process::Command};

pub fn build() -> PathBuf {
    let built = Command::new(env!("CARGO"))
        .args([
            "build",
            "--offline",
            "--locked",
            "--message-format=json",
            "-p",
            "nexum-cli",
        ])
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    String::from_utf8(built.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record["target"]["name"] == "nexum-cli" && record["executable"].is_string())
        .unwrap()["executable"]
        .as_str()
        .unwrap()
        .into()
}
