use super::*;

#[test]
fn avcc_annexb_roundtrip() {
    // Create a fake AVCC stream with 2 NALUs
    let nalu1 = [0x65, 0x01, 0x02, 0x03]; // IDR
    let nalu2 = [0x41, 0x04, 0x05]; // non-IDR
    let mut avcc = BytesMut::new();
    avcc.put_u32(nalu1.len() as u32);
    avcc.put_slice(&nalu1);
    avcc.put_u32(nalu2.len() as u32);
    avcc.put_slice(&nalu2);

    let annexb = avcc_to_annexb(&avcc, None);
    let nalus = rtflow_media::bitstream::annex_b_nals(&annexb);
    assert_eq!(nalus.len(), 2);
    assert_eq!(nalus[0], &nalu1);
    assert_eq!(nalus[1], &nalu2);
}

#[test]
fn build_and_parse_video_tag() {
    let unit = AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: Duration::from_millis(100),
        dts: Some(Duration::from_millis(100)),
        rtp_timestamp: 9000,
        is_keyframe: true,
        data: Bytes::from(vec![0x00, 0x00, 0x00, 0x04, 0x65, 0x01, 0x02, 0x03]),
    };
    let tag = build_video_tag(&unit, false);
    let parsed = parse_video_tag(&tag).unwrap();
    match parsed {
        VideoData::AvcNalu {
            is_keyframe, data, ..
        } => {
            assert!(is_keyframe);
            assert_eq!(data.len(), 8);
        }
        _ => panic!("expected AvcNalu"),
    }
}

#[test]
fn aac_sequence_header() {
    let config = build_aac_sequence_header(44100, 2);
    assert_eq!(config.len(), 2);
    let (rate, ch) = parse_aac_config(Some(&config));
    assert_eq!(rate, 44100);
    assert_eq!(ch, 2);
}
