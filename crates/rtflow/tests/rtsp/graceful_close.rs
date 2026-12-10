//! Sessions that end without TEARDOWN.
//!
//! Players (ffprobe, VLC, most clients) drop the TCP connection instead of
//! sending TEARDOWN. That must end the session like a TEARDOWN: the mount's
//! subscriber count returns to zero and the server keeps serving new sessions
//! without reporting the disconnect as a task failure.

use bytes::BytesMut;
use rtflow::{
    Codec, MountConfig, RtspServer, ServerConfig,
    rtsp::{self as wire_rtsp, Message, Response},
};
use rtflow_testkit::description;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

async fn request(stream: &mut TcpStream, wire: &str) -> Response {
    stream.write_all(wire.as_bytes()).await.unwrap();
    let mut input = BytesMut::new();
    let mut buffer = [0u8; 4096];
    loop {
        if let Some(Message::Response(response)) =
            wire_rtsp::parse(&mut input, 16 * 1024, 64 * 1024).unwrap()
        {
            return response;
        }
        let size = stream.read(&mut buffer).await.unwrap();
        assert!(size > 0, "connection closed before a response arrived");
        input.extend_from_slice(&buffer[..size]);
    }
}

#[tokio::test]
async fn disconnect_without_teardown_releases_the_session() {
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let mount = server
        .register_mount(
            Arc::from("/live/cam"),
            MountConfig::Local {
                description: description("graceful", &[Codec::H264]),
            },
        )
        .await
        .unwrap();
    let base = format!("rtsp://{}/live/cam", server.local_addr());
    let mut stream = TcpStream::connect(server.local_addr()).await.unwrap();
    let describe = request(
        &mut stream,
        &format!("DESCRIBE {base} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"),
    )
    .await;
    assert_eq!(describe.status, 200);
    let setup = request(
        &mut stream,
        &format!(
            "SETUP {base}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(setup.status, 200);
    let session = setup.headers.get("session").cloned().expect("session id");
    let play = request(
        &mut stream,
        &format!(
            "PLAY {base} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\nRange: npt=0.000-\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(play.status, 200);

    // The player goes away without TEARDOWN.
    drop(stream);
    tokio::time::timeout(Duration::from_secs(2), async {
        while mount.snapshot().subscriber_count != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a dropped connection must release the session");

    // The server keeps serving: the control plane was not left in a bad state.
    let mut again = TcpStream::connect(server.local_addr()).await.unwrap();
    let options = request(
        &mut again,
        &format!("OPTIONS {base} RTSP/1.0\r\nCSeq: 9\r\n\r\n"),
    )
    .await;
    assert_eq!(options.status, 200);
    server.shutdown().await.unwrap();
}
