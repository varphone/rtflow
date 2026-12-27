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
        sock.clone(),
        "/live/cam".to_string(),
        8,
        65536,
        handle.clone(),
        description.clone(),
        cancel.clone(),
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
            .push(&PushFrame::new(0, Codec::H264, i * 33_333_333, &payload).with_keyframe(i == 0))
            .unwrap();
        assert_eq!(outcome, rtflow_shm::PushOutcome::Accepted);
    }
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
