use std::process::Command;

#[test]
fn probe_cli_reports_fixture_file() {
    let exe = env!("CARGO_BIN_EXE_rtflow-probe");
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/h264-aac.mp4"
    );
    let out = Command::new(exe).arg(fixture).output().unwrap();
    assert!(
        out.status.success(),
        "probe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["kind"], "file");
    let tracks = value["tracks"].as_array().unwrap();
    assert!(tracks.iter().any(|t| t["codec"] == "h264"));
    assert!(
        tracks
            .iter()
            .any(|t| t["codec"] == "aac" && t["extradata_len"].as_u64().is_some_and(|n| n > 0))
    );
}

#[test]
fn probe_cli_missing_file_fails() {
    let exe = env!("CARGO_BIN_EXE_rtflow-probe");
    let out = Command::new(exe)
        .arg("/nonexistent/definitely-missing.mp4")
        .output()
        .unwrap();
    assert!(!out.status.success());
}
