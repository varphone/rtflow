#![cfg(target_os = "linux")]

//! End-to-end: ShmProducer → serve_publisher ingest → mount subscriber.

use bytes::Bytes;
use rtflow_media::{Codec, MediaDescription, MediaKind, TrackDescription};
use rtflow_mount::{MountConfig, MountRegistry};
use rtflow_shm::{PushFrame, ShmError, ShmProducer};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn h264_description() -> MediaDescription {
    MediaDescription::new(
        "/live/cam",
        vec![TrackDescription {
            id: 0,
            kind: MediaKind::Video,
            codec: Codec::H264,
            clock_rate: 90000,
            channels: None,
            payload_type: 96,
            fmtp: None,
            control: Arc::from("track0"),
            width: Some(640),
            height: Some(360),
            frame_rate: Some((30, 1)),
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }],
    )
}

fn frame(i: u64) -> Vec<u8> {
    let mut v = vec![0u8, 0, 0, 1, 0x65];
    v.extend_from_slice(format!("frame-{i}").as_bytes());
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn producer_frames_reach_subscriber_and_reconnect_resumes() {
    let dir = std::env::temp_dir().join(format!(
        "rtflow-shm-it-{}-{}",
        std::process::id(),
        rtflow_shm::protocol::socket_stem("/live/cam")
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = rtflow_shm::protocol::socket_path_for(&dir, "/live/cam");

    let registry = MountRegistry::new(16);
    let description = h264_description();
    let handle = registry
        .register(
            Arc::from("/live/cam"),
            MountConfig::Local {
                description: description.clone(),
            },
        )
        .unwrap();
    let (mut rx, _startup) = handle.mount().subscribe_with_all_startup();

    let cancel = CancellationToken::new();
    let serve_task = tokio::spawn(rtflow_shm::serve_publisher(
        rtflow_shm::ServePublisherParams {
            socket_path: sock.clone(),
            mount_path: "/live/cam".to_string(),
            slots: 8,
            slot_size: 65536,
            handle: handle.clone(),
            description: description.clone(),
            dynamic: false,
            cancel: cancel.clone(),
        },
    ));
    // Wait for the socket to appear.
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(sock.exists(), "server socket never appeared");

    // Wrong mount path is rejected at handshake.
    match ShmProducer::connect(&sock, "/live/other") {
        Err(ShmError::Handshake(-2)) => {}
        other => panic!("expected NO_MOUNT handshake error, got {other:?}"),
    }

    let mut producer = ShmProducer::connect(&sock, "/live/cam").unwrap();
    // Second concurrent producer gets BUSY.
    match ShmProducer::connect(&sock, "/live/cam") {
        Err(ShmError::Handshake(-1)) => {}
        other => panic!("expected BUSY handshake error, got {other:?}"),
    }
    for i in 0..3u64 {
        let payload = frame(i);
        let outcome = producer
            .push_wait(
                &PushFrame::new(0, Codec::H264, i * 33_333_333, &payload).with_keyframe(i == 0),
                Some(Duration::from_secs(5)),
            )
            .unwrap();
        assert_eq!(outcome, rtflow_shm::PushOutcome::Accepted);
    }
    let stats = producer.stats();
    assert_eq!(stats.producer_seq, 3);
    assert_eq!(stats.dropped_frames, 0);
    assert!(producer.slot_capacity() > frame(0).len());
    for i in 0..3u64 {
        let unit = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("frame timeout")
            .unwrap();
        assert_eq!(unit.codec, Codec::H264);
        assert_eq!(unit.is_keyframe, i == 0);
        assert_eq!(&unit.data[5..], format!("frame-{i}").as_bytes());
        if i > 0 {
            assert!(unit.rtp_timestamp > 0, "rtp_ts derived from pts");
        }
    }

    // Producer disconnects; a fresh producer resumes(seq continuity is
    // internal, frames keep flowing).
    drop(producer);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut producer2 = ShmProducer::connect(&sock, "/live/cam").unwrap();
    let payload = frame(99);
    producer2
        .push(&PushFrame::new(0, Codec::H264, 99_000_000, &payload).with_keyframe(true))
        .unwrap();
    let unit = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("reconnect frame timeout")
        .unwrap();
    assert_eq!(&unit.data[5..], b"frame-99");

    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), serve_task)
        .await
        .expect("serve task timeout")
        .unwrap()
        .unwrap();
    assert!(!sock.exists(), "socket file cleaned up on shutdown");
    let _ = std::fs::remove_dir_all(&dir);
}

fn track_description(codec: Codec, width: u32, height: u32) -> MediaDescription {
    MediaDescription::new(
        "/live/cam",
        vec![TrackDescription {
            id: 0,
            kind: rtflow_media::MediaKind::Video,
            codec,
            clock_rate: 90000,
            channels: None,
            payload_type: 96,
            fmtp: None,
            control: Arc::from("track0"),
            width: Some(width),
            height: Some(height),
            frame_rate: Some((30, 1)),
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }],
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dynamic_reconnect_updates_description_and_static_mismatch_rejected() {
    let dir = std::env::temp_dir().join(format!("rtflow-shm-dyn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = rtflow_shm::protocol::socket_path_for(&dir, "/live/cam");
    let registry = MountRegistry::new(16);
    let initial = h264_description();
    let handle = registry
        .register(
            Arc::from("/live/cam"),
            MountConfig::Local {
                description: initial.clone(),
            },
        )
        .unwrap();
    let (mut rx, _startup) = handle.mount().subscribe_with_all_startup();
    let cancel = CancellationToken::new();
    let serve_task = tokio::spawn(rtflow_shm::serve_publisher(
        rtflow_shm::ServePublisherParams {
            socket_path: sock.clone(),
            mount_path: "/live/cam".to_string(),
            slots: 8,
            slot_size: 65536,
            handle: handle.clone(),
            description: initial,
            dynamic: true,
            cancel: cancel.clone(),
        },
    ));
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(sock.exists());
    let desc1 = track_description(Codec::H264, 64, 64);
    let mut p1 = ShmProducer::connect_with_description(&sock, "/live/cam", &desc1).unwrap();
    p1.push(&PushFrame::new(0, Codec::H264, 0, &frame(1)).with_keyframe(true))
        .unwrap();
    let unit = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timeout")
        .unwrap();
    assert_eq!(unit.codec, Codec::H264);
    drop(p1);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Reconnect with a different format (h265, bigger frame): description updates.
    let desc2 = track_description(Codec::H265, 128, 96);
    let mut p2 = ShmProducer::connect_with_description(&sock, "/live/cam", &desc2).unwrap();
    let current = handle.description();
    assert_eq!(current.tracks[0].codec, Codec::H265);
    assert_eq!(current.tracks[0].width, Some(128));
    p2.push(&PushFrame::new(0, Codec::H265, 33_333_333, &frame(2)).with_keyframe(true))
        .unwrap();
    let unit = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timeout")
        .unwrap();
    assert_eq!(unit.codec, Codec::H265);
    drop(p2);
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), serve_task)
        .await
        .expect("serve timeout")
        .unwrap()
        .unwrap();

    // Static mode: a mismatching description is rejected at handshake.
    let sock2 = rtflow_shm::protocol::socket_path_for(&dir, "/live/cam2");
    let handle2 = registry
        .register(
            Arc::from("/live/cam2"),
            MountConfig::Local {
                description: h264_description(),
            },
        )
        .unwrap();
    let cancel2 = CancellationToken::new();
    let serve2 = tokio::spawn(rtflow_shm::serve_publisher(
        rtflow_shm::ServePublisherParams {
            socket_path: sock2.clone(),
            mount_path: "/live/cam2".to_string(),
            slots: 8,
            slot_size: 65536,
            handle: handle2,
            description: h264_description(),
            dynamic: false,
            cancel: cancel2.clone(),
        },
    ));
    for _ in 0..50 {
        if sock2.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    match ShmProducer::connect_with_description(
        &sock2,
        "/live/cam2",
        &track_description(Codec::H265, 640, 360),
    ) {
        Err(ShmError::Handshake(-4)) => {}
        other => panic!("expected MISMATCH handshake error, got {other:?}"),
    }
    let mut p3 = ShmProducer::connect_with_description(
        &sock2,
        "/live/cam2",
        &track_description(Codec::H264, 640, 360),
    )
    .unwrap();
    p3.push(&PushFrame::new(0, Codec::H264, 0, &frame(3)).with_keyframe(true))
        .unwrap();
    cancel2.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), serve2).await;
    let _ = std::fs::remove_dir_all(&dir);
}
