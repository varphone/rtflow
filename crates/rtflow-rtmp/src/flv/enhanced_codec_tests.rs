use super::*;

#[test]
fn parses_enhanced_vp9_and_av1_tags() {
    let mut vp9 = vec![0x90]; // keyframe + sequence start
    vp9.extend_from_slice(b"vp09");
    vp9.extend_from_slice(&[1, 2, 3]);
    assert!(matches!(
        parse_video_tag(&Bytes::from(vp9)),
        Some(VideoData::Vp9SequenceHeader(_))
    ));

    let mut av1 = vec![0x91]; // keyframe + coded frames
    av1.extend_from_slice(b"av01");
    av1.extend_from_slice(&[0, 0, 0]);
    av1.extend_from_slice(&[0x0a, 0x0b]);
    match parse_video_tag(&Bytes::from(av1)) {
        Some(VideoData::Av1Nalu {
            data, is_keyframe, ..
        }) => {
            assert!(is_keyframe);
            assert_eq!(&data[..], &[0x0a, 0x0b]);
        }
        other => panic!("expected AV1 NAL, got {other:?}"),
    }
}

#[test]
fn cached_video_payload_is_shared_between_players() {
    use std::sync::Arc;
    // Two players of one mount must not each convert the same frame: the
    // second lookup returns the very same allocation.
    let cache = rtflow_mount::derived::DerivedPayloadCache::new(2);
    let unit = Arc::new(AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: std::time::Duration::ZERO,
        dts: None,
        rtp_timestamp: 1,
        is_keyframe: true,
        data: Bytes::from_static(&[0, 0, 0, 1, 0x65, 1, 2, 3]),
    });
    let first = video_payload_cached(&unit, &cache).expect("AVCC payload");
    let second = video_payload_cached(&unit, &cache).expect("AVCC payload");
    assert!(
        Arc::ptr_eq(&first, &second),
        "the second player must reuse the first conversion"
    );
    assert_eq!(&first[..4], &[0, 0, 0, 4], "length-prefixed NAL");
    assert_eq!(
        build_video_tag_cached(&unit, false, &cache),
        build_video_tag(&unit, false),
        "the cached path must produce the same tag"
    );
}

#[test]
fn cached_video_tags_are_shared_between_players() {
    use std::sync::Arc;
    let payload_cache = rtflow_mount::derived::DerivedPayloadCache::new(2);
    let tag_cache = rtflow_mount::derived::DerivedPayloadCache::new(2);
    let unit = Arc::new(AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: std::time::Duration::ZERO,
        dts: None,
        rtp_timestamp: 1,
        is_keyframe: true,
        data: Bytes::from_static(&[0, 0, 0, 1, 0x65, 1, 2, 3]),
    });
    let first = build_video_tag_shared(&unit, false, &payload_cache, &tag_cache);
    let second = build_video_tag_shared(&unit, false, &payload_cache, &tag_cache);
    assert_eq!(first, build_video_tag(&unit, false));
    assert_eq!(
        first.as_ptr(),
        second.as_ptr(),
        "tag allocation must be shared"
    );
    assert_eq!(tag_cache.len(), 1);
}
