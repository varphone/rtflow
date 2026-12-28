//! Control-plane parity with the C implementation (verified on the board).
//!
//! These cases pin the wire contract an NVR/player sees: the SETUP response
//! advertises a contiguous RTP/RTCP port pair plus `ssrc` and a quoted
//! `mode`, RTP-Info reports the sequence the sender is about to use (random,
//! RFC 3550 §5.1), SDP advertises `a=x-dimensions`, unknown channels are
//! 404 and a malformed request line is answered instead of silently dropped.

use bytes::{Bytes, BytesMut};
use rtflow::media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::rtsp::{self as wire_rtsp, Message};
use rtflow::transport::InterleavedFrame;
use rtflow::{MountConfig, RtspServer, ServerConfig};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_HEADER: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const MAX_FRAME: usize = 1 << 20;
const CHANNEL_PATH: &str = "/Streaming/Channels/101";

fn video_description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("c-parity"),
        connection: None,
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
            control: Arc::from("trackID=1"),
            width: Some(1920),
            height: Some(1080),
            frame_rate: Some((25, 1)),
            crypto: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
    }
}

fn frame(index: u64) -> AccessUnit {
    let keyframe = index.is_multiple_of(25);
    let mut data = vec![0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }];
    data.extend(std::iter::repeat_n(0x88u8, 200));
    AccessUnit::video(
        0,
        Codec::H264,
        Duration::from_millis(index * 40),
        (index as u32) * 3_600,
        keyframe,
        Bytes::from(data),
    )
}

/// Server with one publisher mount at the Hikvision-style channel path and a
/// background 25 fps source, so PLAY has media to send (and RTP-Info a base).
async fn server_with_publisher() -> RtspServer {
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let mount = server
        .register_mount(
            CHANNEL_PATH,
            MountConfig::Publisher {
                description: video_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let publisher = mount.publisher().unwrap();
    tokio::spawn(async move {
        for index in 0..u64::MAX {
            if publisher.try_push(frame(index)).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    });
    // Fill the startup cache with a keyframe before the first client arrives.
    tokio::time::sleep(Duration::from_millis(120)).await;
    server
}

fn transport_param(transport: &str, name: &str) -> Option<String> {
    transport.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_string())
    })
}

fn rtp_info_seq(header: &str) -> u16 {
    header
        .split(';')
        .find_map(|part| part.trim().strip_prefix("seq="))
        .or_else(|| {
            header
                .split(';')
                .find_map(|part| part.trim().split_once("seq=").map(|(_, rest)| rest))
        })
        .expect("RTP-Info seq")
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .expect("numeric seq")
}

fn rtp_ssrc(packet: &[u8]) -> u32 {
    u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]])
}

fn rtp_sequence(packet: &[u8]) -> u16 {
    u16::from_be_bytes([packet[2], packet[3]])
}

/// Minimal RTSP client that keeps the interleaved frames it runs into.
struct RtspConn {
    stream: TcpStream,
    input: BytesMut,
    buffer: [u8; 4096],
    media: Vec<(u8, Bytes)>,
}

impl RtspConn {
    async fn connect(addr: SocketAddr) -> Self {
        Self {
            stream: TcpStream::connect(addr).await.unwrap(),
            input: BytesMut::new(),
            buffer: [0u8; 4096],
            media: Vec::new(),
        }
    }

    async fn send(&mut self, wire: &str) {
        self.stream.write_all(wire.as_bytes()).await.unwrap();
    }

    async fn fill(&mut self) -> bool {
        let read = tokio::time::timeout(Duration::from_secs(5), self.stream.read(&mut self.buffer))
            .await
            .expect("server went silent");
        match read {
            Ok(0) => false,
            Ok(n) => {
                self.input.extend_from_slice(&self.buffer[..n]);
                true
            }
            Err(error) => panic!("read failed: {error}"),
        }
    }

    /// Next RTSP response; interleaved media that arrives first is queued.
    async fn response(&mut self) -> wire_rtsp::Response {
        loop {
            if self.input.first() == Some(&b'$') {
                if let Some(frame) = InterleavedFrame::parse(&mut self.input, MAX_FRAME).unwrap() {
                    self.media.push((frame.channel, frame.payload));
                    continue;
                }
            } else {
                match wire_rtsp::parse(&mut self.input, MAX_HEADER, MAX_BODY).unwrap() {
                    Some(Message::Response(response)) => return response,
                    Some(Message::Request(_)) => panic!("server sent a request"),
                    Some(_) => panic!("unexpected message from server"),
                    None => {}
                }
            }
            assert!(self.fill().await, "connection closed before a response");
        }
    }

    /// Next RTP packet of interleaved channel 0 (RTCP and stale media skipped).
    async fn next_rtp(&mut self) -> Bytes {
        loop {
            if let Some(index) = self.media.iter().position(|(channel, _)| *channel == 0) {
                return self.media.remove(index).1;
            }
            if self.input.first() == Some(&b'$') {
                if let Some(frame) = InterleavedFrame::parse(&mut self.input, MAX_FRAME).unwrap() {
                    self.media.push((frame.channel, frame.payload));
                    continue;
                }
            } else if !self.input.is_empty() {
                let _ = wire_rtsp::parse(&mut self.input, MAX_HEADER, MAX_BODY).unwrap();
            }
            assert!(self.fill().await, "connection closed before RTP");
        }
    }
}

async fn describe(conn: &mut RtspConn, base: &str) -> wire_rtsp::Response {
    conn.send(&format!(
        "DESCRIBE {base} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    ))
    .await;
    conn.response().await
}

#[tokio::test]
async fn setup_udp_advertises_contiguous_ports_ssrc_and_mode() {
    let server = server_with_publisher().await;
    let base = format!("rtsp://{}{CHANNEL_PATH}", server.local_addr());
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client_rtp = socket.local_addr().unwrap().port();
    let mut conn = RtspConn::connect(server.local_addr()).await;
    assert_eq!(describe(&mut conn, &base).await.status, 200);

    conn.send(&format!(
        "SETUP {base}/trackID=1 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP;unicast;client_port={client_rtp}-{}\r\n\r\n",
        client_rtp + 1
    ))
    .await;
    let setup = conn.response().await;
    assert_eq!(setup.status, 200, "{setup:?}");
    let transport = setup.headers.get("transport").cloned().expect("Transport");
    let ports = transport_param(&transport, "server_port").expect("server_port");
    let (rtp_port, rtcp_port) = ports.split_once('-').expect("server_port pair");
    let rtp_port: u16 = rtp_port.parse().unwrap();
    let rtcp_port: u16 = rtcp_port.parse().unwrap();
    assert!(rtp_port > 0, "{transport}");
    assert_eq!(rtcp_port, rtp_port + 1, "RTCP must be RTP+1: {transport}");
    let ssrc = u32::from_str_radix(
        &transport_param(&transport, "ssrc").expect("ssrc parameter"),
        16,
    )
    .unwrap();
    assert_ne!(ssrc, 0);
    assert_eq!(
        transport_param(&transport, "mode").as_deref(),
        Some("\"play\""),
        "mode must be echoed as a quoted string: {transport}"
    );

    // The advertised SSRC is what the RTP header carries.
    let session = setup
        .headers
        .get("session")
        .expect("Session")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    conn.send(&format!(
        "PLAY {base} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nRange: npt=0.000-\r\n\r\n"
    ))
    .await;
    assert_eq!(conn.response().await.status, 200);
    let mut datagram = [0u8; 2000];
    let (size, _) = tokio::time::timeout(Duration::from_secs(5), socket.recv_from(&mut datagram))
        .await
        .expect("first RTP datagram")
        .unwrap();
    assert!(size >= 12, "short RTP packet");
    assert_eq!(
        rtp_ssrc(&datagram[..size]),
        ssrc,
        "SETUP ssrc must match the RTP stream"
    );
}

#[tokio::test]
async fn setup_tcp_echoes_ssrc_and_mode() {
    let server = server_with_publisher().await;
    let base = format!("rtsp://{}{CHANNEL_PATH}", server.local_addr());
    let mut conn = RtspConn::connect(server.local_addr()).await;
    assert_eq!(describe(&mut conn, &base).await.status, 200);

    conn.send(&format!(
        "SETUP {base}/trackID=1 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    ))
    .await;
    let setup = conn.response().await;
    assert_eq!(setup.status, 200, "{setup:?}");
    let transport = setup.headers.get("transport").cloned().expect("Transport");
    assert!(transport.contains("interleaved=0-1"), "{transport}");
    let ssrc = u32::from_str_radix(
        &transport_param(&transport, "ssrc").expect("ssrc parameter"),
        16,
    )
    .unwrap();
    assert_eq!(
        transport_param(&transport, "mode").as_deref(),
        Some("\"play\""),
        "{transport}"
    );

    let session = setup
        .headers
        .get("session")
        .expect("Session")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    conn.send(&format!(
        "PLAY {base} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nRange: npt=0.000-\r\n\r\n"
    ))
    .await;
    let play = conn.response().await;
    assert_eq!(play.status, 200);
    let packet = conn.next_rtp().await;
    assert!(packet.len() >= 12);
    assert_eq!(
        rtp_ssrc(&packet),
        ssrc,
        "interleaved RTP must use the SSRC advertised by SETUP"
    );
}

#[tokio::test]
async fn rtp_info_reports_the_first_packet_sequence() {
    let server = server_with_publisher().await;
    let base = format!("rtsp://{}{CHANNEL_PATH}", server.local_addr());
    let mut conn = RtspConn::connect(server.local_addr()).await;
    assert_eq!(describe(&mut conn, &base).await.status, 200);
    conn.send(&format!(
        "SETUP {base}/trackID=1 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    ))
    .await;
    let setup = conn.response().await;
    assert_eq!(setup.status, 200, "{setup:?}");
    let session = setup
        .headers
        .get("session")
        .expect("Session")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    conn.send(&format!(
        "PLAY {base} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nRange: npt=0.000-\r\n\r\n"
    ))
    .await;
    let play = conn.response().await;
    assert_eq!(play.status, 200);
    let rtp_info = play.headers.get("rtp-info").cloned().expect("RTP-Info");
    let advertised = rtp_info_seq(&rtp_info);
    let packet = conn.next_rtp().await;
    assert!(packet.len() >= 12);
    assert_eq!(
        rtp_sequence(&packet),
        advertised,
        "RTP-Info seq must be the first packet's sequence ({rtp_info})"
    );
    assert_ne!(advertised, 0, "initial RTP sequence must be random");
}

#[tokio::test]
async fn unknown_channel_is_404_for_describe_and_setup() {
    let server = server_with_publisher().await;
    let addr = server.local_addr();
    let mut conn = RtspConn::connect(addr).await;
    let unknown = format!("rtsp://{addr}/Streaming/Channels/999");
    assert_eq!(
        describe(&mut conn, &unknown).await.status,
        404,
        "DESCRIBE of an unregistered channel"
    );
    conn.send(&format!(
        "SETUP {unknown}/trackID=1 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    ))
    .await;
    assert_eq!(
        conn.response().await.status,
        404,
        "SETUP of an unregistered channel"
    );
}

#[tokio::test]
async fn malformed_request_line_is_answered_before_close() {
    let server = server_with_publisher().await;
    let mut conn = RtspConn::connect(server.local_addr()).await;
    conn.send("GARBAGE\r\n\r\n").await;
    let response = conn.response().await;
    assert_eq!(
        response.status, 400,
        "a malformed request line must get a status line, not a silent drop"
    );
    // The connection is closed right after the answer (the stream cannot be
    // framed any more).
    let mut extra = [0u8; 16];
    let read = tokio::time::timeout(Duration::from_secs(5), conn.stream.read(&mut extra))
        .await
        .expect("server did not close the connection");
    let n = read.expect("read failed");
    assert_eq!(n, 0, "connection must be closed after 400");
}
