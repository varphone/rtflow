#![cfg(all(feature = "webrtc", feature = "http", feature = "server"))]

//! WHEP client data channel integration tests: controls, limits, policy,
//! dynamic channels and event-stream shutdown.

use rtflow::client::whep::{
    WhepClient, WhepClientOptions, WhepDataChannelErrorKind, WhepDataChannelEventKind,
    WhepDataChannelSpec, WhepDataChannelState,
};
use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::mount::{MountConfig, MountRegistry};
use rtflow::webrtc::{
    WebRtcConfig, create_webrtc_router,
    data_channel::{DataChannelConfig, DataChannelEventKind, DataChannelSpec},
};
use std::sync::Arc;
use std::time::Duration;

use crate::whep_client::{description, wait_client_event, wait_server_event};

#[tokio::test]
async fn whep_client_data_channel_controls_limits_and_close() {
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
            server_channels: vec![DataChannelSpec::new("server").with_protocol("rtflow.test")],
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

    let mut options = WhepClientOptions::default();
    options.data_channels = vec![WhepDataChannelSpec::new("client").with_protocol("rtflow.client")];
    options.max_data_channel_message_bytes = 8;
    options.max_data_channels = 4;
    let mut session = WhepClient::connect(format!("http://{addr}/whep/live/dc"), options)
        .await
        .expect("WHEP connect with data channels");
    let mut client_seen = Vec::new();
    let mut server_seen = Vec::new();
    let mut session_id = None;
    for label in ["client", "server"] {
        let event = wait_server_event(&mut server_events, &mut server_seen, |event| {
            event.label == label && matches!(event.kind, DataChannelEventKind::Open { .. })
        })
        .await;
        session_id = Some(event.session_id.clone());
    }
    let session_id = session_id.expect("server session id");
    for label in ["client", "server"] {
        wait_client_event(&mut session, &mut client_seen, |event| {
            event.label == label && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
        })
        .await;
    }

    let server_infos = handlers
        .sessions
        .data_channels(&session_id)
        .await
        .expect("server metadata");
    assert_eq!(server_infos.len(), 2);
    let server_client = server_infos
        .iter()
        .find(|info| info.label == "client")
        .expect("server client channel");
    assert_eq!(server_client.protocol, "rtflow.client");
    assert!(server_client.ordered);
    assert!(!server_client.negotiated);
    assert_eq!(server_client.state, rtflow::webrtc::DataChannelState::Open);
    let server_server = server_infos
        .iter()
        .find(|info| info.label == "server")
        .expect("server channel");
    let client_infos = session.data_channels().await;
    assert_eq!(client_infos.len(), 2);
    let client_channel = client_infos
        .iter()
        .find(|info| info.label == "client")
        .expect("client channel");
    assert_eq!(client_channel.protocol, "rtflow.client");
    assert_eq!(client_channel.state, WhepDataChannelState::Open);
    let server_on_client = client_infos
        .iter()
        .find(|info| info.label == "server")
        .expect("server channel on client");
    assert_eq!(server_on_client.protocol, "rtflow.test");
    assert!(server_on_client.ordered);

    assert!(matches!(
        session.send_data_channel_text("client", "123456789").await,
        Err(rtflow::Error::Limit(_))
    ));
    handlers
        .sessions
        .send_data_channel_text(&session_id, "client", "123456789")
        .await
        .unwrap();
    let error = wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Error(_))
    })
    .await;
    match error.kind {
        WhepDataChannelEventKind::Error(error) => {
            assert_eq!(error.kind, WhepDataChannelErrorKind::MessageTooLarge);
            assert!(error.message.contains("exceeds"));
        }
        other => panic!("unexpected client event: {other:?}"),
    }

    handlers
        .sessions
        .send_data_channel_text(&session_id, "client", "12345678")
        .await
        .unwrap();
    let boundary = wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Message(_))
    })
    .await;
    match boundary.kind {
        WhepDataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("12345678"));
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    session
        .send_data_channel_text_by_id(client_channel.channel_id, "abcdefgh")
        .await
        .unwrap();
    let server_boundary = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "client" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match server_boundary.kind {
        DataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("abcdefgh"));
        }
        other => panic!("unexpected server event: {other:?}"),
    }

    session
        .try_send_data_channel_text_by_id(client_channel.channel_id, "try")
        .await
        .unwrap();
    let try_message = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "client" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match try_message.kind {
        DataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("try"));
        }
        other => panic!("unexpected server event: {other:?}"),
    }
    handlers
        .sessions
        .try_send_data_channel_text_by_id(&session_id, server_client.channel_id, "stry")
        .await
        .unwrap();
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Message(_))
    })
    .await;

    session
        .set_data_channel_buffered_amount_low_threshold(client_channel.channel_id, 512)
        .await
        .unwrap();
    session
        .set_data_channel_buffered_amount_high_threshold(client_channel.channel_id, 4096)
        .await
        .unwrap();
    let _ = session
        .data_channel_outstanding_bytes(client_channel.channel_id)
        .await
        .unwrap();
    handlers
        .sessions
        .set_data_channel_buffered_amount_low_threshold(&session_id, server_server.channel_id, 512)
        .await
        .unwrap();
    handlers
        .sessions
        .set_data_channel_buffered_amount_high_threshold(
            &session_id,
            server_server.channel_id,
            4096,
        )
        .await
        .unwrap();
    let _ = handlers
        .sessions
        .data_channel_outstanding_bytes(&session_id, server_server.channel_id)
        .await
        .unwrap();

    session
        .close_data_channel(client_channel.channel_id)
        .await
        .unwrap();
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Closed)
    })
    .await;
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "client" && matches!(event.kind, DataChannelEventKind::Closed)
    })
    .await;
    assert!(
        !session
            .data_channel_labels()
            .contains(&"client".to_string())
    );
    assert!(matches!(
        session
            .wait_data_channel_open("client", Duration::from_millis(500))
            .await,
        Err(rtflow::Error::Closed)
    ));
    handlers
        .sessions
        .close_data_channel(&session_id, server_server.channel_id)
        .await
        .unwrap();
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "server" && matches!(event.kind, DataChannelEventKind::Closed)
    })
    .await;
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "server" && matches!(event.kind, WhepDataChannelEventKind::Closed)
    })
    .await;
    assert!(session.data_channel_labels().is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn whep_client_rejects_remote_channel_over_limit_and_when_disabled() {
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
            server_channels: vec![DataChannelSpec::new("server")],
            ..DataChannelConfig::default()
        },
        ..WebRtcConfig::default()
    };
    let handlers = create_webrtc_router(config.clone(), mounts.clone());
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
    options.max_data_channels = 1;
    let mut session = WhepClient::connect(format!("http://{addr}/whep/live/dc"), options)
        .await
        .expect("WHEP connect with limit");
    let mut client_seen = Vec::new();
    let mut server_seen = Vec::new();
    let mut session_id = None;
    for label in ["client", "server"] {
        let event = wait_server_event(&mut server_events, &mut server_seen, |event| {
            event.label == label && matches!(event.kind, DataChannelEventKind::Open { .. })
        })
        .await;
        session_id = Some(event.session_id.clone());
    }
    let _session_id = session_id.expect("server session id");
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;
    let error = wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "server" && matches!(event.kind, WhepDataChannelEventKind::Error(_))
    })
    .await;
    match error.kind {
        WhepDataChannelEventKind::Error(error) => {
            assert_eq!(error.kind, WhepDataChannelErrorKind::ChannelLimit);
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "server" && matches!(event.kind, DataChannelEventKind::Closed)
    })
    .await;
    assert_eq!(session.data_channel_labels(), vec!["client".to_string()]);
    session.close().await.unwrap();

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
    let mut options = WhepClientOptions::default();
    options.data_channels = vec![WhepDataChannelSpec::new("client")];
    options.accept_remote_data_channels = false;
    options.max_data_channels = 4;
    let mut session = WhepClient::connect(format!("http://{addr}/whep/live/dc"), options)
        .await
        .expect("WHEP connect without remote channels");
    let mut client_seen = Vec::new();
    let mut server_seen = Vec::new();
    for label in ["client", "server"] {
        wait_server_event(&mut server_events, &mut server_seen, |event| {
            event.label == label && matches!(event.kind, DataChannelEventKind::Open { .. })
        })
        .await;
    }
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "client" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "server" && matches!(event.kind, DataChannelEventKind::Closed)
    })
    .await;
    assert_eq!(session.data_channel_labels(), vec!["client".to_string()]);
    let leftover = session
        .next_data_channel_event_timeout(Duration::from_millis(100))
        .await;
    if let Some(event) = leftover {
        assert!(
            event.label == "client"
                && matches!(
                    event.kind,
                    WhepDataChannelEventKind::BufferedAmountLow { .. }
                        | WhepDataChannelEventKind::BufferedAmountHigh { .. }
                ),
            "unexpected leftover event: {event:?}"
        );
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn whep_client_dynamic_channels_and_stream_end() {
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

    let dynamic_server_id = handlers
        .sessions
        .create_data_channel(&session_id, DataChannelSpec::new("dyn-server"))
        .await
        .expect("dynamic server channel");
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "dyn-server" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "dyn-server" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;

    let dynamic_client_id = session
        .create_data_channel(WhepDataChannelSpec::new("dyn-client"))
        .await
        .expect("dynamic client channel");
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "dyn-client" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "dyn-client" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;

    handlers
        .sessions
        .send_data_channel_text_by_id(&session_id, dynamic_server_id, "srv-dyn")
        .await
        .unwrap();
    let srv = wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "dyn-server" && matches!(event.kind, WhepDataChannelEventKind::Message(_))
    })
    .await;
    match srv.kind {
        WhepDataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("srv-dyn"));
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    session
        .send_data_channel_text_by_id(dynamic_client_id, "cli-dyn")
        .await
        .unwrap();
    let cli = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "dyn-client" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match cli.kind {
        DataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("cli-dyn"));
        }
        other => panic!("unexpected server event: {other:?}"),
    }
    assert_eq!(
        handlers
            .sessions
            .data_channels(&session_id)
            .await
            .unwrap()
            .len(),
        3
    );
    assert_eq!(session.data_channels().await.len(), 3);

    assert!(
        handlers
            .sessions
            .remove_session(&session_id)
            .await
            .is_some()
    );
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "dyn-client" && matches!(event.kind, DataChannelEventKind::Closed)
    })
    .await;
    let mut saw_closed = false;
    tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(event) = session.next_data_channel_event().await {
            if matches!(event.kind, WhepDataChannelEventKind::Closed) {
                saw_closed = true;
            }
        }
    })
    .await
    .expect("client data channel event stream must end after transport closes");
    assert!(
        saw_closed,
        "closing transport must deliver Closed events first"
    );
    assert!(session.data_channel_stream_closed());
    let _ = session.close().await;
}

#[tokio::test]
async fn whep_client_negotiated_data_channel() {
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
            server_channels: vec![
                DataChannelSpec::new("neg")
                    .with_protocol("rtflow.neg")
                    .with_negotiated(2),
            ],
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
    let mut options = WhepClientOptions::default();
    options.data_channels = vec![
        WhepDataChannelSpec::new("neg")
            .with_protocol("rtflow.neg")
            .with_negotiated(2),
    ];
    let mut session = WhepClient::connect(format!("http://{addr}/whep/live/dc"), options)
        .await
        .expect("WHEP connect negotiated");
    let mut client_seen = Vec::new();
    let mut server_seen = Vec::new();
    let opened = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "neg" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "neg" && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;
    let session_id = opened.session_id;
    let server_infos = handlers.sessions.data_channels(&session_id).await.unwrap();
    let server_info = server_infos
        .iter()
        .find(|info| info.label == "neg")
        .expect("server negotiated channel");
    assert!(server_info.negotiated);
    assert_eq!(server_info.protocol, "rtflow.neg");
    let client_infos = session.data_channels().await;
    let client_info = client_infos
        .iter()
        .find(|info| info.label == "neg")
        .expect("client negotiated channel");
    assert!(client_info.negotiated);
    assert_eq!(client_info.protocol, "rtflow.neg");
    session
        .send_data_channel_text_by_id(client_info.channel_id, "neg-hello")
        .await
        .unwrap();
    let server_message = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "neg" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match server_message.kind {
        DataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("neg-hello"));
        }
        other => panic!("unexpected server event: {other:?}"),
    }
    handlers
        .sessions
        .send_data_channel_text_by_id(&session_id, server_info.channel_id, "neg-reply")
        .await
        .unwrap();
    let client_message = wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == "neg" && matches!(event.kind, WhepDataChannelEventKind::Message(_))
    })
    .await;
    match client_message.kind {
        WhepDataChannelEventKind::Message(message) => {
            assert_eq!(message.text().as_deref(), Some("neg-reply"));
        }
        other => panic!("unexpected client event: {other:?}"),
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn whep_server_data_channel_limit_reports_structured_error() {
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
            max_channels_per_session: 1,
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
    let mut options = WhepClientOptions::default();
    options.data_channels = vec![WhepDataChannelSpec::new("a"), WhepDataChannelSpec::new("b")];
    let mut session = WhepClient::connect(format!("http://{addr}/whep/live/dc"), options)
        .await
        .expect("WHEP connect with two client channels");
    let mut client_seen = Vec::new();
    let mut server_seen = Vec::new();
    let mut accepted_label: Option<String> = None;
    let mut rejected_label: Option<String> = None;
    let mut rejected_kind = None;
    let mut session_id = None;
    while accepted_label.is_none() || rejected_label.is_none() {
        let event = wait_server_event(&mut server_events, &mut server_seen, |event| {
            matches!(event.kind, DataChannelEventKind::Open { .. })
                || matches!(event.kind, DataChannelEventKind::Error(_))
        })
        .await;
        session_id = Some(event.session_id.clone());
        match event.kind {
            DataChannelEventKind::Open { .. } => accepted_label = Some(event.label),
            DataChannelEventKind::Error(error) => {
                rejected_label = Some(event.label);
                rejected_kind = Some(error.kind);
            }
            _ => {}
        }
    }
    let session_id = session_id.expect("server session id");
    let accepted_label = accepted_label.expect("accepted label");
    let rejected_label = rejected_label.expect("rejected label");
    assert_ne!(accepted_label, rejected_label);
    assert_eq!(
        rejected_kind,
        Some(rtflow::webrtc::DataChannelErrorKind::ChannelLimit)
    );
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == accepted_label && matches!(event.kind, WhepDataChannelEventKind::Open { .. })
    })
    .await;
    wait_client_event(&mut session, &mut client_seen, |event| {
        event.label == rejected_label && matches!(event.kind, WhepDataChannelEventKind::Closed)
    })
    .await;
    let labels: Vec<String> = handlers
        .sessions
        .data_channels(&session_id)
        .await
        .unwrap()
        .into_iter()
        .map(|info| info.label)
        .collect();
    assert_eq!(labels, vec![accepted_label.clone()]);
    assert_eq!(session.data_channel_labels(), vec![accepted_label]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn whep_client_data_channel_options_validation_and_sctp_prerequisite() {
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
    let handlers = create_webrtc_router(WebRtcConfig::default(), mounts.clone());
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    for method in [Method::Post, Method::Patch, Method::Delete] {
        http.add_route(method, "/whep/*", handlers.whep.clone())
            .await;
    }
    http.run().await.unwrap();
    let session = WhepClient::connect(
        format!("http://{addr}/whep/live/dc"),
        WhepClientOptions::default(),
    )
    .await
    .expect("WHEP connect without data channels");
    let error = session
        .create_data_channel(WhepDataChannelSpec::new("late"))
        .await
        .expect_err("dynamic channel needs negotiated SCTP");
    assert!(matches!(error, rtflow::Error::Unsupported(_)));
    session.close().await.unwrap();
}
