#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! WHEP/WHIP signaling conformance: session URLs, ETag/If-Match, trickle ICE
//! updates, renegotiation PATCH and the ICE-server link. No ICE/DTLS is
//! performed here; media conformance lives in webrtc_e2e.

use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::mount::MountRegistry;
use rtflow::webrtc::{WebRtcConfig, create_webrtc_handlers};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SLASH: char = '/';

fn sdp_offer() -> String {
    "v=0\r\n\
     o=- 1234567890 2 IN IP4 127.0.0.1\r\n\
     s=-\r\n\
     t=0 0\r\n\
     a=group:BUNDLE 0\r\n\
     m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
     c=IN IP4 0.0.0.0\r\n\
     a=mid:0\r\n\
     a=recvonly\r\n\
     a=rtpmap:96 H264/90000\r\n\
     a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
     a=ice-ufrag:testufrag\r\n\
     a=ice-pwd:testpassword12345678\r\n\
     a=fingerprint:sha-256 AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99\r\n\
     a=setup:actpass\r\n"
        .to_string()
}

async fn http_call(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, Vec<(String, String)>, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body_bytes = body.unwrap_or("");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str(&format!("Content-Length: {}\r\n\r\n", body_bytes.len()));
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
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let headers = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    (status, headers, resp_body.to_string())
}

fn header(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

fn session_id(headers: &[(String, String)]) -> String {
    let location = header(headers, "location").expect("Location header");
    location
        .split(SLASH)
        .next_back()
        .expect("session id")
        .to_string()
}

async fn setup_server(ice_servers: &[&str], turn: Option<(&str, &str)>) -> std::net::SocketAddr {
    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/stream"),
            rtflow::mount::MountConfig::Publisher {
                description: rtflow::media::MediaDescription {
                    session_name: Arc::from("webrtc-conformance"),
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

    let mut config = WebRtcConfig {
        session_timeout: Duration::from_secs(30),
        ..Default::default()
    };
    let urls: Vec<String> = ice_servers.iter().map(|url| url.to_string()).collect();
    config.whip.ice_servers = urls.clone();
    config.whep.ice_servers = urls;
    if let Some((username, credential)) = turn {
        config.whip.ice_username = username.to_string();
        config.whip.ice_credential = credential.to_string();
        config.whep.ice_username = username.to_string();
        config.whep.ice_credential = credential.to_string();
    }
    let (whip_handler, whep_handler) = create_webrtc_handlers(config, mounts.clone());
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    for method in [Method::Post, Method::Patch, Method::Delete, Method::Options] {
        http.add_route(method.clone(), "/whep/*", whep_handler.clone())
            .await;
        http.add_route(method, "/whip/*", whip_handler.clone())
            .await;
    }
    http.run().await.unwrap();
    addr
}
#[tokio::test]
async fn whep_post_exposes_location_etag_and_turn_link() {
    let addr = setup_server(&["turn:turn.example.com:3478"], Some(("user", "pass"))).await;
    let offer = sdp_offer();
    let (status, headers, body) = http_call(
        addr,
        "POST",
        "/whep/live/stream",
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 201, "WHEP POST failed: {body}");
    assert!(
        header(&headers, "location").is_some(),
        "201 must carry Location"
    );
    let etag = header(&headers, "etag").expect("201 must carry ETag");
    assert_eq!(etag, format!("\"{}\"", session_id(&headers)));
    let link = header(&headers, "link").expect("201 must advertise the ICE server");
    assert!(link.contains("rel=\"ice-server\""), "link={link}");
    assert!(
        link.contains("username=") && link.contains("credential="),
        "TURN credentials must be carried in the Link header: {link}"
    );
}

#[tokio::test]
async fn whep_patch_with_mismatched_if_match_is_412() {
    let addr = setup_server(&[], None).await;
    let offer = sdp_offer();
    let (status, headers, _) = http_call(
        addr,
        "POST",
        "/whep/live/stream",
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 201);
    let id = session_id(&headers);
    let (status, _, _) = http_call(
        addr,
        "PATCH",
        &format!("/whep/live/stream/{id}"),
        &[
            ("Content-Type", "application/trickle-ice-sdpfrag"),
            ("If-Match", "\"someone-else\""),
        ],
        Some("a=ice-ufrag:testufrag\r\n"),
    )
    .await;
    assert_eq!(status, 412, "If-Match mismatch must be rejected");
}

#[tokio::test]
async fn whep_trickle_ice_patch_is_204() {
    let addr = setup_server(&[], None).await;
    let offer = sdp_offer();
    let (status, headers, _) = http_call(
        addr,
        "POST",
        "/whep/live/stream",
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 201);
    let id = session_id(&headers);
    let (status, _, _) = http_call(
        addr,
        "PATCH",
        &format!("/whep/live/stream/{id}"),
        &[("Content-Type", "application/trickle-ice-sdpfrag")],
        Some(
            "a=ice-ufrag:testufrag\r\na=candidate:1 1 UDP 2130706431 127.0.0.1 50000 typ host\r\n",
        ),
    )
    .await;
    assert_eq!(status, 204, "a trickle-ICE update is a 204");
}

#[tokio::test]
async fn whep_renegotiation_patch_returns_answer() {
    let addr = setup_server(&[], None).await;
    let offer = sdp_offer();
    let (status, headers, _) = http_call(
        addr,
        "POST",
        "/whep/live/stream",
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 201);
    let id = session_id(&headers);
    let (status, headers, body) = http_call(
        addr,
        "PATCH",
        &format!("/whep/live/stream/{id}"),
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 200, "renegotiation PATCH failed: {body}");
    assert_eq!(
        header(&headers, "content-type").as_deref(),
        Some("application/sdp"),
        "renegotiation must answer with SDP"
    );
    assert!(body.contains("v=0"), "answer body must be SDP: {body}");
}

#[tokio::test]
async fn whep_ice_restart_patch_returns_answer() {
    let addr = setup_server(&[], None).await;
    let offer = sdp_offer();
    let (status, headers, _) = http_call(
        addr,
        "POST",
        "/whep/live/stream",
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 201);
    let id = session_id(&headers);
    // A new ufrag/pwd pair is an ICE restart: the server must answer a fresh
    // SDP (browsers do this on network change) instead of 4xx.
    let restart = offer
        .replace("a=ice-ufrag:testufrag", "a=ice-ufrag:restartufrag")
        .replace(
            "a=ice-pwd:testpassword12345678",
            "a=ice-pwd:restartpassword98765",
        );
    let (status, headers, body) = http_call(
        addr,
        "PATCH",
        &format!("/whep/live/stream/{id}"),
        &[("Content-Type", "application/sdp")],
        Some(&restart),
    )
    .await;
    assert_eq!(status, 200, "ICE restart PATCH failed: {body}");
    assert_eq!(
        header(&headers, "content-type").as_deref(),
        Some("application/sdp")
    );
    assert!(
        body.contains("a=ice-ufrag"),
        "answer must carry ICE credentials"
    );
}
#[tokio::test]
async fn whep_patch_with_unknown_content_type_is_415() {
    let addr = setup_server(&[], None).await;
    let offer = sdp_offer();
    let (status, headers, _) = http_call(
        addr,
        "POST",
        "/whep/live/stream",
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 201);
    let id = session_id(&headers);
    let (status, _, _) = http_call(
        addr,
        "PATCH",
        &format!("/whep/live/stream/{id}"),
        &[("Content-Type", "text/plain")],
        Some("hello"),
    )
    .await;
    assert_eq!(status, 415);
}

#[tokio::test]
async fn whep_delete_unknown_session_is_404() {
    let addr = setup_server(&[], None).await;
    let (status, _, _) =
        http_call(addr, "DELETE", "/whep/live/stream/not-a-session", &[], None).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn whip_delete_unknown_session_is_404() {
    let addr = setup_server(&[], None).await;
    let (status, _, _) =
        http_call(addr, "DELETE", "/whip/live/stream/not-a-session", &[], None).await;
    assert_eq!(
        status, 404,
        "WHIP must not report success for a session it never had"
    );
}

#[tokio::test]
async fn whep_post_without_sdp_content_type_is_415() {
    let addr = setup_server(&[], None).await;
    let offer = sdp_offer();
    let (status, _, _) = http_call(
        addr,
        "POST",
        "/whep/live/stream",
        &[("Content-Type", "text/plain")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 415);
}

/// WHIP reuses the RFC 8840 trickle flow: a candidate-only PATCH is a 204 and
/// the Content-Type (not body sniffing) decides offer renegotiation.
#[tokio::test]
async fn whip_trickle_patch_uses_content_type() {
    let addr = setup_server(&[], None).await;
    let offer = sdp_offer().replace("a=recvonly", "a=sendonly");
    let (status, headers, body) = http_call(
        addr,
        "POST",
        "/whip/live/stream",
        &[("Content-Type", "application/sdp")],
        Some(&offer),
    )
    .await;
    assert_eq!(status, 201, "WHIP POST failed: {body}");
    let id = session_id(&headers);
    let fragment =
        "a=ice-ufrag:testufrag\r\na=candidate:1 1 UDP 2130706431 127.0.0.1 50000 typ host\r\n";
    let (status, _, _) = http_call(
        addr,
        "PATCH",
        &format!("/whip/live/stream/{id}"),
        &[("Content-Type", "text/plain")],
        Some(fragment),
    )
    .await;
    assert_eq!(status, 415, "unknown PATCH Content-Type must be 415");
    let (status, _, _) = http_call(
        addr,
        "PATCH",
        &format!("/whip/live/stream/{id}"),
        &[("Content-Type", "application/trickle-ice-sdpfrag")],
        Some(fragment),
    )
    .await;
    assert_eq!(status, 204, "trickle-ice-sdpfrag PATCH must be 204");
}
