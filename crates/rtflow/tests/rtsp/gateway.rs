//! The multi-protocol gateway must share its mount registry with RTSP.
#![cfg(feature = "rtsp-server")]

use rtflow::{
    Codec, MountConfig, ServerConfig,
    client::{ClientOptions, RtspClient},
    protocol_gateway::ProtocolGateway,
    transport::UpstreamTransport,
};
use rtflow_testkit::description;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn gateway_mount_is_visible_to_rtsp() {
    let mut gateway = ProtocolGateway::new(16);
    gateway
        .start_rtsp(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    // Register through the gateway's shared registry, not the RTSP server.
    gateway
        .mounts()
        .register(
            Arc::from("/gateway-shared"),
            MountConfig::Local {
                description: description("gateway-shared", &[Codec::H264]),
            },
        )
        .unwrap();
    let server = gateway.rtsp().expect("RTSP server started");
    let url = format!("rtsp://{}/gateway-shared", server.local_addr());
    let session = RtspClient::connect(
        &url,
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .keep_alive_interval(None)
            .build()
            .unwrap(),
    )
    .await
    .expect("RTSP must see the gateway mount");
    assert_eq!(session.description.tracks.len(), 1);
    session.teardown().await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(2), gateway.shutdown()).await;
}

#[cfg(feature = "http-server")]
#[tokio::test]
async fn dropping_gateway_stops_http_accept_loop() {
    use rtflow::http::HttpConfig;
    let mut gateway = ProtocolGateway::new(8);
    gateway
        .start_http(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = gateway.http_addr().expect("HTTP address");
    drop(gateway);
    for _ in 0..40 {
        if tokio::net::TcpStream::connect(addr).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("HTTP accept loop kept the port after Gateway drop");
}
#[cfg(feature = "http-server")]
#[tokio::test]
async fn gateway_http_actually_serves_requests() {
    use rtflow::http::HttpConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut gateway = ProtocolGateway::new(8);
    gateway
        .start_http(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = gateway.http_addr().expect("HTTP address");
    assert!(
        gateway.http().is_some(),
        "http handle must exist after start_http"
    );

    // The accept loop must answer, not just hold the listening socket:
    // before the fix start_http bound the port but never spawned run(), so
    // this read would hang until the timeout.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut buf = [0u8; 512];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await;
    let n = read.expect("gateway HTTP must respond within 2s").unwrap();
    assert!(n > 0, "gateway HTTP closed without responding");
    let response = String::from_utf8_lossy(&buf[..n]);
    assert!(
        response.starts_with("HTTP/"),
        "expected an HTTP response, got: {response}"
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), gateway.shutdown()).await;
}
