//! GOP-alignment contract for low-latency startup: a player joining
//! mid-GOP replays from a cached keyframe chosen for a ~1.3s+ replay
//! span (10x-paced replay reaches the live edge within about a tenth
//! of the span) — first frame is immediate instead of waiting for the
//! next IDR. Very long GOPs still wait for the next IDR (the sender's
//! awaiting_key gate).
#![allow(dead_code)]
use rtflow::client::{ClientOptions, RtspClient};
use rtflow::media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow::transport::UpstreamTransport;
use rtflow::{MountConfig, RtspServer, ServerConfig};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

fn description() -> MediaDescription {
    MediaDescription {
        session_name: "gop-alignment".into(),
        connection: None,
        tracks: vec![TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Video,
            codec: Codec::H264,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: Some(Arc::from("packetization-mode=1")),
            control: "track0".into(),
            width: Some(320),
            height: Some(240),
            frame_rate: Some((30, 1)),
            crypto: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        }],
    }
}

fn frame(index: u64, is_keyframe: bool) -> AccessUnit {
    // The payload carries the source index so the test can identify which
    // frame was delivered even though RTP timestamps are rebased per session
    // (rtptime starts at 0 for every PLAY).
    let high = 0x80 | ((index >> 7) as u8 & 0x7f);
    let low = 0x80 | (index as u8 & 0x7f);
    AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: Duration::from_micros(index * 1_000_000 / 30),
        dts: None,
        rtp_timestamp: (index * 3_000) as u32,
        is_keyframe,
        data: if is_keyframe {
            vec![0, 0, 0, 1, 0x65, 0x88, 0x84, high, low].into()
        } else {
            vec![0, 0, 0, 1, 0x41, 0x9a, high, low].into()
        },
    }
}

fn frame_index(unit: &AccessUnit) -> u64 {
    let data = &unit.data;
    let high = u64::from(data[data.len() - 2] & 0x7f);
    let low = u64::from(data[data.len() - 1] & 0x7f);
    (high << 7) | low
}

/// Joining mid-GOP with a short GOP (age 1s ≤ 4x500ms window): the first
/// delivered unit is the cached GOP's keyframe (index 60) replayed
/// immediately, not the next IDR.
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .try_init();
}

#[tokio::test]
async fn joining_mid_gop_replays_cached_gop() {
    init_tracing();
    let server = RtspServer::bind(
        ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let mount = server
        .register_mount(
            "/gop",
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let publisher = mount.publisher().unwrap();

    // GOP = 30 frames (1s), STARTUP_WINDOW = 500ms: after 3s of pushing
    // without subscribers the cache holds the current GOP (keyframe at
    // index 60, age 1s ≤ 4x window) — a joining player replays it from
    // the keyframe immediately instead of waiting for the next IDR.
    for index in 0..90 {
        let is_keyframe = index % 30 == 0;
        let _ = publisher.try_push(frame(index, is_keyframe));
    }
    // One more P frame so the newest frame is mid-GOP (next IDR at 120).
    let _ = publisher.try_push(frame(90, false));

    // Keep pushing live frames while the client replays the cached GOP.
    // LocalPublisher is not Clone: create a second publisher handle.
    let pusher_publisher = mount.publisher().unwrap();
    let pusher = tokio::spawn(async move {
        for index in 91..180u64 {
            tokio::time::sleep(Duration::from_millis(33)).await;
            let _ = pusher_publisher.try_push(frame(index, index % 30 == 0));
        }
    });

    let mut client = RtspClient::connect(
        Url::parse(&format!("rtsp://{}/gop", server.local_addr())).unwrap(),
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .keep_alive_interval(None)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();

    let first = tokio::time::timeout(Duration::from_secs(5), client.next())
        .await
        .expect("frame within timeout")
        .unwrap()
        .unwrap();
    let _ = pusher.await;
    assert!(
        first.is_keyframe,
        "first delivered unit must be a keyframe, got keyframe={}",
        first.is_keyframe
    );
    // The snapshot start is chosen for a ~1.3s+ replay span: the last
    // keyframe at-or-before (live edge - 1.3s) is index 30 (1.0s), so
    // playback starts there immediately instead of at the freshest
    // keyframe (60) or waiting for the next IDR (120).
    assert_eq!(
        frame_index(&first),
        30,
        "expected the span-selected keyframe (index 30), got index {}",
        frame_index(&first)
    );

    drop(client);
    server.shutdown().await.unwrap();
}

/// The RTSP startup window is configurable: zero disables replay even when
/// the cache holds a recent keyframe, so the player starts at the next IDR.
#[tokio::test]
async fn zero_startup_window_waits_for_next_idr() {
    let server = RtspServer::bind(
        ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .startup_window(Duration::ZERO)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let mount = server
        .register_mount(
            "/gop3",
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let publisher = mount.publisher().unwrap();
    let _warm = RtspClient::connect(
        Url::parse(&format!("rtsp://{}/gop3", server.local_addr())).unwrap(),
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .keep_alive_interval(None)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    for index in 0..=5 {
        assert!(
            publisher.try_push(frame(index, index == 0)).unwrap()
                == rtflow::mount::PushResult::Accepted
        );
    }
    let second = mount.publisher().unwrap();
    let pusher = tokio::spawn(async move {
        for index in 6..60u64 {
            tokio::time::sleep(Duration::from_millis(33)).await;
            let _ = second.try_push(frame(index, index % 30 == 0));
        }
    });
    let mut client = RtspClient::connect(
        Url::parse(&format!("rtsp://{}/gop3", server.local_addr())).unwrap(),
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .keep_alive_interval(None)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(3), client.next())
        .await
        .expect("frame within timeout")
        .unwrap()
        .unwrap();
    let _ = pusher.await;
    assert!(first.is_keyframe, "first unit must be the next IDR");
    assert_eq!(
        frame_index(&first),
        30,
        "zero window must skip the cached keyframe (index 0) and wait for index 30"
    );
    drop(client);
    server.shutdown().await.unwrap();
}

/// Joining with a keyframe inside the startup window: playback starts from
/// that keyframe immediately (no waiting for the next GOP).
#[tokio::test]
async fn joining_near_keyframe_starts_immediately() {
    init_tracing();
    let server = RtspServer::bind(
        ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let mount = server
        .register_mount(
            "/gop2",
            MountConfig::Publisher {
                description: description(),
                allow_replace_after_disconnect: true,
            },
        )
        .await
        .unwrap();
    let publisher = mount.publisher().unwrap();

    // A subscriber must be attached while pushing for the startup cache
    // to fill: keep a warm client connected.
    let _warm = RtspClient::connect(
        Url::parse(&format!("rtsp://{}/gop2", server.local_addr())).unwrap(),
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .keep_alive_interval(None)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();

    // Push a keyframe, then only 5 P frames (all within the 500ms window).
    for index in 0..=5 {
        assert!(
            publisher.try_push(frame(index, index == 0)).unwrap()
                == rtflow::mount::PushResult::Accepted
        );
    }

    // A second client joining now starts from the cached window keyframe.
    let mut client = RtspClient::connect(
        Url::parse(&format!("rtsp://{}/gop2", server.local_addr())).unwrap(),
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .keep_alive_interval(None)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();

    let first = tokio::time::timeout(Duration::from_secs(3), client.next())
        .await
        .expect("frame within timeout")
        .unwrap()
        .unwrap();
    assert!(first.is_keyframe, "first unit must be the cached keyframe");
    assert_eq!(
        frame_index(&first),
        0,
        "startup should begin at the cached window keyframe"
    );

    drop(client);
    server.shutdown().await.unwrap();
}
