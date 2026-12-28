//! RTSP publish steering: gated ANNOUNCE answers 302 to the steering target.
use rtflow::{RtspServer, ServerConfig};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn read_head(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .expect("read timeout")
            .unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or(&[]));
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn announce(stream: &mut tokio::net::TcpStream, addr: std::net::SocketAddr) -> String {
    let sdp = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=probe\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n";
    let options = format!("OPTIONS rtsp://{addr}/live/steer RTSP/1.0\r\nCSeq: 1\r\n\r\n");
    stream.write_all(options.as_bytes()).await.unwrap();
    let head = read_head(stream).await;
    assert!(head.starts_with("RTSP/1.0 200"), "{head}");
    let req = format!(
        "ANNOUNCE rtsp://{addr}/live/steer RTSP/1.0\r\nCSeq: 2\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
        sdp.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    read_head(stream).await
}

#[tokio::test]
async fn announce_redirects_when_publish_gated() {
    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.dynamic_publishers = true;
    let server = RtspServer::bind(config).await.unwrap();
    server.registry().set_publish_active(false);
    server
        .registry()
        .set_publish_steering(Arc::new(|path: &str| {
            Some(format!("rtsp://127.0.0.1:8554{path}"))
        }));
    let addr = server.local_addr();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = announce(&mut stream, addr).await;
    assert!(head.starts_with("RTSP/1.0 302"), "{head}");
    assert!(
        head.to_lowercase()
            .contains("location: rtsp://127.0.0.1:8554/live/steer"),
        "{head}"
    );
    drop(stream);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn announce_without_steering_target_is_refused_locally() {
    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.dynamic_publishers = true;
    let server = RtspServer::bind(config).await.unwrap();
    server.registry().set_publish_active(false);
    server
        .registry()
        .set_publish_steering(Arc::new(|_path: &str| None));
    let addr = server.local_addr();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = announce(&mut stream, addr).await;
    assert!(head.starts_with("RTSP/1.0 404"), "{head}");
    drop(stream);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn announce_redirects_when_fenced_by_peer() {
    let mut config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    config.dynamic_publishers = true;
    let server = RtspServer::bind(config).await.unwrap();
    // Locally active, but a higher-order peer fence rejects this path:
    // ANNOUNCE must steer instead of registering locally.
    server
        .registry()
        .set_publish_fence(Arc::new(|path: &str| path == "/live/steer"));
    server
        .registry()
        .set_publish_steering(Arc::new(|path: &str| {
            Some(format!("rtsp://127.0.0.1:8554{path}"))
        }));
    let addr = server.local_addr();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = announce(&mut stream, addr).await;
    assert!(head.starts_with("RTSP/1.0 302"), "{head}");
    assert!(
        head.to_lowercase()
            .contains("location: rtsp://127.0.0.1:8554/live/steer"),
        "{head}"
    );
    drop(stream);
    server.shutdown().await.unwrap();
}
