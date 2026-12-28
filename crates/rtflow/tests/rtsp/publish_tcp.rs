use bytes::{Bytes, BytesMut};
use rtflow::{
    Codec, MediaDescription, MediaKind, MountConfig, RtspServer, ServerConfig, TrackDescription,
    client::UpstreamTransport,
    client::{ClientOptions, RtspClient},
    rtp::{RtpHeader, RtpPacket},
    rtsp::{self as wire_rtsp, Message, Response},
    transport::InterleavedFrame,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

fn description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("published"),
        tracks: vec![TrackDescription {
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
            crypto: None,
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
        connection: None,
    }
}

fn announced_sdp() -> &'static str {
    "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=published\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=control:trackID=0\r\n"
}

async fn request(stream: &mut TcpStream, wire: &str) -> Response {
    stream.write_all(wire.as_bytes()).await.unwrap();
    let mut input = BytesMut::new();
    let mut buffer = [0u8; 2048];
    loop {
        if let Some(Message::Response(response)) =
            wire_rtsp::parse(&mut input, 16 * 1024, 256 * 1024).unwrap()
        {
            return response;
        }
        let size = stream.read(&mut buffer).await.unwrap();
        assert!(size > 0);
        input.extend_from_slice(&buffer[..size]);
    }
}

#[tokio::test]
async fn interleaved_record_is_forwarded_to_a_player() {
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let mount = server
        .register_mount(
            Arc::from("/published"),
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let base = format!("rtsp://{}/published", server.local_addr());
    let mut player = RtspClient::connect(
        url::Url::parse(&base).unwrap(),
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();

    let mut publisher = TcpStream::connect(server.local_addr()).await.unwrap();
    let sdp = announced_sdp();
    let announce = request(
        &mut publisher,
        &format!(
            "ANNOUNCE {base} RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
            sdp.len()
        ),
    )
    .await;
    assert_eq!(announce.status, 200);
    let setup = request(
        &mut publisher,
        &format!(
            "SETUP {base}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = setup.headers.get("session").unwrap();
    let record = request(
        &mut publisher,
        &format!("RECORD {base} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\n\r\n"),
    )
    .await;
    assert_eq!(record.status, 200);
    assert!(mount.snapshot().publisher_connected);

    let packet = RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence: 1,
            timestamp: 90_000,
            ssrc: 7,
        },
        payload: Bytes::from_static(&[0x65, 4, 5, 6]),
    };
    publisher
        .write_all(
            &InterleavedFrame {
                channel: 0,
                payload: packet.encode(),
            }
            .try_encode()
            .unwrap(),
        )
        .await
        .unwrap();
    let received = tokio::time::timeout(Duration::from_secs(1), player.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        received.data,
        Bytes::from_static(&[0, 0, 0, 1, 0x65, 4, 5, 6])
    );

    drop(publisher);
    tokio::time::timeout(Duration::from_secs(1), async {
        while mount.snapshot().publisher_connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    server.shutdown().await.unwrap();
}

async fn open_record_session(address: std::net::SocketAddr, base: &str) -> (TcpStream, Response) {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let announce = request(
        &mut stream,
        &format!(
            "ANNOUNCE {base} RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{}",
            announced_sdp().len(),
            announced_sdp()
        ),
    )
    .await;
    assert_eq!(announce.status, 200);
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {base}/trackID=0 RTSP/1.0\r\nCSeq: 1\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = setup.headers.get("session").unwrap();
    let record = request(
        &mut stream,
        &format!("RECORD {base} RTSP/1.0\r\nCSeq: 2\r\nSession: {session}\r\n\r\n"),
    )
    .await;
    (stream, record)
}

#[tokio::test]
async fn concurrent_publisher_is_rejected_and_disconnect_allows_replacement() {
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let mount = server
        .register_mount(
            Arc::from("/replaceable"),
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let base = format!("rtsp://{}/replaceable", server.local_addr());
    let (first, response) = open_record_session(server.local_addr(), &base).await;
    assert_eq!(response.status, 200);
    let (second, response) = open_record_session(server.local_addr(), &base).await;
    assert_eq!(response.status, 409);
    drop(second);
    drop(first);
    tokio::time::timeout(Duration::from_secs(1), async {
        while mount.snapshot().publisher_connected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (replacement, response) = open_record_session(server.local_addr(), &base).await;
    assert_eq!(response.status, 200);
    drop(replacement);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn announce_requires_sdp_content_type_and_compatible_tracks() {
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    server
        .register_mount(
            Arc::from("/announce"),
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let base = format!("rtsp://{}/announce", server.local_addr());
    let mut publisher = TcpStream::connect(server.local_addr()).await.unwrap();

    let response = request(
        &mut publisher,
        &format!("ANNOUNCE {base} RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
    )
    .await;
    assert_eq!(response.status, 415);

    let incompatible = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=published\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H265/90000\r\na=control:trackID=0\r\n";
    let response = request(
        &mut publisher,
        &format!(
            "ANNOUNCE {base} RTSP/1.0\r\nCSeq: 2\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{incompatible}",
            incompatible.len()
        ),
    )
    .await;
    assert_eq!(response.status, 400);

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn interleaved_publisher_receives_receiver_report() {
    use rtflow::rtcp::Packet as RtcpPacket;
    use rtflow::transport::InterleavedFrame;

    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.rtcp_report_interval = Duration::from_millis(100);
    let server = RtspServer::bind(config).await.unwrap();
    server
        .register_mount(
            Arc::from("/rr"),
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let base = format!("rtsp://{}/rr", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let announce = request(
        &mut stream,
        &format!(
            "ANNOUNCE {base} RTSP/1.0\r\nCSeq: 1\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{}",
            announced_sdp().len(),
            announced_sdp()
        ),
    )
    .await;
    assert_eq!(announce.status, 200);
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {base}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;mode=record\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = setup.headers.get("session").unwrap();
    let record = request(
        &mut stream,
        &format!("RECORD {base} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\n\r\n"),
    )
    .await;
    assert_eq!(record.status, 200);

    let packet = RtpPacket {
        header: RtpHeader {
            marker: true,
            payload_type: 96,
            sequence: 1,
            timestamp: 90_000,
            ssrc: 77,
        },
        payload: Bytes::from_static(&[0x65, 1, 2, 3]),
    };
    let frame = InterleavedFrame {
        channel: 0,
        payload: packet.encode(),
    }
    .try_encode()
    .unwrap();
    stream.write_all(&frame).await.unwrap();

    let mut input = BytesMut::new();
    let mut buffer = [0u8; 2048];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(frame) = InterleavedFrame::parse(&mut input, 65536).unwrap()
            && frame.channel == 1
        {
            let packets = RtcpPacket::parse(frame.payload).unwrap();
            assert!(
                packets.iter().any(|packet| matches!(
                    packet,
                    RtcpPacket::ReceiverReport { .. }
                        | RtcpPacket::ReceiverReportWithReports { .. }
                )),
                "no ReceiverReport in {packets:?}"
            );
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let size = tokio::time::timeout(remaining, stream.read(&mut buffer))
            .await
            .expect("interleaved RR timeout")
            .unwrap();
        assert!(size > 0);
        input.extend_from_slice(&buffer[..size]);
    }
    server.shutdown().await.unwrap();
}
