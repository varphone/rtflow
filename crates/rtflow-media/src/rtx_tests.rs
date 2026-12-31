use super::*;

#[test]
fn rtx_payload_types_are_distinct_and_do_not_collide() {
    let description = MediaDescription::new(
        "rtx",
        vec![
            TrackDescription::h264_video(0, &[], &[], 640, 360, 30),
            TrackDescription::h264_video(1, &[], &[], 320, 180, 30),
        ],
    );
    let configs = rtx_configs(&description);
    assert_eq!(configs.len(), 2);
    let first = configs.get(&0).unwrap();
    let second = configs.get(&1).unwrap();
    assert_ne!(first.payload_type, second.payload_type);
    assert_eq!(first.apt, 96);
    assert!(first.payload_type >= 96 && first.payload_type <= 127);
    assert_ne!(first.ssrc, second.ssrc);
}

#[test]
fn srtp_tracks_get_rtx_config() {
    let mut track = TrackDescription::h264_video(0, &[], &[], 640, 360, 30);
    track.crypto = Some(crate::crypto::SdpCrypto {
        tag: 1,
        crypto_suite: "AES_128_CM_HMAC_SHA1_80".into(),
        key_params: "inline:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
        session_params: None,
    });
    let description = MediaDescription::new("srtp", vec![track]);
    assert_eq!(rtx_configs(&description).len(), 1);
}
