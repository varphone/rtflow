use super::*;

#[test]
fn extracts_h265_codec_string() {
    let mut init = b"\0\0\0\0hvcC".to_vec();
    let mut payload = [0u8; 13];
    payload[0] = 1;
    payload[1] = 0x01; // profile_space 0, tier 0, profile_idc 1
    payload[12] = 93;
    init.extend_from_slice(&payload);
    assert_eq!(
        extract_h265_codec_string(&init).as_deref(),
        Some("hvc1.1.0.L93")
    );
    assert!(extract_h265_codec_string(b"no hvcC here").is_none());
}

#[test]
fn zero_durations_are_rejected() {
    let config = DashConfig {
        segment_duration: Duration::ZERO,
        ..DashConfig::default()
    };
    assert!(config.validate().is_err());
    let mut config = DashConfig::default();
    config.mpd.timescale = 0;
    assert!(config.validate().is_err());
    let config = DashConfig {
        segment_count: 0,
        ..DashConfig::default()
    };
    assert!(config.validate().is_err());
}
