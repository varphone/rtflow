use super::*;

#[test]
fn parses_rtmp_urls() {
    let parsed = parse_rtmp_url("rtmp://example.com:1935/live/cam1").unwrap();
    assert_eq!(parsed.host, "example.com");
    assert_eq!(parsed.port, 1935);
    assert_eq!(parsed.app, "live");
    assert_eq!(parsed.stream_key, "cam1");
    assert_eq!(parsed.tc_url, "rtmp://example.com:1935/live");
    let nested = parse_rtmp_url("rtmp://127.0.0.1/live/a/b").unwrap();
    assert_eq!(nested.port, 1935);
    assert_eq!(nested.stream_key, "a/b");
    assert!(parse_rtmp_url("rtsp://127.0.0.1/live/x").is_err());
    assert!(parse_rtmp_url("rtmp://127.0.0.1/").is_err());
}
