#![cfg(feature = "rtsp-client")]

//! RTSP client entry-point regressions: URL credentials and Auto fallback when
//! the caller supplies the SDP (no DESCRIBE).

use rtflow::client::{ClientOptions, RtspClient};
use rtflow::rtsp::Method;
use rtflow::transport::UpstreamTransport;
use rtflow_testkit::{RawRtspServer, ServerReply, describe_reply, reply, with_header};
use std::time::Duration;

#[tokio::test]
async fn describe_uses_url_credentials_and_strips_userinfo() {
    let media = rtflow_testkit::description("creds", &[rtflow::Codec::H264]);
    let reply_media = media.clone();
    let server = RawRtspServer::start(Box::new(move |request| match request.method {
        Method::Describe => ServerReply::Response(describe_reply(request, &reply_media)),
        _ => ServerReply::Response(reply(request, 200, "OK")),
    }))
    .await;
    let url = format!("rtsp://alice:secret@{}/live", server.address());
    let description = RtspClient::describe(
        url,
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .build()
            .unwrap(),
    )
    .await
    .expect("describe succeeds");
    assert_eq!(description.tracks.len(), 1);

    let requests = server.requests().await;
    let describe = requests
        .iter()
        .find(|request| request.method == Method::Describe)
        .expect("DESCRIBE recorded");
    assert!(
        !describe.uri.contains("secret") && !describe.uri.contains("alice"),
        "userinfo must not leak into the request URI: {}",
        describe.uri
    );
    let authorization = describe
        .headers
        .get("authorization")
        .expect("URL userinfo becomes an Authorization header");
    assert!(authorization.starts_with("Basic "), "{authorization}");
}

#[tokio::test]
async fn connect_with_description_auto_falls_back_to_tcp_setup() {
    let server = RawRtspServer::start(Box::new(move |request| match request.method {
        Method::Setup => {
            let transport = request
                .headers
                .get("transport")
                .cloned()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if transport.contains("interleaved") || transport.contains("tcp") {
                ServerReply::Response(with_header(
                    with_header(reply(request, 200, "OK"), "session", "sess-1"),
                    "transport",
                    "RTP/AVP/TCP;unicast;interleaved=0-1",
                ))
            } else {
                ServerReply::Response(reply(request, 461, "Unsupported Transport"))
            }
        }
        Method::Play | Method::Teardown => {
            ServerReply::Response(with_header(reply(request, 200, "OK"), "session", "sess-1"))
        }
        _ => ServerReply::Response(reply(request, 200, "OK")),
    }))
    .await;
    let media = rtflow_testkit::description("auto", &[rtflow::Codec::H264]);
    let session = tokio::time::timeout(
        Duration::from_secs(5),
        RtspClient::connect_with_description(
            server.url("/live"),
            media,
            ClientOptions::builder()
                .transport(UpstreamTransport::Auto)
                .build()
                .unwrap(),
        ),
    )
    .await
    .expect("connect timed out")
    .expect("Auto falls back to TCP SETUP");
    let requests = server.requests().await;
    let setups: Vec<_> = requests
        .iter()
        .filter(|request| request.method == Method::Setup)
        .collect();
    assert_eq!(setups.len(), 2, "UDP attempt then TCP fallback");
    assert!(
        setups[0]
            .headers
            .get("transport")
            .is_some_and(|value| value.to_ascii_lowercase().contains("rtp/avp;")),
        "first SETUP should be the UDP attempt"
    );
    assert!(
        setups[1]
            .headers
            .get("transport")
            .is_some_and(|value| value.to_ascii_lowercase().contains("tcp")),
        "second SETUP should be interleaved"
    );
    session.teardown().await.expect("teardown");
}
