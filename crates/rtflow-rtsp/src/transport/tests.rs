use super::*;
#[test]
fn rtcp_mux_single_port_and_channel() {
    let udp = TransportSpec::parse("RTP/AVP;unicast;client_port=5000;rtcp-mux").unwrap();
    match udp {
        TransportSpec::Udp {
            client_rtp,
            client_rtcp,
            rtcp_mux,
            ..
        } => {
            assert_eq!((client_rtp, client_rtcp), (5000, 5000));
            assert!(rtcp_mux);
            assert!(udp.render().contains("client_port=5000;rtcp-mux"));
        }
        other => panic!("unexpected {other:?}"),
    }
    let tcp = TransportSpec::parse("RTP/AVP/TCP;unicast;interleaved=4;rtcp-mux").unwrap();
    match tcp {
        TransportSpec::TcpInterleaved {
            rtp_channel,
            rtcp_channel,
            rtcp_mux,
            ..
        } => {
            assert_eq!((rtp_channel, rtcp_channel), (4, 4));
            assert!(rtcp_mux);
            assert!(tcp.render().contains("interleaved=4;rtcp-mux"));
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(
        TransportSpec::parse("RTP/AVP;unicast;client_port=5000").is_err(),
        "single UDP port requires rtcp-mux"
    );
}

#[test]
fn destination_source_and_mode_round_trip() {
    let udp = TransportSpec::parse(
        "RTP/AVP;unicast;client_port=5000-5001;destination=239.1.1.1;source=192.0.2.7;mode=record",
    )
    .unwrap();
    let rendered = udp.render();
    assert!(rendered.contains("destination=239.1.1.1"), "{rendered}");
    assert!(rendered.contains("source=192.0.2.7"), "{rendered}");
    assert!(rendered.contains("mode=record"), "{rendered}");
    match udp {
        TransportSpec::Udp { mode, source, .. } => {
            assert_eq!(mode, Some(TransportMode::Record));
            assert_eq!(source, Some("192.0.2.7".parse().unwrap()));
        }
        other => panic!("unexpected {other:?}"),
    }
    let tcp = TransportSpec::parse("RTP/AVP/TCP;unicast;interleaved=0-1;mode=play").unwrap();
    assert!(tcp.render().contains("mode=play"));
    let multicast = TransportSpec::parse(
        "RTP/AVP;multicast;destination=239.1.1.1;port=5004;ttl=8;source=192.0.2.7;mode=play",
    )
    .unwrap();
    let rendered = multicast.render();
    assert!(rendered.contains("source=192.0.2.7"), "{rendered}");
    assert!(rendered.contains("mode=play"), "{rendered}");
}

#[test]
fn savp_profiles_set_secure_flag() {
    let udp = TransportSpec::parse("RTP/SAVP;unicast;client_port=5000-5001").unwrap();
    match udp {
        TransportSpec::Udp { secure, .. } => assert!(secure),
        other => panic!("unexpected {other:?}"),
    }
    let tcp = TransportSpec::parse("RTP/SAVP/TCP;unicast;interleaved=0-1").unwrap();
    match tcp {
        TransportSpec::TcpInterleaved { secure, .. } => assert!(secure),
        other => panic!("unexpected {other:?}"),
    }
    assert!(udp.render().starts_with("RTP/SAVP;"));
}

#[test]
fn udp_roundtrip() {
    let t = TransportSpec::parse("RTP/AVP;unicast;client_port=1000-1001").unwrap();
    assert_eq!(t.render(), "RTP/AVP;unicast;client_port=1000-1001");
    assert_eq!(
        TransportSpec::parse("RTP/AVP/UDP;unicast;client_port=1000-1001").unwrap(),
        t
    );
}
#[test]
fn parses_transport_alternatives_in_client_order() {
    let alternatives = TransportSpec::parse_all(
        "RTP/AVP;unicast;client_port=5000-5001, RTP/AVP/TCP;unicast;interleaved=0-1",
    )
    .unwrap();
    assert!(matches!(alternatives[0], TransportSpec::Udp { .. }));
    assert!(matches!(
        alternatives[1],
        TransportSpec::TcpInterleaved { .. }
    ));
    assert!(
        TransportSpec::parse(
            "RTP/AVP;unicast;client_port=5000-5001, RTP/AVP/TCP;unicast;interleaved=0-1"
        )
        .is_err()
    );
}

#[test]
fn rejects_invalid_interleaved_bounds() {
    assert!(TransportSpec::parse("RTP/AVP/TCP;interleaved=256-257").is_err());
    assert!(
        InterleavedFrame {
            channel: 0,
            payload: Bytes::from(vec![0; u16::MAX as usize + 1]),
        }
        .try_encode()
        .is_err()
    );
}
#[test]
fn interleaved_roundtrip() {
    let mut b = BytesMut::from(&b"$\x00\x00\x01x"[..]);
    assert_eq!(
        InterleavedFrame::parse(&mut b, 10)
            .unwrap()
            .unwrap()
            .payload,
        b"x"[..]
    )
}

#[test]
fn quoted_mode_is_accepted() {
    let udp = TransportSpec::parse("RTP/AVP;unicast;client_port=5000-5001;mode=\"play\"").unwrap();
    assert!(matches!(
        udp,
        TransportSpec::Udp {
            mode: Some(TransportMode::Play),
            ..
        }
    ));
    let tcp = TransportSpec::parse("RTP/AVP/TCP;unicast;interleaved=0-1;mode=\"record\"").unwrap();
    assert!(matches!(
        tcp,
        TransportSpec::TcpInterleaved {
            mode: Some(TransportMode::Record),
            ..
        }
    ));
}

#[test]
fn setup_response_echoes_ssrc_and_quoted_mode() {
    let udp = TransportSpec::parse("RTP/AVP;unicast;client_port=5000-5001").unwrap();
    let rendered = udp.render_setup_response(Some(0x1a2b_3c4d), Some(TransportMode::Play));
    assert_eq!(
        rendered,
        "RTP/AVP;unicast;client_port=5000-5001;ssrc=1a2b3c4d;mode=\"play\""
    );
    // A response must still parse: proxies relay it downstream unchanged.
    assert!(matches!(
        TransportSpec::parse(&rendered).unwrap(),
        TransportSpec::Udp {
            client_rtp: 5000,
            ..
        }
    ));

    // A `mode` already present in the request is replaced, never duplicated.
    let tcp = TransportSpec::parse("RTP/AVP/TCP;unicast;interleaved=0-1;mode=play").unwrap();
    assert_eq!(
        tcp.render_setup_response(Some(7), Some(TransportMode::Play)),
        "RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=00000007;mode=\"play\""
    );
    // Without an SSRC (multicast, where the group is the identity) the
    // header still carries the granted mode.
    assert_eq!(
        tcp.render_setup_response(None, Some(TransportMode::Play)),
        "RTP/AVP/TCP;unicast;interleaved=0-1;mode=\"play\""
    );
}
#[test]
fn equal_client_ports_are_rtcp_mux() {
    // live555/VLC spell RTCP-mux by repeating the port.
    let udp = TransportSpec::parse("RTP/AVP;unicast;client_port=51713-51713").unwrap();
    match udp {
        TransportSpec::Udp {
            client_rtp,
            client_rtcp,
            rtcp_mux,
            ..
        } => {
            assert_eq!(client_rtp, 51713);
            assert_eq!(client_rtcp, 51713);
            assert!(rtcp_mux, "equal ports must imply RTCP-mux");
        }
        other => panic!("expected UDP transport, got {other:?}"),
    }
}

#[test]
fn equal_interleaved_channels_are_rtcp_mux() {
    let tcp = TransportSpec::parse("RTP/AVP/TCP;unicast;interleaved=0-0").unwrap();
    match tcp {
        TransportSpec::TcpInterleaved {
            rtp_channel,
            rtcp_channel,
            rtcp_mux,
            ..
        } => {
            assert_eq!(rtp_channel, 0);
            assert_eq!(rtcp_channel, 0);
            assert!(rtcp_mux);
        }
        other => panic!("expected interleaved transport, got {other:?}"),
    }
}

#[tokio::test]
async fn bind_mux_shares_one_socket() {
    let pair = UdpPair::bind_mux(
        std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        None,
        4 * 1024 * 1024,
    )
    .await
    .unwrap();
    assert!(
        Arc::ptr_eq(&pair.rtp, &pair.rtcp),
        "rtcp-mux must share the RTP socket"
    );
    assert_eq!(
        pair.rtp.local_addr().unwrap().port(),
        pair.rtcp.local_addr().unwrap().port()
    );
}
