use super::*;

#[test]
fn pump_flushes_previous_cue_with_end() {
    let mut pump = SubtitleCuePump::new();
    assert_eq!(pump.push(Duration::ZERO, "Hello"), None);
    assert_eq!(
        pump.push(Duration::from_secs(1), "World").as_deref(),
        Some("{\"start_ms\":0,\"end_ms\":1000,\"text\":\"Hello\"}")
    );
    // Empty text flushes the pending cue and starts none.
    assert_eq!(
        pump.push(Duration::from_secs(2), "").as_deref(),
        Some("{\"start_ms\":1000,\"end_ms\":2000,\"text\":\"World\"}")
    );
    assert_eq!(pump.push(Duration::from_secs(3), "Again"), None);
}

#[test]
fn pump_escapes_json_text() {
    let mut pump = SubtitleCuePump::new();
    let _ = pump.push(Duration::ZERO, "a\"b\\c\nd");
    let msg = pump.push(Duration::from_secs(1), "").expect("flush");
    assert!(msg.contains("\\\""), "quote escape: {msg}");
    assert!(msg.contains("\\\\"), "backslash escape: {msg}");
    assert!(msg.contains("\\n"), "newline escape: {msg}");
}
