use super::*;
#[test]
fn static_g711_and_control_resolution() {
    let parsed = parse(b"v=0\r\ns=g711\r\nm=audio 0 RTP/AVP 8\r\na=control:audio\r\n").unwrap();
    assert_eq!(parsed.tracks[0].codec, Codec::PCMA);
    assert_eq!(parsed.tracks[0].clock_rate, 8_000);
    assert_eq!(
        control_uri("rtsp://camera/live", "audio").unwrap(),
        "rtsp://camera/live/audio"
    );
    assert_eq!(
        control_uri("rtsp://camera/live/", "rtsp://other/track").unwrap(),
        "rtsp://other/track"
    );
}

#[test]
fn session_wildcard_control_does_not_prefix_media_control() {
    // live555-style SDP: session `a=control:*` means the aggregate URL, so a
    // relative media control stays bare and resolves against the request URI
    // (`*/track1` would 404 on SETUP).
    let sdp = b"v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=title\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n";
    let parsed = parse(sdp).unwrap();
    assert_eq!(parsed.tracks[0].control.as_ref(), "track1");
    assert_eq!(
        control_uri(
            "rtsp://127.0.0.1:8554/vid_h264.264",
            &parsed.tracks[0].control
        )
        .unwrap(),
        "rtsp://127.0.0.1:8554/vid_h264.264/track1"
    );
    // A named relative session control still prefixes media controls.
    let sdp = b"v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=title\r\na=control:movie\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:track1\r\n";
    let parsed = parse(sdp).unwrap();
    assert_eq!(parsed.tracks[0].control.as_ref(), "movie/track1");
}

#[test]
fn sdp_fills_extradata_from_fmtp() {
    use base64::Engine as _;
    let sps: &[u8] = &[0x67, 0x42, 0x00, 0x1e, 0xda, 0x02, 0x80, 0xf6, 0xe0];
    let pps: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
    let expected = rtflow_media::bitstream::build_avc_config_record(sps, pps).unwrap();
    let sdp = format!(
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=t\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 packetization-mode=1;sprop-parameter-sets={},{} \r\nm=audio 0 RTP/AVP 97\r\na=rtpmap:97 MPEG4-GENERIC/48000/2\r\na=fmtp:97 config=1190\r\n",
        base64::engine::general_purpose::STANDARD.encode(sps),
        base64::engine::general_purpose::STANDARD.encode(pps),
    );
    let parsed = parse(sdp.as_bytes()).unwrap();
    assert_eq!(parsed.tracks[0].extradata, expected);
    assert_eq!(
        parsed.tracks[1].extradata,
        bytes::Bytes::from_static(&[0x11, 0x90])
    );
}

#[test]
fn vp8_vp9_rtpmap_parse() {
    let sdp =
        b"v=0\r\ns=vp\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 VP8/90000\r\na=control:trackID=0\r\n";
    assert_eq!(parse(sdp).unwrap().tracks[0].codec, Codec::VP8);
    let sdp =
        b"v=0\r\ns=vp\r\nm=video 0 RTP/AVP 97\r\na=rtpmap:97 VP9/90000\r\na=control:trackID=0\r\n";
    assert_eq!(parse(sdp).unwrap().tracks[0].codec, Codec::VP9);
}

#[test]
fn track_limit_is_enforced() {
    let mut sdp = String::from("v=0\r\ns=many\r\n");
    for i in 0..3 {
        sdp.push_str(&format!(
            "m=video 0 RTP/AVP {}\r\na=rtpmap:{} H264/90000\r\na=control:trackID={}\r\n",
            96 + i,
            96 + i,
            i
        ));
    }
    assert!(parse_with_limits(sdp.as_bytes(), SdpLimits { max_tracks: 2 }).is_err());
    assert_eq!(
        parse_with_limits(sdp.as_bytes(), SdpLimits { max_tracks: 3 })
            .unwrap()
            .tracks
            .len(),
        3
    );
}

#[test]
fn sdp_attributes_and_ipv6_encoding() {
    let input = b"v=0\r\ns=attrs\r\nm=video 0 RTP/AVP 96 97\r\na=rtpmap:97 H265/90000\r\na=framerate:25\r\na=control:trackID=0\r\n";
    let parsed = parse(input).unwrap();
    assert_eq!(parsed.tracks[0].codec, Codec::H265);
    assert_eq!(parsed.tracks[0].payload_type, 97);
    assert_eq!(parsed.tracks[0].frame_rate, Some((25, 1)));
    let encoded = encode_to(&parsed, Some("::1".parse().unwrap()));
    assert!(encoded.contains("c=IN IP6 ::"));
    assert!(encoded.contains("a=framerate:25"));
}

#[test]
fn savp_profile_and_ptime_are_tolerated() {
    let input = b"v=0\r\ns=secure\r\nm=video 0 RTP/SAVP 96\r\na=rtpmap:96 H264/90000\r\na=ptime:20\r\na=control:trackID=0\r\n";
    let parsed = parse(input).unwrap();
    assert_eq!(parsed.tracks[0].codec, Codec::H264);
}

#[test]
fn direction_ptime_rtcp_and_bandwidth_round_trip() {
    let input = b"v=0\r\ns=attrs\r\nm=audio 0 RTP/AVP 96\r\na=rtpmap:96 PCMA/8000/1\r\nb=AS:128\r\na=sendonly\r\na=ptime:20\r\na=rtcp:5005 IN IP4 192.0.2.9\r\na=control:trackID=0\r\n";
    let parsed = parse(input).unwrap();
    let track = &parsed.tracks[0];
    assert_eq!(track.direction, Some(SdpDirection::SendOnly));
    assert_eq!(track.ptime, Some(20));
    assert_eq!(
        track.rtcp,
        Some(RtcpAddress {
            port: 5005,
            address: Some("192.0.2.9".parse().unwrap())
        })
    );
    assert_eq!(track.bandwidth_as, Some(128));
    let encoded = encode(&parsed);
    assert!(encoded.contains("b=AS:128"), "{encoded}");
    assert!(encoded.contains("a=sendonly"), "{encoded}");
    assert!(encoded.contains("a=ptime:20"), "{encoded}");
    assert!(
        encoded.contains("a=rtcp:5005 IN IP4 192.0.2.9"),
        "{encoded}"
    );
    let reparsed = parse(encoded.as_bytes()).unwrap();
    assert_eq!(reparsed.tracks[0].direction, Some(SdpDirection::SendOnly));
}

#[test]
fn mp3_and_g726_names_round_trip() {
    for (codec, name) in [
        (Codec::MP3, "MPA"),
        (Codec::G726_16, "G726-16"),
        (Codec::G726_24, "G726-24"),
        (Codec::G726_32, "G726-32"),
        (Codec::G726_40, "G726-40"),
    ] {
        let track = TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Audio,
            codec,
            clock_rate: if codec == Codec::MP3 { 90_000 } else { 8_000 },
            channels: Some(1),
            payload_type: 96,
            fmtp: None,
            control: Arc::from("trackID=0"),
            width: None,
            height: None,
            frame_rate: None,
            crypto: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        };
        let description = MediaDescription {
            session_name: Arc::from("audio"),
            tracks: vec![track],
            connection: None,
        };
        let encoded = encode(&description);
        assert!(encoded.contains(name), "{encoded}");
        let parsed = parse(encoded.as_bytes()).unwrap();
        assert_eq!(parsed.tracks[0].codec, codec);
    }
}

#[test]
fn legacy_and_av1_video_names_round_trip() {
    for (codec, name) in [
        (Codec::AV1, "AV1"),
        (Codec::JPEG, "JPEG"),
        (Codec::H263, "H263"),
        (Codec::MPEG4, "MP4V-ES"),
    ] {
        let track = TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Video,
            codec,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: None,
            control: Arc::from("trackID=0"),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            crypto: None,
            rtx: None,
        };
        let description = MediaDescription {
            session_name: Arc::from("video"),
            tracks: vec![track],
            connection: None,
        };
        let encoded = encode(&description);
        assert!(encoded.contains(name), "{encoded}");
        assert_eq!(parse(encoded.as_bytes()).unwrap().tracks[0].codec, codec);
    }
}

#[test]
fn two_track_round_trip() {
    let input=b"v=0\r\ns=av\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:trackID=0\r\nm=audio 0 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000/1\r\na=control:trackID=1\r\n";
    let parsed = parse(input).unwrap();
    assert_eq!(parsed.tracks.len(), 2);
    assert_eq!(parse(encode(&parsed).as_bytes()).unwrap().tracks.len(), 2);
}

#[test]
fn parse_ffmpeg_av1_announce() {
    let text = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=No Name\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\na=tool:libavformat 63.20.101\r\nm=video 0 RTP/AVP 96\r\na=framerate:10\r\na=rtpmap:96 AV1/90000\r\na=fmtp:96 profile=0;level-idx=0;tier=0\r\na=control:streamid=0\r\n";
    let description = parse(text.as_bytes()).expect("parse AV1 ANNOUNCE");
    assert_eq!(description.tracks.len(), 1);
    assert_eq!(description.tracks[0].codec, Codec::AV1);
    assert_eq!(description.tracks[0].clock_rate, 90_000);
    assert_eq!(description.tracks[0].payload_type, 96);
    assert_eq!(
        description.tracks[0].fmtp.as_deref(),
        Some("profile=0;level-idx=0;tier=0")
    );
}

#[cfg(feature = "srtp")]
#[test]
fn crypto_track_is_advertised_as_savp() {
    let track = TrackDescription {
        simulcast_id: None,
        extradata: Default::default(),
        id: 0,
        kind: MediaKind::Video,
        codec: Codec::H264,
        clock_rate: 90_000,
        channels: None,
        payload_type: 96,
        fmtp: None,
        control: Arc::from("trackID=0"),
        width: None,
        height: None,
        frame_rate: None,
        direction: None,
        ptime: None,
        rtcp: None,
        bandwidth_as: None,
        crypto: Some(rtflow_media::crypto::SdpCrypto {
            tag: 1,
            crypto_suite: "AES_128_CM_HMAC_SHA1_80".into(),
            key_params: "inline:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
            session_params: None,
        }),
        rtx: None,
    };
    let description = MediaDescription {
        session_name: Arc::from("srtp"),
        tracks: vec![track],
        connection: None,
    };
    let encoded = encode(&description);
    assert!(
        encoded.contains("m=video 0 RTP/SAVP 96"),
        "SRTP track must be advertised as SAVP: {encoded}"
    );
    let parsed = parse(encoded.as_bytes()).unwrap();
    assert!(parsed.tracks[0].crypto.is_some());
}

#[test]
fn rtx_is_advertised_and_ignored_by_media_selection() {
    use rtflow_media::MediaDescription;
    let description = MediaDescription::new(
        "rtx",
        vec![rtflow_media::TrackDescription::h264_video(
            0,
            &[],
            &[],
            640,
            360,
            30,
        )],
    );
    let encoded = encode_with_rtx(&description, None, false, true);
    let rtx = rtflow_media::rtx_configs(&description)
        .get(&0)
        .copied()
        .unwrap();
    assert!(encoded.contains(&format!("96 {}", rtx.payload_type)));
    assert!(encoded.contains(&format!("a=rtpmap:{} rtx/90000", rtx.payload_type)));
    assert!(encoded.contains(&format!("a=fmtp:{} apt=96", rtx.payload_type)));
    let parsed = parse(encoded.as_bytes()).unwrap();
    assert_eq!(parsed.tracks.len(), 1);
    assert_eq!(parsed.tracks[0].payload_type, 96);
    let parsed_rtx = parsed.tracks[0].rtx.expect("RTX mapping");
    assert_eq!(parsed_rtx.payload_type, rtx.payload_type);
    assert_eq!(parsed_rtx.apt, 96);
}

#[cfg(feature = "srtp")]
#[test]
fn rtx_is_used_on_srtp_tracks() {
    let sdp = "v=0\r\ns=srtp\r\nm=video 0 RTP/SAVP 96 97\r\n\
a=rtpmap:96 H264/90000\r\n\
a=rtpmap:97 rtx/90000\r\n\
a=fmtp:97 apt=96\r\n\
a=crypto:1 AES_128_CM_HMAC_SHA1_80 inline:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\r\n\
a=control:trackID=0\r\n";
    let parsed = parse(sdp.as_bytes()).unwrap();
    assert!(parsed.tracks[0].crypto.is_some());
    let rtx = parsed.tracks[0].rtx.expect("RTX mapping");
    assert_eq!(rtx.payload_type, 97);
    assert_eq!(rtx.apt, 96);
}
#[test]
fn extras_parse_rtcp_mux_ssrc_setup_and_source_filter() {
    let sdp = b"v=0\r\n\
s=cam\r\n\
a=rtcp-mux\r\n\
a=source-filter:incl IN IP4 232.1.1.1 198.51.100.7\r\n\
m=video 0 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=control:trackID=0\r\n\
a=ssrc:305419896 cname:rtflow@camera\r\n\
a=ssrc:305419896 msid:stream track\r\n\
a=setup:passive\r\n";
    let (description, extras) = parse_with_extras(sdp, SdpLimits::default()).unwrap();
    assert_eq!(description.tracks.len(), 1);
    assert!(extras.session_rtcp_mux);
    assert!(extras.rtcp_mux_for(0));
    assert_eq!(extras.ssrc_for(0), Some(305_419_896));
    assert_eq!(extras.setup_roles.get(&0), Some(&SetupRole::Passive));
    let filter = extras.source_filters.first().expect("source filter");
    assert!(filter.include);
    assert_eq!(filter.destination.to_string(), "232.1.1.1");
    assert_eq!(filter.sources.len(), 1);
    assert_eq!(filter.sources[0].to_string(), "198.51.100.7");

    // The legacy entry point keeps returning only the description.
    assert_eq!(parse(sdp).unwrap().tracks.len(), 1);
}

#[test]
fn malformed_extras_are_skipped_not_fatal() {
    let sdp = b"v=0\r\ns=cam\r\nm=video 0 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=ssrc:not-a-number cname:x\r\n\
a=setup:weird\r\n\
a=source-filter:sideways IN IP4 not-an-ip 1.2.3.4\r\n";
    let (description, extras) = parse_with_extras(sdp, SdpLimits::default()).unwrap();
    assert_eq!(description.tracks.len(), 1);
    assert!(extras.ssrc_attributes.is_empty());
    assert!(extras.setup_roles.is_empty());
    assert!(extras.source_filters.is_empty());
}

#[test]
fn x_dimensions_are_parsed_and_encoded_next_to_framesize() {
    // H.264 has no `a=framesize` in RFC 2326; Hikvision (and the C
    // implementation) advertise the resolution with `a=x-dimensions`.
    let input = b"v=0\r\ns=dims\r\nm=video 0 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=x-dimensions:1920,1080\r\n\
a=control:trackID=0\r\n";
    let parsed = parse(input).unwrap();
    assert_eq!(
        (parsed.tracks[0].width, parsed.tracks[0].height),
        (Some(1920), Some(1080))
    );
    let encoded = encode(&parsed);
    assert!(encoded.contains("a=x-dimensions:1920,1080"), "{encoded}");
    assert!(
        !encoded.contains("a=framesize"),
        "H.264 keeps only x-dimensions: {encoded}"
    );

    // JPEG keeps `a=framesize` (the RFC 2326 spelling for it) and now also
    // carries x-dimensions, so both audiences are served.
    let mut jpeg = parsed.tracks[0].clone();
    jpeg.codec = Codec::JPEG;
    jpeg.payload_type = 26;
    let description = MediaDescription {
        session_name: Arc::from("jpeg"),
        tracks: vec![jpeg],
        connection: None,
    };
    let encoded = encode(&description);
    assert!(encoded.contains("a=framesize:26 1920-1080"), "{encoded}");
    assert!(encoded.contains("a=x-dimensions:1920,1080"), "{encoded}");
    let reparsed = parse(encoded.as_bytes()).unwrap();
    assert_eq!(
        (reparsed.tracks[0].width, reparsed.tracks[0].height),
        (Some(1920), Some(1080))
    );
}

/// RFC 5576: the SDP names the SSRC the server will send, so a receiver can
/// bind the stream before SETUP. Encoding and parsing must round-trip the
/// attribute for every media section (video *and* audio).
#[test]
fn ssrc_attributes_are_encoded_per_track_and_round_trip() {
    use rtflow_media::{MediaDescription, MediaKind, TrackDescription};
    let description = MediaDescription::new(
        "ssrc",
        vec![
            TrackDescription::h264_video(0, &[], &[], 640, 360, 30),
            TrackDescription {
                simulcast_id: None,
                extradata: Default::default(),
                id: 1,
                kind: MediaKind::Audio,
                codec: Codec::PCMA,
                clock_rate: 8_000,
                channels: Some(1),
                payload_type: 8,
                fmtp: None,
                control: Arc::from("trackID=1"),
                width: None,
                height: None,
                frame_rate: None,
                crypto: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
            },
        ],
    );
    let mut ssrc = HashMap::new();
    ssrc.insert(
        0,
        vec![SsrcAttribute {
            ssrc: 0x6869_2d01,
            name: "cname".into(),
            value: Some("rtflow@cam-68692d01".into()),
        }],
    );
    ssrc.insert(
        1,
        vec![SsrcAttribute {
            ssrc: 0x6869_2d02,
            name: "cname".into(),
            value: Some("rtflow@cam-68692d02".into()),
        }],
    );
    let encoded = encode_with_ssrc(&description, None, true, false, &ssrc);
    for (ssrc, cname) in [
        (0x6869_2d01u32, "rtflow@cam-68692d01"),
        (0x6869_2d02u32, "rtflow@cam-68692d02"),
    ] {
        let line = format!("a=ssrc:{ssrc} cname:{cname}\r\n");
        assert!(encoded.contains(&line), "missing {line}: {encoded}");
    }
    // One per media section, not two on the first one.
    assert_eq!(encoded.matches("a=ssrc:").count(), 2, "{encoded}");
    let (parsed, extras) = parse_with_extras(encoded.as_bytes(), SdpLimits::default()).unwrap();
    assert_eq!(extras.ssrc_for(0), Some(0x6869_2d01));
    assert_eq!(extras.ssrc_for(1), Some(0x6869_2d02));
    let cname = extras
        .ssrc_attributes
        .get(&0)
        .and_then(|attributes| attributes.first())
        .and_then(|attribute| attribute.value.clone());
    assert_eq!(cname.as_deref(), Some("rtflow@cam-68692d01"));
    assert_eq!(parsed.tracks.len(), 2);
}

#[test]
fn subtitle_text_track_round_trip() {
    let track = TrackDescription {
        simulcast_id: None,
        extradata: Default::default(),
        id: 2,
        kind: MediaKind::Subtitle,
        codec: Codec::TEXT,
        clock_rate: 1_000,
        channels: None,
        payload_type: 97,
        fmtp: None,
        control: Arc::from("trackID=2"),
        width: None,
        height: None,
        frame_rate: None,
        crypto: None,
        direction: None,
        ptime: None,
        rtcp: None,
        bandwidth_as: None,
        rtx: None,
    };
    let description = MediaDescription {
        session_name: Arc::from("subs"),
        tracks: vec![track],
        connection: None,
    };
    let encoded = encode(&description);
    assert!(encoded.contains("m=text"), "{encoded}");
    assert!(encoded.contains("T140/1000"), "{encoded}");
    let parsed = parse(encoded.as_bytes()).unwrap();
    assert_eq!(parsed.tracks.len(), 1);
    assert_eq!(parsed.tracks[0].kind, MediaKind::Subtitle);
    assert_eq!(parsed.tracks[0].codec, Codec::TEXT);
    assert_eq!(parsed.tracks[0].clock_rate, 1_000);
}
