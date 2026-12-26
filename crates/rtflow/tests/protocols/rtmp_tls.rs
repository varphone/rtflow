//! RTMPS integration test: H.264 publish over a TLS-wrapped RTMP connection.
#![cfg(feature = "rtmp")]

use bytes::{BufMut, BytesMut};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use rtflow::TlsClientConfig;
use rtflow::TlsServerConfig;
use rtflow::mount::MountRegistry;
use rtflow::rtmp::RtmpConfig;
use rtflow::rtmp::RtmpServer;
use rtflow::rtmp::amf::{AmfValue, decode_values, encode_values};
use rtflow::rtmp::chunk::{Chunker, Dechunker, MessageType, RtmpMessage};
use rtflow::rtmp::handshake::client_handshake;

/// Start an RTMPS server with a self-signed localhost certificate.
async fn rtmps_server() -> (
    Arc<MountRegistry>,
    std::net::SocketAddr,
    CancellationToken,
    String,
) {
    let mounts = Arc::new(MountRegistry::new(10));
    let CertifiedKey { cert, signing_key } =
        generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let tls = Arc::new(
        TlsServerConfig::from_pem(
            cert.pem().as_bytes(),
            signing_key.serialize_pem().as_bytes(),
        )
        .unwrap(),
    );
    let config = RtmpConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        tls: Some(tls),
        ..RtmpConfig::default()
    };
    let server = RtmpServer::with_config(config, mounts.clone())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    let cancel = server.cancellation_token();
    tokio::spawn(server.run());
    (mounts, addr, cancel, cert.pem())
}

/// Connect a TLS client to the RTMPS listener and run the RTMP handshake.
async fn connect_tls_client(
    addr: std::net::SocketAddr,
    cert_pem: &str,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let client_tls = TlsClientConfig::with_root_certificates(cert_pem.as_bytes()).unwrap();
    let connector = tokio_rustls::TlsConnector::from(client_tls.config.clone());
    let server_name = tokio_rustls::rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut stream = connector.connect(server_name, tcp).await.unwrap();
    client_handshake(&mut stream).await.unwrap();
    stream
}

async fn send_command<S: AsyncWrite + Unpin>(
    stream: &mut S,
    chunker: &Chunker,
    csid: u32,
    values: &[AmfValue],
) {
    let msg = RtmpMessage {
        chunk_stream_id: csid,
        timestamp: 0,
        msg_type: MessageType::CommandAmf0 as u8,
        msg_stream_id: 0,
        payload: encode_values(values),
    };
    stream.write_all(&chunker.encode(&msg)).await.unwrap();
    stream.flush().await.unwrap();
}

async fn read_messages<S: AsyncRead + Unpin>(
    stream: &mut S,
    dechunker: &mut Dechunker,
    timeout_ms: u64,
) -> Vec<RtmpMessage> {
    let mut buf = vec![0u8; 8192];
    let mut all_msgs = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => {
                dechunker.feed(&buf[..n]);
                for msg in dechunker.poll_messages() {
                    if msg.msg_type == MessageType::SetChunkSize as u8 && msg.payload.len() >= 4 {
                        let size = u32::from_be_bytes([
                            msg.payload[0],
                            msg.payload[1],
                            msg.payload[2],
                            msg.payload[3],
                        ]) & 0x7FFF_FFFF;
                        dechunker.set_chunk_size(size);
                    }
                    all_msgs.push(msg);
                }
                if all_msgs
                    .iter()
                    .any(|m| m.msg_type == MessageType::CommandAmf0 as u8)
                {
                    // Brief drain for trailing control messages.
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    break;
                }
            }
        }
    }
    all_msgs
}

fn find_command(msgs: &[RtmpMessage], name: &str) -> Option<Vec<AmfValue>> {
    for msg in msgs {
        if msg.msg_type == MessageType::CommandAmf0 as u8
            && let Ok(values) = decode_values(&msg.payload)
            && values.first().and_then(|v| v.as_str()) == Some(name)
        {
            return Some(values);
        }
    }
    None
}

fn avc_sequence_header() -> BytesMut {
    let mut avc_config = BytesMut::new();
    avc_config.put_u8(0x17);
    avc_config.put_u8(0x00);
    avc_config.put_u8(0x00);
    avc_config.put_u8(0x00);
    avc_config.put_u8(0x00);
    avc_config.put_u8(0x01);
    avc_config.put_u8(0x42);
    avc_config.put_u8(0x00);
    avc_config.put_u8(0x1e);
    avc_config.put_u8(0xFF);
    avc_config.put_u8(0xE1);
    avc_config.put_u16(4);
    avc_config.put_slice(&[0x67, 0x42, 0x00, 0x1e]);
    avc_config.put_u8(0x01);
    avc_config.put_u16(4);
    avc_config.put_slice(&[0x68, 0xce, 0x3c, 0x80]);
    avc_config
}

fn video_frame(timestamp: u32, nalu: &[u8]) -> RtmpMessage {
    let mut payload = BytesMut::new();
    payload.put_u8(0x17);
    payload.put_u8(0x01);
    payload.put_u8(0x00);
    payload.put_u8(0x00);
    payload.put_u8(0x00);
    payload.put_u32(nalu.len() as u32);
    payload.put_slice(nalu);
    RtmpMessage {
        chunk_stream_id: 6,
        timestamp,
        msg_type: MessageType::Video as u8,
        msg_stream_id: 1,
        payload: payload.freeze(),
    }
}

#[tokio::test]
async fn rtmps_publish_delivers_video_to_mount() {
    let (mounts, addr, cancel, cert_pem) = rtmps_server().await;
    let mut stream = connect_tls_client(addr, &cert_pem).await;
    let chunker = Chunker::new();
    let mut dechunker = Dechunker::new();

    send_command(
        &mut stream,
        &chunker,
        3,
        &[
            AmfValue::Str("connect".into()),
            AmfValue::Number(1.0),
            AmfValue::Object(vec![
                ("app".into(), AmfValue::Str("live".into())),
                (
                    "tcUrl".into(),
                    AmfValue::Str(format!("rtmps://{addr}/live")),
                ),
            ]),
        ],
    )
    .await;
    let msgs = read_messages(&mut stream, &mut dechunker, 2000).await;
    assert!(find_command(&msgs, "_result").is_some(), "connect _result");

    send_command(
        &mut stream,
        &chunker,
        3,
        &[
            AmfValue::Str("createStream".into()),
            AmfValue::Number(2.0),
            AmfValue::Null,
        ],
    )
    .await;
    let msgs = read_messages(&mut stream, &mut dechunker, 2000).await;
    assert!(
        find_command(&msgs, "_result").is_some(),
        "createStream _result"
    );

    send_command(
        &mut stream,
        &chunker,
        3,
        &[
            AmfValue::Str("publish".into()),
            AmfValue::Number(3.0),
            AmfValue::Null,
            AmfValue::Str("secure_stream".into()),
            AmfValue::Str("live".into()),
        ],
    )
    .await;
    let msgs = read_messages(&mut stream, &mut dechunker, 2000).await;
    let status = find_command(&msgs, "onStatus").expect("publish onStatus");
    let code = status
        .get(3)
        .and_then(|o| o.get("code"))
        .and_then(|v| v.as_str());
    assert_eq!(code, Some("NetStream.Publish.Start"));

    let seq_msg = RtmpMessage {
        chunk_stream_id: 6,
        timestamp: 0,
        msg_type: MessageType::Video as u8,
        msg_stream_id: 1,
        payload: avc_sequence_header().freeze(),
    };
    stream.write_all(&chunker.encode(&seq_msg)).await.unwrap();
    let frame1 = video_frame(40, &[0x65u8, 0x88, 0x84, 0x00, 0x33, 0xFF]);
    stream.write_all(&chunker.encode(&frame1)).await.unwrap();
    stream.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let handle = mounts
        .get_handle("/live/secure_stream")
        .expect("mount created by RTMPS publish");
    let description = handle.description();
    assert_eq!(description.tracks.len(), 1);
    assert_eq!(description.tracks[0].codec, rtflow::Codec::H264);
    let (mut rx, _startup) = handle.subscribe_with_startup();

    let frame2 = video_frame(80, &[0x65u8, 0xAA, 0xBB, 0xCC]);
    stream.write_all(&chunker.encode(&frame2)).await.unwrap();
    stream.flush().await.unwrap();
    let unit = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout waiting for frame")
        .expect("channel closed");
    assert_eq!(unit.codec, rtflow::Codec::H264);
    assert!(unit.is_keyframe);

    cancel.cancel();
}

#[tokio::test]
async fn plaintext_handshake_fails_against_rtmps_server() {
    let (_mounts, addr, cancel, _cert_pem) = rtmps_server().await;
    let mut plain = TcpStream::connect(addr).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), client_handshake(&mut plain)).await;
    assert!(
        !matches!(result, Ok(Ok(()))),
        "plaintext must not complete the RTMP handshake against an RTMPS listener"
    );
    cancel.cancel();
}
