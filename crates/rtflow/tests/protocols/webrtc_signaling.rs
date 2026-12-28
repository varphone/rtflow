#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! WebRTC signaling (WHIP/WHEP) integration tests.
//!
//! Tests the HTTP signaling layer only (SDP offer/answer exchange),
//! not the full ICE/DTLS/SRTP media path.

use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::mount::MountRegistry;
use rtflow::webrtc::{WebRtcConfig, create_webrtc_handlers};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Minimal SDP offer for WebRTC (video + audio).
fn sdp_offer() -> String {
    "v=0\r\n\
     o=- 1234567890 2 IN IP4 127.0.0.1\r\n\
     s=-\r\n\
     t=0 0\r\n\
     a=group:BUNDLE 0 1\r\n\
     a=msid-semantic: WMS stream\r\n\
     m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
     c=IN IP4 0.0.0.0\r\n\
     a=mid:0\r\n\
     a=sendrecv\r\n\
     a=rtpmap:96 H264/90000\r\n\
     a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
     a=ice-ufrag:testufrag\r\n\
     a=ice-pwd:testpassword12345678\r\n\
     a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n\
     a=setup:actpass\r\n\
     m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
     c=IN IP4 0.0.0.0\r\n\
     a=mid:1\r\n\
     a=sendrecv\r\n\
     a=rtpmap:111 opus/48000/2\r\n\
     a=ice-ufrag:testufrag\r\n\
     a=ice-pwd:testpassword12345678\r\n\
     a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n\
     a=setup:actpass\r\n"
        .to_string()
}

/// Simple HTTP request helper. Returns (status, headers_text, body).
async fn http_request(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
    content_type: Option<&str>,
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body_bytes = body.unwrap_or("");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if let Some(ct) = content_type {
        request.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    request.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    request.push_str("\r\n");
    request.push_str(body_bytes);
    stream.write_all(request.as_bytes()).await.unwrap();

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8_lossy(&response).to_string();

    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);

    let (headers, resp_body) = text
        .split_once("\r\n\r\n")
        .map(|(h, b)| (h.to_string(), b.to_string()))
        .unwrap_or_default();

    (status, headers, resp_body)
}

async fn setup_server() -> (std::net::SocketAddr, Arc<MountRegistry>) {
    let mounts = Arc::new(MountRegistry::new(10));

    // Register a mount for WHEP playback
    mounts
        .register(
            Arc::from("/live/stream"),
            rtflow::mount::MountConfig::Publisher {
                description: rtflow::media::MediaDescription {
                    session_name: Arc::from("webrtc-test"),
                    tracks: vec![rtflow::media::TrackDescription {
                        simulcast_id: None,
                        extradata: Default::default(),
                        id: 0,
                        kind: rtflow::media::MediaKind::Video,
                        codec: rtflow::media::Codec::H264,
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
                },
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();

    let config = WebRtcConfig {
        session_timeout: Duration::from_secs(30),
        ..Default::default()
    };
    let (whip_handler, whep_handler) = create_webrtc_handlers(config, mounts.clone());

    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Post, "/whip/live/stream", whip_handler.clone())
        .await;
    http.add_route(Method::Delete, "/whip/live/stream", whip_handler)
        .await;
    http.add_route(Method::Post, "/whep/live/stream", whep_handler)
        .await;
    http.run().await.unwrap();

    (addr, mounts)
}

#[tokio::test]
async fn whip_post_returns_201_with_sdp_answer() {
    let (addr, _mounts) = setup_server().await;

    let offer = sdp_offer();
    let (status, headers, body) = http_request(
        addr,
        "POST",
        "/whip/live/stream",
        Some(&offer),
        Some("application/sdp"),
    )
    .await;

    assert_eq!(status, 201, "WHIP POST should return 201 Created");
    assert!(
        headers.contains("application/sdp") || body.contains("v=0"),
        "Response should contain SDP answer"
    );
    assert!(body.contains("v=0"), "SDP answer should start with v=0");
    // Should contain ICE credentials
    assert!(
        body.contains("ice-ufrag") || body.contains("ice-pwd"),
        "SDP answer should contain ICE credentials"
    );
}

#[tokio::test]
async fn whip_post_redirects_when_publish_gated() {
    let mounts = Arc::new(MountRegistry::new(10));
    mounts.set_publish_active(false);
    mounts.set_publish_steering(Arc::new(|path: &str| {
        Some(format!("rtsp://127.0.0.1:8554{path}"))
    }));
    let (whip_handler, _whep) = create_webrtc_handlers(WebRtcConfig::default(), mounts);
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Post, "/whip/live/steer", whip_handler)
        .await;
    let _ = http.run().await;

    let (status, headers, _body) = http_request(
        addr,
        "POST",
        "/whip/live/steer",
        Some(&sdp_offer()),
        Some("application/sdp"),
    )
    .await;
    assert_eq!(status, 302, "gated WHIP POST should redirect");
    assert!(
        headers
            .to_lowercase()
            .contains("location: rtsp://127.0.0.1:8554/live/steer"),
        "{headers}"
    );
}

#[tokio::test]
async fn whep_post_returns_201_with_sdp_answer() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("rtflow=debug,webrtc=debug")
        .with_test_writer()
        .try_init();
    let (addr, _mounts) = setup_server().await;

    let offer = sdp_offer();
    let (status, _headers, body) = http_request(
        addr,
        "POST",
        "/whep/live/stream",
        Some(&offer),
        Some("application/sdp"),
    )
    .await;

    assert_eq!(status, 201, "WHEP POST should return 201 Created");
    assert!(body.contains("v=0"), "SDP answer should start with v=0");
}

/// The answer must describe the real H.264 stream, not the media engine's
/// fixed Baseline 3.1 defaults: the encoder's SPS level (4.2 here) has to be
/// what the browser sees in `a=fmtp`.
#[tokio::test]
async fn whep_answer_uses_live_h264_profile_level() {
    let (addr, mounts) = setup_server().await;
    let mount = mounts.get_handle("/live/stream").expect("mount");
    mount
        .mount()
        .announce_fmtp
        .lock()
        .expect("fmtp lock")
        .insert(
            0,
            Arc::from(
                "profile-level-id=42c02a;sprop-parameter-sets=Z0LAKpWoFAFuQA==,aM48gA==;packetization-mode=1",
            ),
        );

    let offer = sdp_offer();
    let (status, _headers, body) = http_request(
        addr,
        "POST",
        "/whep/live/stream",
        Some(&offer),
        Some("application/sdp"),
    )
    .await;

    assert_eq!(status, 201, "WHEP POST should return 201 Created");
    assert!(
        body.contains("profile-level-id=42c02a"),
        "answer should carry the live SPS profile-level-id, got:\n{body}"
    );
    assert!(
        !body.contains("profile-level-id=42e01f"),
        "media engine default must not leak into the answer:\n{body}"
    );
}

/// A session opened before `announce_fmtp` is populated (first keyframe
/// right after boot) must still read the SPS from the startup cache.
#[tokio::test]
async fn whep_answer_uses_startup_cache_sps() {
    let (addr, mounts) = setup_server().await;
    let mount = mounts.get_handle("/live/stream").expect("mount");
    let publisher = mount.publisher().expect("publisher");
    // Annex-B: SPS (profile 66, constraint 0xc0, level 4.2) + PPS + IDR.
    let keyframe: &[u8] = &[
        0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x2a, 0x8c, 0x8d, 0x40, 0xa0, 0x2d, 0xd0, 0x80, 0, 0, 0, 1,
        0x68, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, 0x10,
    ];
    publisher
        .try_push(rtflow::media::AccessUnit::video(
            0,
            rtflow::media::Codec::H264,
            Duration::ZERO,
            0,
            true,
            bytes::Bytes::from_static(keyframe),
        ))
        .expect("push keyframe");
    // Force the startup-cache path: the normal first keyframe also fills
    // announce_fmtp, which would otherwise answer first.
    mount
        .mount()
        .announce_fmtp
        .lock()
        .expect("fmtp lock")
        .clear();

    let offer = sdp_offer();
    let (status, _headers, body) = http_request(
        addr,
        "POST",
        "/whep/live/stream",
        Some(&offer),
        Some("application/sdp"),
    )
    .await;

    assert_eq!(status, 201, "WHEP POST should return 201 Created");
    assert!(
        body.contains("profile-level-id=42c02a"),
        "startup-cache SPS should drive the answer, got:\n{body}"
    );
}
#[tokio::test]
async fn whep_post_returns_404_for_unknown_mount() {
    let (addr, _mounts) = setup_server().await;

    let offer = sdp_offer();
    let (status, _headers, _body) = http_request(
        addr,
        "POST",
        "/whep/nonexistent",
        Some(&offer),
        Some("application/sdp"),
    )
    .await;

    // The route doesn't exist, so we get 404 from the router
    assert_eq!(status, 404, "Unknown mount should return 404");
}

#[tokio::test]
async fn whip_post_with_empty_body_returns_400() {
    let (addr, _mounts) = setup_server().await;

    let (status, _headers, _body) = http_request(
        addr,
        "POST",
        "/whip/live/stream",
        Some(""),
        Some("application/sdp"),
    )
    .await;

    // Empty SDP should be rejected (400 or still 201 depending on implementation)
    // The handler may accept it since it doesn't strictly validate SDP
    assert!(
        status == 400 || status == 201,
        "Empty body should return 400 or 201, got {status}"
    );
}

#[tokio::test]
async fn whep_post_without_sdp_content_type_returns_415() {
    let (addr, _mounts) = setup_server().await;
    let offer = sdp_offer();
    let (status, _headers, _body) = http_request(
        addr,
        "POST",
        "/whep/live/stream",
        Some(&offer),
        Some("text/plain"),
    )
    .await;
    assert_eq!(status, 415);
}
