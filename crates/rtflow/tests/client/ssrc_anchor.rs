#![cfg(feature = "rtsp-client")]

//! RFC 5576 a=ssrc pre-anchoring: the client validates the sender SSRC from
//! the SDP before the first media packet arrives.

use rtflow::Codec;
use rtflow::client::UpstreamTransport;
use rtflow::client::{ClientOptions, RtspClient};
use rtflow::rtsp::Method;
use rtflow_testkit::{RawRtspServer, ServerReply, describe_reply, reply, with_header};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;
use tokio::net::UdpSocket;

const ADVERTISED_SSRC: u32 = 305_419_896;

fn client_port_from_transport(transport: &str) -> Option<u16> {
    let start = transport.find("client_port=")? + "client_port=".len();
    let rest = &transport[start..];
    let end = rest
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

async fn send_rtp(socket: &UdpSocket, target: SocketAddr, ssrc: u32) {
    let mut packet = Vec::with_capacity(16);
    packet.push(0x80);
    packet.push(0x80 | 96);
    packet.extend_from_slice(&1u16.to_be_bytes());
    packet.extend_from_slice(&0u32.to_be_bytes());
    packet.extend_from_slice(&ssrc.to_be_bytes());
    packet.push(0x65);
    packet.extend_from_slice(&[1, 2, 3]);
    socket.send_to(&packet, target).await.unwrap();
}

/// Start a scripted upstream that advertises `a=ssrc` in its SDP.
async fn start_upstream() -> (
    Arc<UdpSocket>,
    Arc<UdpSocket>,
    RawRtspServer,
    Arc<AtomicU16>,
) {
    let (rtp, _rtcp, rtp_port, rtcp_port) = loop {
        let rtp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let rtp_port = rtp.local_addr().unwrap().port();
        match UdpSocket::bind(("127.0.0.1", rtp_port + 1)).await {
            Ok(rtcp) => break (Arc::new(rtp), rtcp, rtp_port, rtp_port + 1),
            Err(_) => continue,
        }
    };
    // Keep the RTCP socket alive for the whole test.
    let rtcp = Arc::new(_rtcp);
    let description = rtflow_testkit::description("ssrc", &[Codec::H264]);
    let client_rtp = Arc::new(AtomicU16::new(0));
    let handler_port = client_rtp.clone();
    let server = RawRtspServer::start(Box::new(move |request| match request.method {
        Method::Describe => {
            let mut response = describe_reply(request, &description);
            let body = String::from_utf8(response.body.clone()).unwrap_or_default();
            response.body =
                format!("{body}a=ssrc:{ADVERTISED_SSRC} cname:rtflow@camera\r\n").into_bytes();
            ServerReply::Response(response)
        }
        Method::Setup => {
            let transport = request
                .headers
                .get("transport")
                .cloned()
                .unwrap_or_default();
            let port = client_port_from_transport(&transport).unwrap_or(0);
            handler_port.store(port, Ordering::SeqCst);
            ServerReply::Response(with_header(
                with_header(reply(request, 200, "OK"), "session", "sess-1"),
                "transport",
                &format!(
                    "RTP/AVP;unicast;client_port={port}-{};server_port={rtp_port}-{rtcp_port}",
                    port + 1
                ),
            ))
        }
        _ => ServerReply::Response(with_header(reply(request, 200, "OK"), "session", "sess-1")),
    }))
    .await;
    (rtp, rtcp, server, client_rtp)
}

async fn connect(
    server: &RawRtspServer,
    client_rtp: &Arc<AtomicU16>,
) -> (rtflow::client::PlaySession, SocketAddr) {
    let url = url::Url::parse(&format!("rtsp://{}/live", server.address())).unwrap();
    let options = ClientOptions::builder()
        .transport(UpstreamTransport::Udp)
        .build()
        .unwrap();
    let mut client = RtspClient::connect(url, options).await.expect("connect");
    client.play().await.expect("play");
    rtflow_testkit::wait_until(Duration::from_secs(2), || {
        client_rtp.load(Ordering::SeqCst) != 0
    })
    .await;
    let target = SocketAddr::from(([127, 0, 0, 1], client_rtp.load(Ordering::SeqCst)));
    (client, target)
}

#[tokio::test]
async fn advertised_ssrc_is_accepted() {
    let (rtp, _rtcp, server, client_rtp) = start_upstream().await;
    let (mut client, target) = connect(&server, &client_rtp).await;
    send_rtp(&rtp, target, ADVERTISED_SSRC).await;
    let unit = tokio::time::timeout(Duration::from_secs(2), client.next())
        .await
        .expect("frame timeout")
        .expect("frame")
        .expect("frame ok");
    assert_eq!(unit.codec, Codec::H264);
}

#[tokio::test]
async fn foreign_ssrc_is_dropped_before_the_grace_period() {
    let (rtp, _rtcp, server, client_rtp) = start_upstream().await;
    let (mut client, target) = connect(&server, &client_rtp).await;
    // A different SSRC than the SDP advertises: dropped, not adopted yet.
    send_rtp(&rtp, target, 0x1111_1111).await;
    let received = tokio::time::timeout(Duration::from_millis(800), client.next()).await;
    assert!(received.is_err(), "foreign SSRC must not be delivered");
}

/// A keyframe request issued before the first RTP packet must already target
/// the RFC 5576 advertised SSRC instead of being dropped (the receiver used to
/// learn the SSRC only from media).
#[tokio::test]
async fn keyframe_request_uses_advertised_ssrc_before_media() {
    let (rtp, rtcp, server, client_rtp) = start_upstream().await;
    let (client, _target) = connect(&server, &client_rtp).await;
    assert!(client.request_keyframe(0), "session has no keyframe handle");
    let mut buffer = [0u8; 256];
    let (length, _) = tokio::time::timeout(Duration::from_secs(2), rtcp.recv_from(&mut buffer))
        .await
        .expect("no RTCP keyframe request arrived before media")
        .expect("rtcp recv");
    // RTCP PSFB (206): PLI (FMT 1) and FIR (FMT 4) both carry media SSRC.
    assert_eq!(
        buffer[1], 206,
        "expected PSFB, got payload type {}",
        buffer[1]
    );
    assert!(
        buffer[..length]
            .windows(4)
            .any(|window| window == ADVERTISED_SSRC.to_be_bytes()),
        "keyframe request does not name the advertised SSRC"
    );
    drop(rtp);
}
