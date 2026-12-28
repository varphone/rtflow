#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! WHEP client post-connect SDP renegotiation and ICE restart tests.

use rtflow::client::whep::{
    WhepClient, WhepClientOptions, WhepDataChannelEventKind, WhepDataChannelSpec,
};
use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::mount::{MountConfig, MountRegistry};
use rtflow::webrtc::{WebRtcConfig, create_webrtc_router, data_channel::DataChannelEventKind};
use std::sync::Arc;

use crate::whep_client::{description, wait_client_event, wait_server_event};

#[tokio::test]
async fn whep_client_renegotiate_and_restart_ice_keep_data_channel() {
    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/dc"),
            MountConfig::Local {
                description: description(),
            },
        )
        .unwrap();
    let handlers = create_webrtc_router(WebRtcConfig::default(), mounts.clone());
    let mut server_events = handlers.sessions.subscribe_data_channels();
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    for method in [Method::Post, Method::Patch, Method::Delete] {
        http.add_route(method, "/whep/*", handlers.whep.clone())
            .await;
    }
    http.run().await.unwrap();
    let mut options = WhepClientOptions::default();
    options.data_channels = vec![WhepDataChannelSpec::new("client")];
    let mut session = WhepClient::connect(format!("http://{addr}/whep/live/dc"), options)
        .await
        .expect("WHEP connect");
    let mut client_seen = Vec::new();
    let mut server_seen = Vec::new();
    let opened = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "client" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    let session_id = opened.session_id;
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;

    session
        .send_data_channel_text("client", "before")
        .await
        .unwrap();
    let msg = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "client" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match msg.kind {
        DataChannelEventKind::Message(msg) => assert_eq!(msg.text().as_deref(), Some("before")),
        other => panic!("unexpected server event: {other:?}"),
    }

    session.renegotiate().await.expect("renegotiate");
    session
        .send_data_channel_text("client", "after-renegotiate")
        .await
        .unwrap();
    let msg = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "client" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match msg.kind {
        DataChannelEventKind::Message(msg) => {
            assert_eq!(msg.text().as_deref(), Some("after-renegotiate"));
        }
        other => panic!("unexpected server event: {other:?}"),
    }

    session.restart_ice().await.expect("restart ICE");
    session
        .send_data_channel_text("client", "after-restart-ice")
        .await
        .unwrap();
    let msg = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "client" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match msg.kind {
        DataChannelEventKind::Message(msg) => {
            assert_eq!(msg.text().as_deref(), Some("after-restart-ice"));
        }
        other => panic!("unexpected server event: {other:?}"),
    }
    handlers
        .sessions
        .send_data_channel_text(&session_id, "client", "server-after-restart")
        .await
        .unwrap();
    let reply = wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Message(_))
    })
    .await;
    match reply.kind {
        WhepDataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("server-after-restart"));
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    assert!(
        !session.data_channel_labels().is_empty(),
        "data channel must remain registered across ICE restart"
    );
    session.close().await.unwrap();
}
