#![cfg(feature = "rtsp-client")]

//! Loss recovery: the client must ask for a missing RTP packet (RTCP NACK)
//! and deliver the frame once the upstream retransmits it.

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

fn client_port_from_transport(transport: &str) -> Option<u16> {
    let start = transport.find("client_port=")? + "client_port=".len();
    let rest = &transport[start..];
    let end = rest
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

async fn send_rtp(socket: &UdpSocket, target: SocketAddr, sequence: u16, timestamp: u32) {
    let mut packet = Vec::with_capacity(16);
    packet.push(0x80);
    packet.push(0x80 | 96); // marker + H.264 payload type
    packet.extend_from_slice(&sequence.to_be_bytes());
    packet.extend_from_slice(&timestamp.to_be_bytes());
    packet.extend_from_slice(&0x1234_5678u32.to_be_bytes());
    packet.push(0x65); // IDR NAL unit
    packet.extend_from_slice(&[1, 2, 3]);
    socket.send_to(&packet, target).await.unwrap();
}

#[tokio::test]
async fn client_nacks_a_missing_rtp_packet_and_recovers() {
    // The client requires an adjacent RTP/RTCP pair, so bind RTCP at rtp+1.
    let (rtp, rtcp, rtp_port, rtcp_port) = loop {
        let rtp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let rtp_port = rtp.local_addr().unwrap().port();
        match UdpSocket::bind(("127.0.0.1", rtp_port + 1)).await {
            Ok(rtcp) => break (Arc::new(rtp), Arc::new(rtcp), rtp_port, rtp_port + 1),
            Err(_) => continue,
        }
    };
    let client_rtp = Arc::new(AtomicU16::new(0));
    let handler_port = client_rtp.clone();
    let description = rtflow_testkit::description("nack", &[Codec::H264]);
    let server = RawRtspServer::start(Box::new(move |request| match request.method {
        Method::Describe => ServerReply::Response(describe_reply(request, &description)),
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

    // 1 and 2 arrive, 3 is lost, 4 arrives; the tracker flushes its NACK on a
    // timer (15 ms) before the jitter buffer releases the gap.
    send_rtp(&rtp, target, 1, 0).await;
    send_rtp(&rtp, target, 2, 3000).await;
    send_rtp(&rtp, target, 4, 9000).await;

    // Wait for a Generic NACK (RTCP RTPFB, PT 205) naming sequence 3.
    let mut buffer = [0u8; 1500];
    let size = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let (size, _) = rtcp.recv_from(&mut buffer).await.unwrap();
            if size >= 16 && buffer[1] == 205 {
                return size;
            }
        }
    })
    .await
    .expect("client did not send a NACK");
    assert!(size >= 16);
    let packet_id = u16::from_be_bytes([buffer[12], buffer[13]]);
    assert_eq!(packet_id, 3, "NACK must name the missing sequence");

    // Retransmit and expect the recovered access unit (timestamp 6000).
    send_rtp(&rtp, target, 3, 6000).await;
    let recovered = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match client.next().await {
                Some(Ok(unit)) if unit.rtp_timestamp == 6000 => return unit,
                Some(Ok(_)) => continue,
                Some(Err(error)) => panic!("client error: {error}"),
                None => panic!("client ended"),
            }
        }
    })
    .await
    .expect("recovered access unit did not arrive");
    assert_eq!(recovered.codec, Codec::H264);
}
