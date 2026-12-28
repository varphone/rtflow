//! RTSP conformance matrix: Range units, Accept negotiation, Transport
//! parameter validation, session timeout and RTP-Info completeness.
//!
//! These drive the wire format directly (no client crate) so a deviation is
//! reported as a protocol expectation, not as a client workaround.
#![cfg(feature = "rtsp-server")]

use bytes::BytesMut;
use rtflow::{
    Codec, MountConfig, MountOptions, RtspServer, ServerConfig,
    rtsp::{self as wire_rtsp, Message, Response, range::TimelineMode, sdp},
};
use rtflow_testkit::description;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

async fn read_response(stream: &mut TcpStream, input: &mut BytesMut) -> Response {
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(Message::Response(response)) =
            wire_rtsp::parse(input, 16 * 1024, 64 * 1024).unwrap()
        {
            return response;
        }
        let size = stream.read(&mut buffer).await.unwrap();
        assert!(size > 0, "connection closed before a response arrived");
        input.extend_from_slice(&buffer[..size]);
    }
}

async fn request(stream: &mut TcpStream, wire: &str) -> Response {
    stream.write_all(wire.as_bytes()).await.unwrap();
    read_response(stream, &mut BytesMut::new()).await
}

async fn server_with(codecs: &[Codec]) -> RtspServer {
    server_and_mount(codecs, MountOptions::default()).await.0
}

async fn server_and_mount(
    codecs: &[Codec],
    options: MountOptions,
) -> (RtspServer, rtflow::mount::MountHandle) {
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let mount = server
        .register_mount_with(
            Arc::from("/conf"),
            MountConfig::Local {
                description: description("conf", codecs),
            },
            options,
        )
        .await
        .unwrap();
    (server, mount)
}

async fn server_with_options(codecs: &[Codec], options: MountOptions) -> RtspServer {
    server_and_mount(codecs, options).await.0
}

async fn describe(stream: &mut TcpStream, server: &RtspServer) -> (Response, Vec<String>) {
    let base = format!("rtsp://{}/conf", server.local_addr());
    let response = request(
        stream,
        &format!("DESCRIBE {base} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"),
    )
    .await;
    let tracks = if response.status == 200 {
        let description = sdp::parse(&response.body).unwrap();
        description
            .tracks
            .iter()
            .filter_map(|track| sdp::control_uri(&base, &track.control).ok())
            .collect()
    } else {
        Vec::new()
    };
    (response, tracks)
}

fn session_of(response: &Response) -> String {
    response
        .headers
        .get("session")
        .expect("session header")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn play(stream: &mut TcpStream, base: &str, session: &str, range: &str) -> Response {
    request(
        stream,
        &format!("PLAY {base} RTSP/1.0\r\nCSeq: 4\r\nSession: {session}\r\nRange: {range}\r\n\r\n"),
    )
    .await
}

/// PLAY that returns None when the server closed the connection (an allowed
/// idle-timeout outcome).
async fn play_optional(
    stream: &mut TcpStream,
    base: &str,
    session: &str,
    range: &str,
) -> Option<Response> {
    let wire =
        format!("PLAY {base} RTSP/1.0\r\nCSeq: 4\r\nSession: {session}\r\nRange: {range}\r\n\r\n");
    if stream.write_all(wire.as_bytes()).await.is_err() {
        return None;
    }
    let mut input = BytesMut::new();
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(Message::Response(response)) =
            wire_rtsp::parse(&mut input, 16 * 1024, 64 * 1024).ok()?
        {
            return Some(response);
        }
        let size = stream.read(&mut buffer).await.ok()?;
        if size == 0 {
            return None;
        }
        input.extend_from_slice(&buffer[..size]);
    }
}

#[tokio::test]
async fn responses_carry_date_and_server_headers() {
    let server = server_with(&[Codec::H264]).await;
    let base = format!("rtsp://{}/conf", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let response = request(
        &mut stream,
        &format!("OPTIONS {base} RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
    )
    .await;
    assert_eq!(response.status, 200);
    let date = response.headers.get("date").expect("Date header");
    assert!(date.ends_with(" GMT"), "RFC 1123 date, got {date}");
    assert!(response.headers.contains_key("server"), "Server header");
}
#[tokio::test]
async fn unsupported_rtsp_version_gets_505() {
    let server = server_with(&[Codec::H264]).await;
    let base = format!("rtsp://{}/conf", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let response = request(
        &mut stream,
        &format!("OPTIONS {base} RTSP/2.0\r\nCSeq: 1\r\n\r\n"),
    )
    .await;
    assert_eq!(
        response.status, 505,
        "a non-1.0 RTSP version must be answered with 505"
    );
}

#[tokio::test]
async fn fragmented_rtsp2_request_still_gets_505() {
    let server = server_with(&[Codec::H264]).await;
    let base = format!("rtsp://{}/conf", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    // Split inside the request line: the version probe must look at the
    // framer's accumulated bytes, not only the latest socket read.
    stream.write_all(b"OPTIONS ").await.unwrap();
    stream.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    stream
        .write_all(format!("{base} RTSP/2.0\r\nCSeq: 1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let response = read_response(&mut stream, &mut BytesMut::new()).await;
    assert_eq!(response.status, 505);
}

#[tokio::test]
async fn setup_without_unicast_defaults_to_unicast() {
    let server = server_with(&[Codec::H264]).await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let response = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;client_port=31020-31021\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(
        response.status, 200,
        "an omitted unicast/multicast token means unicast"
    );
}
#[tokio::test]
async fn describe_rejects_unsupported_accept_with_406() {
    let server = server_with(&[Codec::H264]).await;
    let base = format!("rtsp://{}/conf", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let response = request(
        &mut stream,
        &format!("DESCRIBE {base} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/foo\r\n\r\n"),
    )
    .await;
    assert_eq!(
        response.status, 406,
        "a client that only accepts an unknown format must get 406"
    );
}

#[tokio::test]
async fn describe_without_accept_is_served() {
    let server = server_with(&[Codec::H264]).await;
    let base = format!("rtsp://{}/conf", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let response = request(
        &mut stream,
        &format!("DESCRIBE {base} RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
    )
    .await;
    assert_eq!(response.status, 200, "missing Accept is a wildcard");
}

#[tokio::test]
async fn clock_range_is_rejected_on_relative_live_timeline() {
    let server = server_with(&[Codec::H264]).await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31000-31001\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = session_of(&setup);
    let base = format!("rtsp://{}/conf", server.local_addr());
    let response = play(&mut stream, &base, &session, "clock=20261205T120000Z-").await;
    assert_eq!(
        response.status, 457,
        "clock ranges have no absolute meaning on a relative live timeline"
    );
}

#[tokio::test]
async fn clock_range_is_accepted_on_unix_timeline() {
    let mut options = MountOptions::default();
    options.timeline = Some(TimelineMode::Unix);
    let server = server_with_options(&[Codec::H264], options).await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31002-31003\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = session_of(&setup);
    let base = format!("rtsp://{}/conf", server.local_addr());
    // A clock range in the past on a live stream means "start now".
    let response = play(&mut stream, &base, &session, "clock=20200101T000000Z-").await;
    assert_eq!(
        response.status, 200,
        "clock ranges must be honoured on an absolute timeline"
    );
    assert!(
        response.headers.contains_key("range"),
        "the effective range must be echoed"
    );
}

#[tokio::test]
async fn bounded_live_range_from_zero_is_accepted() {
    // openRTSP `-d <seconds>` sends `Range: npt=0.000-<seconds>`; on a live
    // mount that means "play from the edge" (the end is advisory), not 457.
    let server = server_with(&[Codec::H264]).await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31006-31007\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = session_of(&setup);
    let base = format!("rtsp://{}/conf", server.local_addr());
    let response = play(&mut stream, &base, &session, "npt=0.000-3.000").await;
    assert_eq!(
        response.status, 200,
        "bounded live ranges from zero must play from the live edge"
    );
}

#[tokio::test]
async fn single_udp_port_without_rtcp_mux_is_rejected() {
    let server = server_with(&[Codec::H264]).await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let response = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31004\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(response.status, 461, "a single UDP port requires rtcp-mux");
}

#[tokio::test]
async fn interleaved_channel_conflict_is_461() {
    let server = server_with(&[Codec::H264, Codec::AAC]).await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    assert!(tracks.len() >= 2, "need two tracks");
    let first = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(first.status, 200);
    let session = session_of(&first);
    let second = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n",
            tracks[1]
        ),
    )
    .await;
    assert_eq!(
        second.status, 461,
        "a transport whose channels are already in use is unsupported (461)"
    );
}

#[tokio::test]
async fn mode_record_on_a_play_mount_is_461() {
    let server = server_with(&[Codec::H264]).await;
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let response = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31006-31007;mode=record\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(
        response.status, 461,
        "mode=record is not a transport this play-only mount supports"
    );
}

#[tokio::test]
async fn session_timeout_is_echoed() {
    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.session_timeout = Duration::from_secs(5);
    let server = RtspServer::bind(config).await.unwrap();
    server
        .register_mount(
            Arc::from("/conf"),
            MountConfig::Local {
                description: description("conf", &[Codec::H264]),
            },
        )
        .await
        .unwrap();
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31008-31009\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = setup.headers.get("session").expect("session header");
    assert!(
        session.contains("timeout=5"),
        "Session must advertise the configured timeout, got {session}"
    );
}

#[tokio::test]
async fn expired_session_is_454() {
    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.session_timeout = Duration::from_secs(1);
    let server = RtspServer::bind(config).await.unwrap();
    server
        .register_mount(
            Arc::from("/conf"),
            MountConfig::Local {
                description: description("conf", &[Codec::H264]),
            },
        )
        .await
        .unwrap();
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31010-31011\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = session_of(&setup);
    let base = format!("rtsp://{}/conf", server.local_addr());
    // Wait past the advertised timeout *plus the 5 s keep-alive grace* the
    // server grants (same as the C implementation, so a VLC GET_PARAMETER
    // that arrives just after the advertised deadline still keeps the
    // session alive), then try to PLAY.
    tokio::time::sleep(Duration::from_millis(6500)).await;
    // An idle connection may be closed by the server or the request may be
    // rejected with 454; both are valid RTSP 1.0 timeout outcomes.
    if let Some(response) = play_optional(&mut stream, &base, &session, "npt=0-").await {
        assert_eq!(
            response.status, 454,
            "a session idle past its advertised timeout must be gone"
        );
    }
}

#[tokio::test]
async fn rtp_info_reports_sequence_and_rtptime() {
    let (server, mount) = server_and_mount(&[Codec::H264], MountOptions::default()).await;
    let publisher = mount.publisher().unwrap();
    publisher
        .try_push(rtflow_testkit::unit(0, Codec::H264, 0))
        .unwrap();
    publisher
        .try_push(rtflow_testkit::unit(0, Codec::H264, 1))
        .unwrap();
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let (_, tracks) = describe(&mut stream, &server).await;
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {} RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port=31012-31013\r\n\r\n",
            tracks[0]
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = session_of(&setup);
    let base = format!("rtsp://{}/conf", server.local_addr());
    let response = play(&mut stream, &base, &session, "npt=0-").await;
    assert_eq!(response.status, 200);
    let info = response.headers.get("rtp-info").expect("RTP-Info header");
    assert!(
        info.contains("seq="),
        "RTP-Info needs a sequence, got {info}"
    );
    assert!(
        info.contains("rtptime="),
        "RTP-Info needs an RTP timestamp, got {info}"
    );
}
