#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! WHEP client data channel bootstrap and dynamic creation tests.

use rtflow::client::whep::{
    WhepClient, WhepClientOptions, WhepDataChannelEventKind, WhepDataChannelSpec,
};
use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::mount::{MountConfig, MountRegistry};
use rtflow::webrtc::{
    WebRtcConfig, create_webrtc_router,
    data_channel::{DataChannelConfig, DataChannelEventKind, DataChannelSpec},
};
use std::sync::Arc;

use crate::whep_client::{description, wait_client_event, wait_server_event};

#[tokio::test]
async fn whep_client_data_channel_bootstrap_and_dynamic_channel() {
    let mut bad = WhepDataChannelSpec::new("bad");
    bad.max_retransmits = Some(1);
    bad.max_packet_life_time = Some(10);
    let mut options = WhepClientOptions::default();
    options.data_channels = vec![bad];
    assert!(matches!(
        options.validate(),
        Err(rtflow::Error::InvalidConfig(_))
    ));
    let error = WhepClient::connect("http://127.0.0.1:1/whep/live/x", options)
        .await
        .err()
        .expect("invalid options must fail before network");
    assert!(matches!(error, rtflow::Error::InvalidConfig(_)));
    let mut options = WhepClientOptions::default();
    options.max_data_channels = 1;
    options.data_channels = vec![WhepDataChannelSpec::new("a"), WhepDataChannelSpec::new("b")];
    assert!(matches!(
        options.validate(),
        Err(rtflow::Error::InvalidConfig(_))
    ));

    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/dc"),
            MountConfig::Local {
                description: description(),
            },
        )
        .unwrap();
    let config = WebRtcConfig {
        data_channels: DataChannelConfig {
            server_channels: vec![DataChannelSpec::new("server-late").with_protocol("rtflow.late")],
            ..DataChannelConfig::default()
        },
        ..WebRtcConfig::default()
    };
    let handlers = create_webrtc_router(config, mounts.clone());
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
    let mut session = WhepClient::connect(
        format!("http://{addr}/whep/live/dc"),
        WhepClientOptions::default(),
    )
    .await
    .expect("WHEP connect without explicit data channels");
    let mut client_seen = Vec::new();
    let mut server_seen = Vec::new();
    let opened = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "server-late" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    let session_id = opened.session_id;
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "server-late" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;
    assert_eq!(
        session.data_channel_labels(),
        vec!["server-late".to_string()],
        "internal bootstrap channel must not be exposed"
    );

    let late_id = session
        .create_data_channel(WhepDataChannelSpec::new("late").with_protocol("rtflow.late"))
        .await
        .expect("dynamic channel opens over pre-negotiated SCTP");
    let late_open = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "late" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    assert_eq!(late_open.session_id, session_id);
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "late" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;
    let infos = session.data_channels().await;
    assert_eq!(infos.len(), 2);
    assert_eq!(
        infos
            .iter()
            .find(|info| info.label == "late")
            .expect("late metadata")
            .protocol,
        "rtflow.late"
    );
    session
        .send_data_channel_text_by_id(late_id, "late-hi")
        .await
        .unwrap();
    let late_message = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "late" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match late_message.kind {
        DataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("late-hi"));
        }
        other => panic!("unexpected server event: {other:?}"),
    }
    handlers
        .sessions
        .send_data_channel_text(&session_id, "server-late", "srv-hi")
        .await
        .unwrap();
    let srv_message = wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "server-late" && matches!(event.kind, WhepDataChannelEventKind::Message(_))
    })
    .await;
    match srv_message.kind {
        WhepDataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("srv-hi"));
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    session.close().await.unwrap();

    // Explicit opt-out: no SCTP in the offer, so dynamic creation is unsupported.
    let mut no_sctp = WhepClientOptions::default();
    no_sctp.pre_negotiate_data_channels = false;
    let no_sctp_session = WhepClient::connect(format!("http://{addr}/whep/live/dc"), no_sctp)
        .await
        .expect("WHEP connect without data channel transport");
    let error = no_sctp_session
        .create_data_channel(WhepDataChannelSpec::new("late-2"))
        .await
        .expect_err("no SCTP negotiated");
    assert!(matches!(error, rtflow::Error::Unsupported(_)));
    no_sctp_session.close().await.unwrap();
}
