//! rtflow-shm end-to-end throughput bench: blocking producer thread ->
//! serve_publisher ingest -> mount subscriber. Measures sustained
//! frames/s and payload MB/s for the real socket+memfd+eventfd path
//! (not just the in-process ring), plus producer-side drop counters.
//!
//! Usage: shm_bench [frames] [payload_bytes] [slot_size]
//!   frames      frames to push             (default 20000)
//!   payload     payload bytes per frame    (default 8192)
//!   slot_size   ring slot bytes incl. head (default grows to fit)
//!
//! Build/run: cargo run -p rtflow-shm --example shm_bench -- 50000 65536

#[cfg(target_os = "linux")]
use bytes::Bytes;
#[cfg(target_os = "linux")]
use rtflow_media::{Codec, MediaDescription, MediaKind, TrackDescription};
#[cfg(target_os = "linux")]
use rtflow_mount::{MountConfig, MountRegistry};
#[cfg(target_os = "linux")]
use rtflow_shm::{PushFrame, ServePublisherParams, ShmProducer};
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use tokio_util::sync::CancellationToken;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("shm_bench is Linux-only (memfd/eventfd ring)");
}

#[cfg(target_os = "linux")]
fn description() -> MediaDescription {
    MediaDescription::new(
        "/live/bench",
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
            width: Some(1280),
            height: Some(720),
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

#[cfg(target_os = "linux")]
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let frames: u64 = args
        .get(1)
        .and_then(|s| s.parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(20_000);
    let payload_len: usize = args
        .get(2)
        .and_then(|s| s.parse().ok())
        .filter(|v| *v > 0)
        .unwrap_or(8192);
    let mut slot_size: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(262_144);
    let need = (payload_len + 48).div_ceil(4096) * 4096;
    if (slot_size as usize) < need {
        slot_size = need as u32;
    }
    let dir = std::env::temp_dir().join(format!("rtflow-shm-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let sock = rtflow_shm::protocol::socket_path_for(&dir, "/live/bench");
    let registry = MountRegistry::new(16);
    let desc = description();
    let handle = registry.register(
        Arc::from("/live/bench"),
        MountConfig::Local {
            description: desc.clone(),
        },
    )?;
    let (mut rx, _startup) = handle.mount().subscribe_with_all_startup();
    let cancel = CancellationToken::new();
    let serve_task = tokio::spawn(rtflow_shm::serve_publisher(
        ServePublisherParams::new(
            sock.clone(),
            "/live/bench".to_string(),
            handle.clone(),
            desc,
        )
        .with_slots(32, slot_size)
        .with_cancel(cancel.clone()),
    ));
    for _ in 0..100 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !sock.exists() {
        return Err("server socket never appeared".into());
    }
    let sock_thread = sock.clone();
    let producer = std::thread::spawn(move || {
        let mut producer =
            ShmProducer::connect(&sock_thread, "/live/bench").expect("producer connect");
        let payload = vec![0x5au8; payload_len];
        let started = Instant::now();
        let mut accepted = 0u64;
        for i in 0..frames {
            let frame =
                PushFrame::new(0, Codec::H264, i * 33_333, &payload).with_keyframe(i % 30 == 0);
            match producer.push_wait(&frame, Some(Duration::from_secs(30))) {
                Ok(rtflow_shm::PushOutcome::Accepted) => accepted += 1,
                other => panic!("push_wait ended: {other:?}"),
            }
        }
        let elapsed = started.elapsed();
        let stats = producer.stats();
        (accepted, elapsed, stats)
    });
    let started = Instant::now();
    let mut received = 0u64;
    // Frames the mount fan-out evicted before this subscriber read them
    // (bounded per-subscriber queue under a full-speed producer). They
    // are accounted separately instead of ending the run early.
    let mut lagged = 0u64;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while received + lagged < frames {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(_unit)) => received += 1,
            Ok(Err(rtflow_mount::FrameRecvError::Lagged(n))) => lagged += n as u64,
            _ => break,
        }
    }
    let elapsed = started.elapsed();
    let (accepted, prod_elapsed, stats) = producer.join().expect("producer thread");
    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(5), serve_task).await;
    let _ = std::fs::remove_dir_all(&dir);
    let secs = elapsed.as_secs_f64();
    println!(
        "frames={frames} received={received} lagged={lagged} accepted={accepted} payload={payload_len} slot_size={slot_size}",
    );
    println!(
        "elapsed_ms={:.1} prod_ms={:.1} fps={:.0} payload_mb_s={:.1} dropped_frames={} consumer_dropped={}",
        elapsed.as_millis(),
        prod_elapsed.as_millis(),
        frames as f64 / secs,
        frames as f64 * payload_len as f64 / secs / 1e6,
        stats.dropped_frames,
        stats.consumer_dropped,
    );
    if received + lagged != frames {
        return Err(format!(
            "accounted {} of {frames} frames (received {received}, lagged {lagged})",
            received + lagged
        )
        .into());
    }
    Ok(())
}
