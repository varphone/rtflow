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

#[test]
fn mp3_audio_tag_roundtrip() {
    let unit = AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::Mp3,
        pts: Duration::from_millis(10),
        dts: Some(Duration::from_millis(10)),
        rtp_timestamp: 4410,
        is_keyframe: true,
        data: Bytes::from(vec![0xFF, 0xFB, 0x90, 0x00]),
    };
    let tag = build_audio_tag(&unit, false);
    assert_eq!(tag[0] >> 4, FLV_AUDIO_MP3);
    match parse_audio_tag(&tag).expect("mp3 tag parses") {
        AudioData::Mp3 {
            data,
            sample_rate,
            channels,
        } => {
            assert_eq!(&data[..], &unit.data[..]);
            // Build header 0x2F: rate bits 3 (44100) and stereo bit set.
            assert_eq!(sample_rate, 44_100);
            assert_eq!(channels, 2);
        }
        other => panic!("expected Mp3 audio data, got {other:?}"),
    }
}

#[test]
fn mp3_parse_decodes_header_rate_and_channels() {
    // Sound format 2, rate bits 1 (11025), mono: low nibble 0b0100.
    let mut tag = BytesMut::new();
    tag.put_u8((FLV_AUDIO_MP3 << 4) | 0x04);
    tag.put_slice(&[0xFF, 0xFB, 0x10, 0x00]);
    match parse_audio_tag(&tag.freeze()).expect("mp3 tag parses") {
        AudioData::Mp3 {
            data,
            sample_rate,
            channels,
        } => {
            assert_eq!(&data[..], &[0xFF, 0xFB, 0x10, 0x00]);
            assert_eq!(sample_rate, 11_025);
            assert_eq!(channels, 1);
        }
        other => panic!("expected Mp3 audio data, got {other:?}"),
    }
}
