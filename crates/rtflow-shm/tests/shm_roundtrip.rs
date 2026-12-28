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
            simulcast_id: None,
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

    // Absurd timeouts must not overflow Instant arithmetic: they degrade
    // to "no deadline" and return promptly on the pending space signal.
    assert!(producer.wait_space(Some(Duration::MAX)).unwrap());

    // Producer disconnects; a fresh producer resumes(seq continuity is
    // internal, frames keep flowing).
    drop(producer);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut producer2 = ShmProducer::connect(&sock, "/live/cam").unwrap();
    let payload = frame(99);
    assert_eq!(
        producer2
            .push_wait(
                &PushFrame::new(0, Codec::H264, 99_000_000, &payload).with_keyframe(true),
                Some(Duration::MAX)
            )
            .unwrap(),
        rtflow_shm::PushOutcome::Accepted
    );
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
            simulcast_id: None,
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
fn raw_request_header(magic: u32, version: u32, path: &str) -> [u8; 16] {
    let mut head = [0u8; 16];
    head[0..4].copy_from_slice(&magic.to_le_bytes());
    head[4..8].copy_from_slice(&version.to_le_bytes());
    head[8..12].copy_from_slice(&(path.len() as u32).to_le_bytes());
    head
}

fn raw_handshake_status(socket_path: &std::path::Path, header: [u8; 16], extra: &[u8]) -> i32 {
    use std::io::{Read as _, Write as _};
    let mut stream = std::os::unix::net::UnixStream::connect(socket_path).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(&header).unwrap();
    stream.write_all(extra).unwrap();
    let mut resp = [0u8; 24];
    stream.read_exact(&mut resp).unwrap();
    i32::from_le_bytes([resp[8], resp[9], resp[10], resp[11]])
}

async fn connect_retry(socket_path: &std::path::Path) -> ShmProducer {
    for _ in 0..100 {
        match ShmProducer::connect(socket_path, "/live/cam") {
            Ok(p) => return p,
            Err(ShmError::Handshake(-1)) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(e) => panic!("connect failed: {e:?}"),
        }
    }
    panic!("producer never got the ring (BUSY storm)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_handshakes_rejected_and_reconnect_storm_survives() {
    let dir = std::env::temp_dir().join(format!("rtflow-shm-bad-{}", std::process::id()));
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
            description,
            dynamic: false,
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
    use std::io::Write as _;
    // Wrong protocol version: immediate BAD_VERSION status reply (-3),
    // not a producer-side read timeout.
    let status = raw_handshake_status(
        &sock,
        raw_request_header(rtflow_shm::protocol::HANDSHAKE_MAGIC, 99, "/live/cam"),
        b"/live/cam",
    );
    assert_eq!(status, -3);
    // Wrong magic: BAD_REQUEST status reply (-102).
    let status = raw_handshake_status(
        &sock,
        raw_request_header(0xDEAD_BEEF, rtflow_shm::protocol::RING_VERSION, "/live/cam"),
        b"/live/cam",
    );
    assert_eq!(status, rtflow_shm::protocol::STATUS_BAD_REQUEST);
    // Truncated header then vanish: session dies, server must survive.
    {
        let mut raw = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        raw.write_all(&[1, 2, 3, 4, 5]).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Valid producer works after the garbage.
    let mut producer = connect_retry(&sock).await;
    producer
        .push(&PushFrame::new(0, Codec::H264, 0, &frame(1)).with_keyframe(true))
        .unwrap();
    let unit = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timeout")
        .unwrap();
    assert_eq!(&unit.data[5..], b"frame-1");
    // Reconnect storm: drop + reconnect + one frame, ten times.
    for i in 0..10u64 {
        drop(producer);
        producer = connect_retry(&sock).await;
        let payload = frame(100 + i);
        producer
            .push(
                &PushFrame::new(0, Codec::H264, (i + 1) * 33_333_333, &payload).with_keyframe(true),
            )
            .unwrap();
        let unit = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("storm timeout")
            .unwrap();
        assert_eq!(&unit.data[5..], format!("frame-{}", 100 + i).as_bytes());
    }
    drop(producer);
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), serve_task).await;
    let _ = std::fs::remove_dir_all(&dir);
}
