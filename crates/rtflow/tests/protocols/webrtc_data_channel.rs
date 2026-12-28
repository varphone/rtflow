#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! WebRTC data channel end-to-end: a real peer connection exchanges SCTP
//! messages with the WHIP/WHEP handlers over ICE/DTLS on loopback UDP.

use std::sync::Arc;
use std::time::Duration;

use rtflow::http::{HttpConfig, HttpServer, Method};
use rtflow::media::{Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::mount::{MountConfig, MountRegistry};
use rtflow::webrtc::data_channel::{
    DataChannelConfig, DataChannelEvent, DataChannelEventKind, DataChannelSpec,
};
use rtflow::webrtc::{WebRtcConfig, create_webrtc_router};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::time::timeout;
use webrtc::data_channel::{DataChannel, DataChannelEvent as UpstreamDcEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceGatheringState, RTCPeerConnectionIceEvent, RTCPeerConnectionState, RTCSessionDescription,
};

#[derive(Clone, Debug)]
enum BrowserDcEvent {
    Open { label: String },
    Text { label: String, text: String },
    Binary { label: String, data: Vec<u8> },
    Closed,
}

#[derive(Clone)]
struct BrowserHandler {
    candidates: Arc<Mutex<Vec<String>>>,
    gathered: Arc<Notify>,
    gathered_flag: Arc<std::sync::atomic::AtomicBool>,
    connected: Arc<Notify>,
    connected_flag: Arc<std::sync::atomic::AtomicBool>,
    dc_events: mpsc::UnboundedSender<BrowserDcEvent>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for BrowserHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            self.candidates
                .lock()
                .await
                .push(format!("a={}", init.candidate));
        }
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.gathered_flag
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.gathered.notify_waiters();
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if state == RTCPeerConnectionState::Connected {
            self.connected_flag
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.connected.notify_waiters();
        }
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        let sender = self.dc_events.clone();
        tokio::spawn(async move {
            poll_channel(channel, sender).await;
        });
    }
}

async fn poll_channel(
    channel: Arc<dyn DataChannel>,
    sender: mpsc::UnboundedSender<BrowserDcEvent>,
) {
    let label = channel.label().await.unwrap_or_default();
    while let Some(event) = channel.poll().await {
        let event = match event {
            UpstreamDcEvent::OnOpen => BrowserDcEvent::Open {
                label: label.clone(),
            },
            UpstreamDcEvent::OnMessage(message) => {
                if message.is_string {
                    BrowserDcEvent::Text {
                        label: label.clone(),
                        text: String::from_utf8_lossy(&message.data).into_owned(),
                    }
                } else {
                    BrowserDcEvent::Binary {
                        label: label.clone(),
                        data: message.data.to_vec(),
                    }
                }
            }
            UpstreamDcEvent::OnClose => {
                let _ = sender.send(BrowserDcEvent::Closed);
                return;
            }
            _ => continue,
        };
        if sender.send(event).is_err() {
            return;
        }
    }
}

async fn wait_flag(notify: &Notify, flag: &std::sync::atomic::AtomicBool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if flag.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "timed out waiting for {what}");
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if flag.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let _ = timeout(left, notified).await;
    }
}

async fn http_post(addr: std::net::SocketAddr, path: &str, body: &str) -> (u16, String, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Content-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    (status, head.to_string(), body.to_string())
}

async fn wait_server_event<F>(
    rx: &mut tokio::sync::broadcast::Receiver<DataChannelEvent>,
    seen: &mut Vec<DataChannelEvent>,
    mut matches: F,
) -> DataChannelEvent
where
    F: FnMut(&DataChannelEvent) -> bool,
{
    if let Some(pos) = seen.iter().position(&mut matches) {
        return seen.remove(pos);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for server data channel event"
        );
        match timeout(left, rx.recv())
            .await
            .expect("server event timeout")
        {
            Ok(event) if matches(&event) => return event,
            Ok(event) => seen.push(event),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(error) => panic!("server event stream failed: {error}"),
        }
    }
}

async fn wait_browser_event<F>(
    rx: &mut mpsc::UnboundedReceiver<BrowserDcEvent>,
    seen: &mut Vec<BrowserDcEvent>,
    mut matches: F,
) -> BrowserDcEvent
where
    F: FnMut(&BrowserDcEvent) -> bool,
{
    if let Some(pos) = seen.iter().position(&mut matches) {
        return seen.remove(pos);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for browser data channel event"
        );
        let event = timeout(left, rx.recv())
            .await
            .expect("browser event timeout")
            .expect("browser channel closed");
        if matches(&event) {
            return event;
        }
        seen.push(event);
    }
}

fn h264_description() -> MediaDescription {
    MediaDescription {
        session_name: Arc::from("data-channel"),
        tracks: vec![TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Video,
            codec: Codec::H264,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: None,
            control: Arc::from("trackID=0"),
            crypto: None,
            width: Some(640),
            height: Some(360),
            frame_rate: Some((30, 1)),
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
        connection: None,
    }
}

#[tokio::test]
async fn whip_data_channel_bidirectional_and_server_initiated() {
    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/dc"),
            MountConfig::Publisher {
                description: h264_description(),
                allow_replace_after_disconnect: true,
            },
        )
        .unwrap();
    let config = WebRtcConfig {
        data_channels: DataChannelConfig {
            max_message_bytes: 16,
            server_channels: vec![DataChannelSpec::new("server").with_protocol("rtflow.control")],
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
    http.add_route(Method::Post, "/whip/live/dc", handlers.whip)
        .await;
    http.run().await.unwrap();

    let (dc_events_tx, mut dc_events_rx) = mpsc::unbounded_channel();
    let handler = BrowserHandler {
        candidates: Arc::new(Mutex::new(Vec::new())),
        gathered: Arc::new(Notify::new()),
        gathered_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        connected: Arc::new(Notify::new()),
        connected_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        dc_events: dc_events_tx.clone(),
    };
    let mut media_engine = webrtc::peer_connection::MediaEngine::default();
    media_engine.register_default_codecs().unwrap();
    let browser: Arc<dyn PeerConnection> = Arc::new(
        PeerConnectionBuilder::new()
            .with_configuration(RTCConfigurationBuilder::default().build())
            .with_media_engine(media_engine)
            .with_handler(Arc::new(handler.clone()))
            .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
            .build()
            .await
            .unwrap(),
    );
    let control = browser.create_data_channel("control", None).await.unwrap();
    {
        let channel = control.clone();
        let sender = dc_events_tx.clone();
        tokio::spawn(async move { poll_channel(channel, sender).await });
    }
    let offer = browser.create_offer(None).await.unwrap();
    browser.set_local_description(offer.clone()).await.unwrap();
    wait_flag(
        &handler.gathered,
        &handler.gathered_flag,
        "browser ICE gathering",
    )
    .await;
    let mut offer_sdp = offer.sdp.clone();
    if !offer_sdp.contains("a=candidate") {
        for line in handler.candidates.lock().await.iter() {
            offer_sdp.push_str("\r\n");
            offer_sdp.push_str(line);
            offer_sdp.push_str("\r\n");
        }
    }
    let (status, headers, answer) = http_post(addr, "/whip/live/dc", &offer_sdp).await;
    assert_eq!(status, 201, "WHIP POST failed: {answer} headers={headers}");
    assert!(
        answer.contains("m=application"),
        "answer lacks application section: {answer}"
    );
    browser
        .set_remote_description(RTCSessionDescription::answer(answer).unwrap())
        .await
        .unwrap();
    wait_flag(
        &handler.connected,
        &handler.connected_flag,
        "browser connected",
    )
    .await;

    // Browser -> server text.
    let mut browser_seen = Vec::new();
    let mut server_seen = Vec::new();
    wait_browser_event(
        &mut dc_events_rx,
        &mut browser_seen,
        |event| matches!(event, BrowserDcEvent::Open { label } if label == "control"),
    )
    .await;
    let opened = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "control" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    assert_eq!(opened.mount, "/live/dc");
    let session_id = opened.session_id.clone();
    let mut labels = handlers
        .sessions
        .data_channel_labels(&session_id)
        .await
        .expect("session labels");
    labels.sort();
    assert_eq!(labels, vec!["control".to_string(), "server".to_string()]);

    control.send_text("hello").await.unwrap();
    let message = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "control" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match message.kind {
        DataChannelEventKind::Message(msg) => {
            assert!(msg.is_string);
            assert_eq!(msg.text().as_deref(), Some("hello"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Server -> browser text and binary.
    handlers
        .sessions
        .send_data_channel_text(&session_id, "control", "world")
        .await
        .unwrap();
    let reply = wait_browser_event(
        &mut dc_events_rx,
        &mut browser_seen,
        |event| matches!(event, BrowserDcEvent::Text { label, .. } if label == "control"),
    )
    .await;
    assert!(matches!(reply, BrowserDcEvent::Text { ref text, .. } if text == "world"));
    handlers
        .sessions
        .send_data_channel_binary(&session_id, "control", &[1, 2, 3, 4])
        .await
        .unwrap();
    let binary = wait_browser_event(
        &mut dc_events_rx,
        &mut browser_seen,
        |event| matches!(event, BrowserDcEvent::Binary { label, .. } if label == "control"),
    )
    .await;
    assert!(matches!(binary, BrowserDcEvent::Binary { ref data, .. } if data == &[1, 2, 3, 4]));

    // Server-created channel arrives on the browser side and carries traffic.
    wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "server" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    wait_browser_event(
        &mut dc_events_rx,
        &mut browser_seen,
        |event| matches!(event, BrowserDcEvent::Open { label } if label == "server"),
    )
    .await;
    handlers
        .sessions
        .send_data_channel_text(&session_id, "server", "from-server")
        .await
        .unwrap();
    let server_message = wait_browser_event(
        &mut dc_events_rx,
        &mut browser_seen,
        |event| matches!(event, BrowserDcEvent::Text { label, .. } if label == "server"),
    )
    .await;
    assert!(
        matches!(server_message, BrowserDcEvent::Text { ref text, .. } if text == "from-server"),
        "unexpected server-channel message: {server_message:?}"
    );

    // Oversized inbound is dropped and reported; oversized outbound is refused.
    control
        .send_text("this message is far too long")
        .await
        .unwrap();
    let oversized = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "control" && matches!(event.kind, DataChannelEventKind::Error(_))
    })
    .await;
    assert!(matches!(oversized.kind, DataChannelEventKind::Error(_)));
    let refused = handlers
        .sessions
        .send_data_channel_text(&session_id, "control", "this is also too long")
        .await;
    assert!(
        matches!(refused, Err(rtflow::Error::Limit(_))),
        "got {refused:?}"
    );

    let _ = browser.close().await;
}

#[tokio::test]
async fn whep_data_channel_bidirectional() {
    use rtflow::media::AccessUnit;
    let mounts = Arc::new(MountRegistry::new(10));
    mounts
        .register(
            Arc::from("/live/whep-dc"),
            MountConfig::Local {
                description: h264_description(),
            },
        )
        .unwrap();
    let handlers = create_webrtc_router(WebRtcConfig::default(), mounts.clone());
    let mut server_events = handlers.sessions.subscribe_data_channels();
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = http.local_addr();
    http.add_route(Method::Post, "/whep/live/whep-dc", handlers.whep)
        .await;
    http.run().await.unwrap();

    let (dc_events_tx, mut dc_events_rx) = mpsc::unbounded_channel();
    let handler = BrowserHandler {
        candidates: Arc::new(Mutex::new(Vec::new())),
        gathered: Arc::new(Notify::new()),
        gathered_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        connected: Arc::new(Notify::new()),
        connected_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        dc_events: dc_events_tx.clone(),
    };
    let mut media_engine = webrtc::peer_connection::MediaEngine::default();
    media_engine.register_default_codecs().unwrap();
    let browser: Arc<dyn PeerConnection> = Arc::new(
        PeerConnectionBuilder::new()
            .with_configuration(RTCConfigurationBuilder::default().build())
            .with_media_engine(media_engine)
            .with_handler(Arc::new(handler.clone()))
            .with_udp_addrs(vec!["127.0.0.1:0".to_string()])
            .build()
            .await
            .unwrap(),
    );
    let control = browser.create_data_channel("control", None).await.unwrap();
    {
        let channel = control.clone();
        let sender = dc_events_tx.clone();
        tokio::spawn(async move { poll_channel(channel, sender).await });
    }
    browser
        .add_transceiver_from_kind(
            rtc::rtp_transceiver::rtp_sender::RtpCodecKind::Video,
            Some(rtc::rtp_transceiver::RTCRtpTransceiverInit {
                direction: rtc::rtp_transceiver::RTCRtpTransceiverDirection::Recvonly,
                streams: vec![],
                send_encodings: vec![],
            }),
        )
        .await
        .unwrap();
    let offer = browser.create_offer(None).await.unwrap();
    browser.set_local_description(offer.clone()).await.unwrap();
    wait_flag(
        &handler.gathered,
        &handler.gathered_flag,
        "browser ICE gathering",
    )
    .await;
    let mut offer_sdp = offer.sdp.clone();
    if !offer_sdp.contains("a=candidate") {
        for line in handler.candidates.lock().await.iter() {
            offer_sdp.push_str("\r\n");
            offer_sdp.push_str(line);
            offer_sdp.push_str("\r\n");
        }
    }
    let (status, headers, answer) = http_post(addr, "/whep/live/whep-dc", &offer_sdp).await;
    assert_eq!(status, 201, "WHEP POST failed: {answer} headers={headers}");
    let answer_sdp = answer.clone();
    browser
        .set_remote_description(RTCSessionDescription::answer(answer).unwrap())
        .await
        .unwrap();
    let mut section = 0u16;
    let mut mid: Option<String> = None;
    for line in answer_sdp.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("m=") {
            section += 1;
            mid = None;
        } else if let Some(m) = line.strip_prefix("a=mid:") {
            mid = Some(m.trim().to_string());
        } else if let Some(c) = line.strip_prefix("a=candidate:") {
            let init = webrtc::peer_connection::RTCIceCandidateInit {
                candidate: format!("candidate:{c}"),
                sdp_mid: mid.clone(),
                sdp_mline_index: Some(section),
                username_fragment: None,
                url: None,
            };
            let _ = browser.add_ice_candidate(init).await;
        }
    }
    wait_flag(
        &handler.connected,
        &handler.connected_flag,
        "browser connected",
    )
    .await;

    let mut browser_seen = Vec::new();
    let mut server_seen = Vec::new();
    wait_browser_event(
        &mut dc_events_rx,
        &mut browser_seen,
        |event| matches!(event, BrowserDcEvent::Open { label } if label == "control"),
    )
    .await;
    let opened = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "control" && matches!(event.kind, DataChannelEventKind::Open { .. })
    })
    .await;
    assert_eq!(
        opened.session_type,
        rtflow::webrtc::session::SessionType::Play
    );
    let session_id = opened.session_id.clone();

    control.send_text("hello whep").await.unwrap();
    let message = wait_server_event(&mut server_events, &mut server_seen, |event| {
        event.label == "control" && matches!(event.kind, DataChannelEventKind::Message(_))
    })
    .await;
    match message.kind {
        DataChannelEventKind::Message(msg) => {
            assert!(msg.is_string);
            assert_eq!(msg.text().as_deref(), Some("hello whep"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
    handlers
        .sessions
        .send_data_channel_text(&session_id, "control", "whep reply")
        .await
        .unwrap();
    let reply = wait_browser_event(
        &mut dc_events_rx,
        &mut browser_seen,
        |event| matches!(event, BrowserDcEvent::Text { label, .. } if label == "control"),
    )
    .await;
    assert!(matches!(reply, BrowserDcEvent::Text { ref text, .. } if text == "whep reply"));

    // Keep the mount alive and exercise the media side path enough to compile the test.
    let publisher = mounts
        .get_handle("/live/whep-dc")
        .unwrap()
        .publisher()
        .unwrap();
    let _ = publisher.push(AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: Duration::from_millis(0),
        dts: None,
        rtp_timestamp: 0,
        is_keyframe: true,
        data: bytes::Bytes::from_static(&[0, 0, 0, 1, 0x65, 0x88]),
    });
    let _ = browser.close().await;
}
