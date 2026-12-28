use super::*;
#[test]
fn packet_view() {
    let p = RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence: 1,
            timestamp: 2,
            ssrc: 3,
        },
        payload: Bytes::from_static(b"x"),
    };
    assert_eq!(RtpPacket::parse(p.encode()).unwrap().payload, b"x"[..]);
}
#[test]
fn single_packet_fus_emit_an_access_unit() {
    let packet = |payload: &'static [u8]| RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence: 1,
            timestamp: 2,
            ssrc: 3,
        },
        payload: Bytes::from_static(payload),
    };
    let mut h264 = Depacketizer::new(Codec::H264, 0, 90_000);
    let h264_out = h264.push(packet(&[28, 0xc5, 1, 2, 3])).unwrap();
    assert_eq!(h264_out.len(), 1);
    assert_eq!(
        h264_out[0].data,
        Bytes::from_static(&[0, 0, 0, 1, 0x05, 1, 2, 3])
    );

    let mut h265 = Depacketizer::new(Codec::H265, 0, 90_000);
    let h265_out = h265.push(packet(&[49 << 1, 1, 0xc2, 3, 4])).unwrap();
    assert_eq!(h265_out.len(), 1);
    assert_eq!(
        h265_out[0].data,
        Bytes::from_static(&[0, 0, 0, 1, 4, 1, 3, 4])
    );
}

#[test]
fn h264_fu_roundtrip() {
    let f = frame(Codec::H264, &[0x65; 300]);
    let mut p = Packetizer::new(Codec::H264, 96, 1, 80).unwrap();
    let mut d = Depacketizer::new(Codec::H264, 0, 90000);
    let packets = p.packetize(&f).unwrap();
    let mut out = None;
    for x in packets {
        out = d.push(x).unwrap().into_iter().last().or(out)
    }
    let expected: Vec<u8> = [&[0u8, 0, 0, 1][..], &[0x65u8; 300][..]].concat();
    assert_eq!(out.unwrap().data, Bytes::from(expected))
}
#[test]
fn video_access_units_preserve_multiple_nals() {
    for (codec, input) in [
        (Codec::H264, &[0, 0, 1, 0x61, 1, 0, 0, 1, 0x65, 2][..]),
        (
            Codec::H265,
            &[0, 0, 1, 2 << 1, 1, 1, 0, 0, 1, 19 << 1, 1, 2][..],
        ),
    ] {
        let f = frame(codec, input);
        let mut packetizer = Packetizer::new(codec, 96, 1, 1200).unwrap();
        let mut depacketizer = Depacketizer::new(
            codec,
            0,
            if matches!(codec, Codec::H264 | Codec::H265) {
                90000
            } else if codec == Codec::AAC {
                48000
            } else {
                8000
            },
        );
        let mut output = None;
        for packet in packetizer.packetize(&f).unwrap() {
            output = depacketizer
                .push(packet)
                .unwrap()
                .into_iter()
                .last()
                .or(output);
        }
        let output = output.unwrap();
        assert_eq!(annex_b_nals(&output.data).len(), 2);
        assert!(output.is_keyframe);
    }
}
#[test]
fn h264_stap_a_and_h265_ap() {
    let packet = |payload: &'static [u8]| RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence: 1,
            timestamp: 2,
            ssrc: 3,
        },
        payload: Bytes::from_static(payload),
    };
    let mut h264 = Depacketizer::new(Codec::H264, 0, 90000);
    let out = h264
        .push(packet(&[24, 0, 2, 0x61, 1, 0, 2, 0x65, 2]))
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(annex_b_nals(&out.data).len(), 2);
    assert!(out.is_keyframe);
    let mut h265 = Depacketizer::new(Codec::H265, 0, 90000);
    let out = h265
        .push(packet(&[
            48 << 1,
            1,
            0,
            3,
            2 << 1,
            1,
            1,
            0,
            3,
            19 << 1,
            1,
            2,
        ]))
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(annex_b_nals(&out.data).len(), 2);
    assert!(out.is_keyframe);
}
#[test]
fn audio_roundtrips() {
    for codec in [Codec::AAC, Codec::PCMA, Codec::PCMU] {
        let f = frame(codec, &[1, 2, 3, 4]);
        let mut packetizer = Packetizer::new(codec, 96, 1, 1200).unwrap();
        let mut depacketizer = Depacketizer::new(
            codec,
            0,
            if matches!(codec, Codec::H264 | Codec::H265) {
                90000
            } else if codec == Codec::AAC {
                48000
            } else {
                8000
            },
        );
        let packet = packetizer.packetize(&f).unwrap().remove(0);
        if codec == Codec::AAC {
            assert_eq!(&packet.payload[..4], &[0, 16, 0, 32]);
        }
        assert_eq!(
            depacketizer
                .push(packet)
                .unwrap()
                .into_iter()
                .next()
                .unwrap()
                .data,
            f.data
        );
    }
}
#[test]
fn jitter_timer_releases_after_a_gap_without_a_new_packet() {
    let packet = |sequence| RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence,
            timestamp: sequence as u32,
            ssrc: 1,
        },
        payload: Bytes::from_static(b"x"),
    };
    let mut jitter = JitterBuffer::new(JitterBufferConfig {
        // 50ms keeps the test stable when the test binary runs many tests in
        // parallel (a 1ms budget can expire between two pushes).
        max_delay: Duration::from_millis(50),
        ..JitterBufferConfig::default()
    });
    assert_eq!(jitter.push(packet(10)).len(), 1);
    assert!(jitter.push(packet(12)).is_empty());
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(jitter.drain_expired()[0].header.sequence, 12);
}

#[test]
fn video_access_unit_is_dropped_after_sequence_loss() {
    let packet = |sequence, timestamp, marker, payload| RtpPacket {
        header: RtpHeader {
            marker,
            payload_type: 96,
            sequence,
            timestamp,
            ssrc: 1,
        },
        payload,
    };
    let mut depacketizer = Depacketizer::new(Codec::H264, 0, 90000);
    assert!(
        depacketizer
            .push(packet(1, 10, false, Bytes::from_static(&[0x61, 1])))
            .unwrap()
            .is_empty()
    );
    assert!(
        depacketizer
            .push(packet(3, 10, true, Bytes::from_static(&[0x65, 2])))
            .unwrap()
            .is_empty()
    );
    assert!(
        !depacketizer
            .push(packet(4, 11, true, Bytes::from_static(&[0x65, 3])))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn jitter_reorders_deduplicates_and_wraps() {
    let packet = |sequence| RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence,
            timestamp: sequence as u32,
            ssrc: 1,
        },
        payload: Bytes::from_static(b"x"),
    };
    let mut jitter = JitterBuffer::new(JitterBufferConfig::default());
    assert_eq!(jitter.push(packet(10))[0].header.sequence, 10);
    assert!(jitter.push(packet(12)).is_empty());
    let ready = jitter.push(packet(11));
    assert_eq!(
        ready.iter().map(|p| p.header.sequence).collect::<Vec<_>>(),
        vec![11, 12]
    );
    assert!(jitter.push(packet(11)).is_empty());
    jitter.reset();
    assert_eq!(jitter.push(packet(u16::MAX))[0].header.sequence, u16::MAX);
    assert_eq!(jitter.push(packet(0))[0].header.sequence, 0);
}

#[test]
fn h263_rfc2190_round_trip_keeps_start_code() {
    let data = Bytes::from_static(&[0, 0, 0x80, 0x02, 0x08, 0x04, 0x11, 0x22]);
    let unit = AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H263,
        pts: std::time::Duration::ZERO,
        dts: None,
        rtp_timestamp: 90_000,
        is_keyframe: true,
        data: data.clone(),
    };
    let mut packetizer = Packetizer::new(Codec::H263, 34, 1, 1200).unwrap();
    let packets = packetizer.packetize(&unit).unwrap();
    let mut depacketizer = Depacketizer::new(Codec::H263, 0, 90_000);
    let mut output = Vec::new();
    for packet in packets {
        output.extend(depacketizer.push(packet).unwrap());
    }
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].data, data);
}

#[test]
fn av1_rtp_aggregates_obus_and_fragments_large_frames() {
    let mut data = Vec::new();
    data.extend_from_slice(&[0x0a, 0x02, 0xaa, 0xbb]);
    data.extend_from_slice(&[0x1a, 0x03, 0x01, 0x02, 0x03]);
    let tile = [0x55u8; 4000];
    data.extend_from_slice(&[0x32, 0xa0, 0x1f]);
    data.extend_from_slice(&tile);
    let unit = AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::AV1,
        pts: std::time::Duration::ZERO,
        dts: None,
        rtp_timestamp: 90_000,
        is_keyframe: true,
        data: Bytes::from(data.clone()),
    };
    let mut packetizer = Packetizer::new(Codec::AV1, 96, 1, 1200).unwrap();
    let packets = packetizer.packetize(&unit).unwrap();
    assert!(packets.len() > 2);
    assert!(packets.first().unwrap().payload[0] & 0x08 != 0);
    let mut depacketizer = Depacketizer::new(Codec::AV1, 0, 90_000);
    let mut output = Vec::new();
    for packet in packets {
        output.extend(depacketizer.push(packet).unwrap());
    }
    assert_eq!(output.len(), 1);
    assert!(output[0].is_keyframe);
    assert_eq!(output[0].data, data);
}
#[test]
fn av1_depacketizer_marks_keyframe_from_frame_type_without_sequence_header() {
    fn push_single(element_payload_first_byte: u8) -> AccessUnit {
        // One OBU element, W=0 (leb128 length), marker set, no N bit and
        // no sequence-header OBU: keyframe detection must come from the
        // frame OBU header bits alone.
        let mut payload = vec![0x00u8, 0x04, 0x32, element_payload_first_byte, 0xaa, 0xbb];
        let packet = RtpPacket {
            header: RtpHeader {
                marker: true,
                payload_type: 96,
                sequence: 1,
                timestamp: 90_000,
                ssrc: 1,
            },
            payload: Bytes::from(std::mem::take(&mut payload)),
        };
        let mut depacketizer = Depacketizer::new(Codec::AV1, 0, 90_000);
        let out = depacketizer.push(packet).unwrap();
        assert_eq!(out.len(), 1);
        out.into_iter().next().unwrap()
    }
    // show_existing=0, frame_type=KEY_FRAME(00), show_frame=1 -> 0x10.
    assert!(push_single(0x10).is_keyframe);
    // show_existing=0, frame_type=INTER_FRAME(01), show_frame=1 -> 0x50.
    assert!(!push_single(0x50).is_keyframe);
    // show_existing=1 -> never a keyframe.
    assert!(!push_single(0x80).is_keyframe);
}
#[test]
fn av1_depacketizer_continuation_packet_with_following_element() {
    // Packet 2 (agg 0xa0: Z=1, W=2) carries the tail of a fragmented
    // OBU (leb-prefixed) followed by a complete new OBU element.
    // The tail must complete the stored fragment, not absorb the
    // following element into it.
    let mut depacketizer = Depacketizer::new(Codec::AV1, 0, 90_000);
    let p1 = RtpPacket {
        header: RtpHeader {
            marker: false,
            payload_type: 96,
            sequence: 1,
            timestamp: 90_000,
            ssrc: 1,
        },
        payload: Bytes::copy_from_slice(&[
            0x60, // agg: W=2, Y=1
            0x03, 0x32, 0x10, 0xaa, // element 1 (leb length 3)
            0x32, 0x50, 0xbb, // element 2: raw fragment start
        ]),
    };
    assert!(depacketizer.push(p1).unwrap().is_empty());
    let p2 = RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            timestamp: 90_000,
            sequence: 2,
            ssrc: 1,
        },
        payload: Bytes::copy_from_slice(&[
            0xa0, // agg: Z=1, W=2
            0x02, 0xcc, 0xdd, // fragment tail (leb length 2)
            0x32, 0x51, 0xee, // following complete OBU element (rest)
        ]),
    };
    let out = depacketizer.push(p2).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].is_keyframe);
    assert_eq!(
        &out[0].data[..],
        &[
            0x32, 0x02, 0x10, 0xaa, 0x32, 0x04, 0x50, 0xbb, 0xcc, 0xdd, 0x32, 0x02, 0x51, 0xee,
        ]
    );
}
#[test]
fn av1_depacketizer_rejects_unbounded_assembly() {
    // A peer that never sends the marker bit must not grow the reassembly
    // buffer without bound (the 16 MiB cap the other codecs enforce).
    let mut depacketizer = Depacketizer::new(Codec::AV1, 0, 90_000);
    let mut sequence = 0u16;
    let mut rejected = false;
    for index in 0..300 {
        sequence = sequence.wrapping_add(1);
        // First packet opens a fragment (Y bit); the rest continue it (Z|Y).
        let aggregation = if index == 0 { 0x40 } else { 0xC0 };
        let mut payload = vec![aggregation];
        payload.extend_from_slice(&[0x55u8; 64 * 1024]);
        let packet = RtpPacket {
            header: RtpHeader {
                marker: false,
                payload_type: 96,
                sequence,
                timestamp: 90_000,
                ssrc: 1,
            },
            payload: Bytes::from(payload),
        };
        match depacketizer.push(packet) {
            Ok(_) => {}
            Err(_) => {
                rejected = true;
                break;
            }
        }
    }
    assert!(rejected, "oversize AV1 assembly must be rejected");
}

#[test]
fn unknown_nal_types_are_rejected() {
    let mut h264 = Packetizer::new(Codec::H264, 96, 1, 1200).unwrap();
    assert!(
        h264.packetize(&frame(Codec::H264, &[0, 0, 0, 1, 24, 1, 2]))
            .is_err(),
        "RTP aggregation/FU NAL types are not valid Annex-B NALs"
    );
    let mut h265 = Packetizer::new(Codec::H265, 98, 1, 1200).unwrap();
    assert!(
        h265.packetize(&frame(Codec::H265, &[0, 0, 0, 1, 48 << 1, 1]))
            .is_err(),
        "reserved H.265 NAL types must be rejected"
    );
}

#[test]
fn oversized_audio_access_units_are_rejected() {
    for codec in [Codec::OPUS, Codec::PCMA, Codec::PCMU] {
        let mut packetizer = Packetizer::new(codec, 97, 1, 1200).unwrap();
        assert!(
            packetizer.packetize(&frame(codec, &[0u8; 2000])).is_err(),
            "{codec:?} must reject an access unit that exceeds the MTU"
        );
    }
    let mut g726 = Packetizer::new(Codec::G726_32, 97, 1, 1200).unwrap();
    assert!(g726.packetize(&frame(Codec::G726_32, &[0u8; 80])).is_ok());
    assert!(
        g726.packetize(&frame(Codec::G726_32, &[0u8; 3200]))
            .is_err(),
        "G.726 must not emit a datagram larger than the MTU"
    );
}

fn raw_packet(payload: &[u8], sequence: u16, marker: bool, timestamp: u32) -> RtpPacket {
    RtpPacket {
        header: RtpHeader {
            marker,
            payload_type: 96,
            sequence,
            timestamp,
            ssrc: 3,
        },
        payload: Bytes::copy_from_slice(payload),
    }
}

#[test]
fn vp8_x_extension_does_not_leak_into_the_frame() {
    let mut d = Depacketizer::new(Codec::VP8, 0, 90_000);
    // X=1, S=1; extension I=1; 15-bit PictureID; then the keyframe payload.
    let payload = [0x90, 0x80, 0x81, 0x00, 0x00, 0xaa, 0xbb];
    let units = d.push(raw_packet(&payload, 1, true, 1000)).unwrap();
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].data, Bytes::from_static(&[0x00, 0xaa, 0xbb]));
    assert!(units[0].is_keyframe);
}

#[test]
fn vp9_layer_indices_are_skipped_and_ss_is_rejected() {
    let mut d = Depacketizer::new(Codec::VP9, 0, 90_000);
    // I=1 (2-byte PID), L=1, B=1, E=1, non-flexible F=0 (two layer octets).
    let payload = [0xAC, 0x80, 0x05, 0x00, 0x00, 0x00, 0xaa];
    let units = d.push(raw_packet(&payload, 1, true, 1000)).unwrap();
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].data, Bytes::from_static(&[0x00, 0xaa]));
    assert!(units[0].is_keyframe);

    let mut d = Depacketizer::new(Codec::VP9, 0, 90_000);
    // V=1 (scalability structure) is rejected instead of corrupting the frame.
    assert!(d.push(raw_packet(&[0x02, 0x00], 1, true, 1000)).is_err());
}

#[test]
fn h263_fragmented_rfc2190_round_trip() {
    let data: Vec<u8> = (0..64u8).collect();
    let f = frame(Codec::H263, &data);
    let mut packetizer = Packetizer::new(Codec::H263, 34, 1, 20).unwrap();
    let packets = packetizer.packetize(&f).unwrap();
    assert!(packets.len() > 2, "test must exercise continuation packets");
    let mut depacketizer = Depacketizer::new(Codec::H263, 0, 90_000);
    let mut output = Vec::new();
    for packet in packets {
        output.extend(depacketizer.push(packet).unwrap());
    }
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].data, Bytes::from(data));
}

#[test]
fn h263_rfc4629_input_still_decodes() {
    let mut d = Depacketizer::new(Codec::H263, 0, 90_000);
    // P=1: prefix two zero bytes to the picture start code.
    let first = d
        .push(raw_packet(&[0x04, 0x00, 0x80, 0x02], 1, false, 500))
        .unwrap();
    assert!(first.is_empty());
    let second = d
        .push(raw_packet(&[0x00, 0x00, 0x08, 0x04], 2, true, 500))
        .unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(
        second[0].data,
        Bytes::from_static(&[0, 0, 0x80, 0x02, 0x08, 0x04])
    );
}

#[test]
fn mp3_fragments_reassemble_and_use_rfc2250_offsets() {
    let data: Vec<u8> = (0..40u8).chain(40..80u8).collect();
    let f = frame(Codec::MP3, &data);
    let mut packetizer = Packetizer::new(Codec::MP3, 14, 1, 20).unwrap();
    let packets = packetizer.packetize(&f).unwrap();
    assert!(packets.len() > 1);
    assert_eq!(&packets[0].payload[..2], &[0, 0], "MBZ must be first");
    assert_eq!(
        &packets[1].payload[2..4],
        &[0, 4],
        "Frag_offset follows MBZ"
    );
    let mut depacketizer = Depacketizer::new(Codec::MP3, 0, 90_000);
    let mut output = Vec::new();
    for packet in packets {
        output.extend(depacketizer.push(packet).unwrap());
    }
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].data, Bytes::from(data));
}

#[test]
fn mp3_frames_without_marker_flush_on_next_frame_start() {
    // live555's MPEG audio sink leaves M=0 on its packets; frames must still
    // be delivered when the next frame's offset-0 packet arrives.
    fn pkt(seq: u16, ts: u32, data: &[u8], marker: bool) -> RtpPacket {
        let mut payload = vec![0u8, 0, 0, 0]; // MBZ + fragment offset 0
        payload.extend_from_slice(data);
        RtpPacket {
            header: RtpHeader {
                marker,
                payload_type: 14,
                sequence: seq,
                timestamp: ts,
                ssrc: 7,
            },
            payload: Bytes::from(payload),
        }
    }
    let mut depacketizer = Depacketizer::new(Codec::MP3, 0, 90_000);
    assert!(
        depacketizer
            .push(pkt(1, 0, &[0xff, 0xfb, 1], false))
            .unwrap()
            .is_empty()
    );
    let out = depacketizer
        .push(pkt(2, 1152, &[0xff, 0xfb, 2], false))
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].data, Bytes::from_static(&[0xff, 0xfb, 1]));
    assert_eq!(out[0].rtp_timestamp, 0);
    // Marker on the third packet flushes both the previous frame (via the
    // offset-0 rule) and its own frame.
    let out = depacketizer
        .push(pkt(3, 2304, &[0xff, 0xfb, 3], true))
        .unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].data, Bytes::from_static(&[0xff, 0xfb, 2]));
    assert_eq!(out[0].rtp_timestamp, 1152);
    assert_eq!(out[1].data, Bytes::from_static(&[0xff, 0xfb, 3]));
    assert_eq!(out[1].rtp_timestamp, 2304);
}

#[test]
fn aac_multi_au_packet_expands_timestamps_per_frame() {
    // One RTP packet carrying two AAC AUs (ffmpeg RTSP aggregation):
    // the second AU must be stamped one 1024-sample frame later, not
    // share the packet timestamp.
    let mut payload = vec![0u8, 32]; // AU-headers-length = 32 bits (2 AUs)
    payload.extend_from_slice(&[0x00, 0x20]); // AU1 size=4, index=0
    payload.extend_from_slice(&[0x00, 0x20]); // AU2 size=4, index=0
    payload.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let packet = RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 97,
            sequence: 1,
            timestamp: 48000,
            ssrc: 1,
        },
        payload: Bytes::from(payload),
    };
    let mut depacketizer = Depacketizer::new(Codec::AAC, 1, 48_000);
    let out = depacketizer.push(packet).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].rtp_timestamp, 48000);
    assert_eq!(out[1].rtp_timestamp, 48000 + 1024);
    assert_eq!(out[0].pts, Duration::ZERO);
    assert_eq!(out[1].pts, Duration::from_micros(1024 * 1_000_000 / 48_000));
}

#[test]
fn first_timestamp_anchors_pts_relatively_on_both_sides_of_i32max() {
    // RTP timestamps start at a random offset. The PTS must be relative to
    // the first timestamp whether it lands below or above i32::MAX;
    // mixing anchors across tracks made cross-track PTS incomparable and
    // clamped the relative track to a constant zero in segmenters.
    let packet = |sequence, timestamp| RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence,
            timestamp,
            ssrc: 1,
        },
        payload: Bytes::from_static(&[0x61, 1]),
    };
    for first_ts in [1_000_000u32, 3_000_000_000u32] {
        let mut depacketizer = Depacketizer::new(Codec::H264, 0, 90_000);
        let first = depacketizer.push(packet(1, first_ts)).unwrap();
        let second = depacketizer
            .push(packet(2, first_ts.wrapping_add(3600)))
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0].pts, Duration::ZERO, "first_ts={first_ts}");
        assert_eq!(
            second[0].pts,
            Duration::from_millis(40),
            "first_ts={first_ts}"
        );
    }
}

#[test]
fn text_cues_round_trip_fragmented() {
    let cue: Vec<u8> = (0..200u32)
        .map(|i| b'a'.wrapping_add((i % 26) as u8))
        .collect();
    let f = AccessUnit {
        nal_offsets: None,
        track_id: 2,
        codec: Codec::TEXT,
        pts: Duration::from_millis(1500),
        dts: None,
        rtp_timestamp: 1500,
        is_keyframe: true,
        data: Bytes::copy_from_slice(&cue),
    };
    let mut p = Packetizer::new(Codec::TEXT, 97, 1, 64).unwrap();
    let packets = p.packetize(&f).unwrap();
    assert!(packets.len() > 1, "cue must fragment at the small MTU");
    assert!(
        packets[..packets.len().saturating_sub(1)]
            .iter()
            .all(|x| !x.header.marker)
    );
    assert!(packets.last().expect("last").header.marker);
    let mut d = Depacketizer::new(Codec::TEXT, 2, 1000);
    let mut out = Vec::new();
    for x in packets {
        out.extend(d.push(x).unwrap());
    }
    assert_eq!(out.len(), 1);
    assert_eq!(&out[0].data[..], &cue[..]);
    assert_eq!(out[0].rtp_timestamp, 1500);
    assert_eq!(out[0].codec, Codec::TEXT);
}
#[test]
fn text_depacketizer_strips_rfc4103_header_and_skips_idle() {
    let packet = |seq: u16, ts: u32, marker: bool, payload: &'static [u8]| RtpPacket {
        header: RtpHeader {
            marker,
            payload_type: 97,
            sequence: seq,
            timestamp: ts,
            ssrc: 3,
        },
        payload: Bytes::from_static(payload),
    };
    let mut d = Depacketizer::new(Codec::TEXT, 0, 1000);
    // RFC 4103 primary-block header octet 0x01 precedes the cue text.
    let out = d.push(packet(0, 2000, true, &[0x01, b'H', b'i'])).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(&out[0].data[..], b"Hi");
    // Empty unmarked packet: idle keepalive, no cue.
    let out = d.push(packet(1, 3000, false, &[])).unwrap();
    assert!(out.is_empty());
    // Empty marked packet: cue clear.
    let out = d.push(packet(2, 4000, true, &[])).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].data.is_empty());
    assert_eq!(out[0].rtp_timestamp, 4000);
}
