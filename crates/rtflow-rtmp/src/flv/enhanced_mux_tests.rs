use super::*;

fn unit(codec: Codec, data: &[u8], pts_ms: u64, dts_ms: u64, key: bool) -> AccessUnit {
    AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec,
        pts: Duration::from_millis(pts_ms),
        dts: Some(Duration::from_millis(dts_ms)),
        rtp_timestamp: 1,
        is_keyframe: key,
        data: Bytes::copy_from_slice(data),
    }
}

#[test]
fn enhanced_video_tags_round_trip_for_hevc_vp9_av1() {
    for (codec, fourcc) in [
        (Codec::H265, b"hvc1".as_slice()),
        (Codec::Vp9, b"vp09".as_slice()),
        (Codec::Av1, b"av01".as_slice()),
    ] {
        let header = unit(codec, &[1, 2, 3], 0, 0, true);
        let tag = build_video_tag(&header, true);
        assert_eq!(tag[0], 0x90, "enhanced keyframe sequence start");
        assert_eq!(&tag[1..5], fourcc);
        assert!(
            matches!(
                parse_video_tag(&tag),
                Some(VideoData::HevcSequenceHeader(_))
                    if codec == Codec::H265
            ) || matches!(
                parse_video_tag(&tag),
                Some(VideoData::Vp9SequenceHeader(_))
                    if codec == Codec::Vp9
            ) || matches!(
                parse_video_tag(&tag),
                Some(VideoData::Av1SequenceHeader(_))
                    if codec == Codec::Av1
            )
        );

        let frame = unit(codec, &[0xaa, 0xbb], 100, 90, true);
        let tag = build_video_tag(&frame, false);
        assert_eq!(tag[0], 0x91, "enhanced keyframe coded frames");
        assert_eq!(&tag[1..5], fourcc);
        match parse_video_tag(&tag) {
            Some(VideoData::HevcNalu {
                composition_time,
                data,
                is_keyframe,
            }) => {
                assert_eq!(codec, Codec::H265);
                assert_eq!(composition_time, 10);
                assert_eq!(&data[..], &[0xaa, 0xbb]);
                assert!(is_keyframe);
            }
            Some(VideoData::Vp9Nalu {
                composition_time,
                data,
                ..
            }) => {
                assert_eq!(codec, Codec::Vp9);
                assert_eq!(composition_time, 10);
                assert_eq!(&data[..], &[0xaa, 0xbb]);
            }
            Some(VideoData::Av1Nalu {
                composition_time,
                data,
                ..
            }) => {
                assert_eq!(codec, Codec::Av1);
                assert_eq!(composition_time, 10);
                assert_eq!(&data[..], &[0xaa, 0xbb]);
            }
            other => panic!("unexpected parsed tag for {codec:?}: {other:?}"),
        }
    }
}

#[test]
fn opus_enhanced_audio_tags_round_trip() {
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 2, 0, 0, 0x80, 0xbb, 0, 0, 0, 0]);
    let unit = AccessUnit {
        nal_offsets: None,
        track_id: 1,
        codec: Codec::Opus,
        pts: Duration::ZERO,
        dts: None,
        rtp_timestamp: 0,
        is_keyframe: true,
        data: Bytes::copy_from_slice(&head),
    };
    let tag = build_audio_tag(&unit, true);
    assert_eq!(
        tag[0], 0x90,
        "enhanced audio sequence start (FourCC follows)"
    );
    assert_eq!(&tag[1..5], b"Opus");
    match parse_audio_tag(&tag) {
        Some(AudioData::OpusSequenceHeader(data)) => assert_eq!(&data[..], &head[..]),
        other => panic!("expected OpusSequenceHeader, got {other:?}"),
    }
    let frame = AccessUnit {
        data: Bytes::from_static(&[0xfc, 0x01, 0x02]),
        ..unit
    };
    let tag = build_audio_tag(&frame, false);
    assert_eq!(tag[0], 0x91, "enhanced audio coded frames");
    match parse_audio_tag(&tag) {
        Some(AudioData::OpusRaw(data)) => assert_eq!(&data[..], &[0xfc, 0x01, 0x02]),
        other => panic!("expected OpusRaw, got {other:?}"),
    }
}

#[test]
fn g711_audio_tags_parse_without_a_second_header() {
    let alaw = Bytes::from_static(&[0x7f, 0x55, 0x66]);
    match parse_audio_tag(&alaw) {
        Some(AudioData::Pcma(data)) => assert_eq!(&data[..], &[0x55, 0x66]),
        other => panic!("expected PCMA, got {other:?}"),
    }
    let ulaw = Bytes::from_static(&[0x8f, 0x77]);
    match parse_audio_tag(&ulaw) {
        Some(AudioData::Pcmu(data)) => assert_eq!(&data[..], &[0x77]),
        other => panic!("expected PCMU, got {other:?}"),
    }
}

#[test]
fn ac3_enhanced_audio_tags_round_trip() {
    for (codec, fourcc) in [
        (Codec::Ac3, b"ac-3".as_slice()),
        (Codec::Eac3, b"ec-3".as_slice()),
    ] {
        let header = unit(codec, &[0x10, 0x08, 0xc0], 0, 0, true);
        let tag = build_audio_tag(&header, true);
        assert_eq!(tag[0], 0x90, "enhanced audio sequence start");
        assert_eq!(&tag[1..5], fourcc);
        let frame_data: [u8; 8] = [0x0b, 0x77, 0x48, 0x0d, 0x0c, 0x40, 0x2f, 0x84];
        let frame = unit(codec, &frame_data, 32, 32, true);
        let tag = build_audio_tag(&frame, false);
        assert_eq!(tag[0], 0x91, "enhanced audio coded frames");
        assert_eq!(&tag[1..5], fourcc);
        // Audio coded frames carry no composition offset: the
        // syncframe follows the FourCC immediately.
        assert_eq!(&tag[5..], &frame_data[..]);
        match parse_audio_tag(&tag) {
            Some(AudioData::Ac3Raw {
                data,
                composition_time,
            }) => {
                assert_eq!(codec, Codec::Ac3);
                assert_eq!(composition_time, 0);
                assert_eq!(&data[..], &frame_data[..]);
            }
            Some(AudioData::Eac3Raw {
                data,
                composition_time,
            }) => {
                assert_eq!(codec, Codec::Eac3);
                assert_eq!(composition_time, 0);
                assert_eq!(&data[..], &frame_data[..]);
            }
            other => panic!("expected AC3/EAC3 raw frame, got {other:?}"),
        }
    }
    // Wire format as written by ffmpeg: packet type 1, FourCC, then
    // the bare syncframe (no composition offset bytes to strip).
    let wire = Bytes::from_static(&[0x91, b'a', b'c', b'-', b'3', 0x0b, 0x77, 0x48, 0x0d]);
    match parse_audio_tag(&wire) {
        Some(AudioData::Ac3Raw { data, .. }) => {
            assert_eq!(&data[..], &[0x0b, 0x77, 0x48, 0x0d]);
        }
        other => panic!("expected Ac3Raw from wire tag, got {other:?}"),
    }
}
