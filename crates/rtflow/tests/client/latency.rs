#![cfg(feature = "rtsp-client")]

//! RTSP end-to-end latency probes (in-process, loopback).
//!
//! Two measurements that matter for live surveillance playback:
//! - steady-state delivery: publish instant -> client next() instant, with
//!   realistic frame sizes (120 KiB IDR every 30 frames, 15 KiB P frames);
//! - zapping: PLAY -> first decodable video frame, with a source that honours
//!   the server's keyframe request and a source that only emits its own GOP.
//!
//! The bounds are deliberately generous (CI shares cores with other tests);
//! the printed percentiles are the actual regression signal.

use bytes::Bytes;
use rtflow::{
    Codec, MountConfig, RtspServer, ServerConfig,
    client::{ClientOptions, RtspClient},
    transport::UpstreamTransport,
};
use rtflow_testkit::description;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::task::JoinSet;

const FPS: u64 = 30;
const FRAME: Duration = Duration::from_millis(1000 / FPS);

fn video_frame(index: u64, keyframe: bool, size: usize) -> rtflow::media::AccessUnit {
    let mut data = vec![0u8; size.max(16)];
    data[..5].copy_from_slice(&[0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }]);
    // High-bit bytes: never form an accidental 00 00 01 start code.
    data[5] = 0xAA;
    data[6] = 0x80 | (index >> 16) as u8;
    data[7] = 0x80 | (index >> 8) as u8;
    data[8] = 0x80 | index as u8;
    rtflow::media::AccessUnit {
        nal_offsets: None,
        track_id: 0,
        codec: Codec::H264,
        pts: Duration::from_millis(index * 1000 / FPS),
        dts: None,
        rtp_timestamp: index.wrapping_mul(3_000) as u32,
        is_keyframe: keyframe,
        data: Bytes::from(data),
    }
}

fn percentiles(mut latencies: Vec<Duration>) -> (Duration, Duration, Duration, Duration) {
    latencies.sort();
    let at = |num: usize, den: usize| latencies[(latencies.len().saturating_sub(1) * num) / den];
    (at(1, 2), at(95, 100), at(99, 100), at(999, 1000))
}

struct SteadyOptions {
    transport: UpstreamTransport,
    startup_replay: bool,
    frames: usize,
    warmup: usize,
}

async fn measure_steady(options: SteadyOptions) -> (Duration, Duration, Duration, Duration) {
    let config = ServerConfig::builder("127.0.0.1:0".parse().unwrap())
        .startup_replay(options.startup_replay)
        .build()
        .unwrap();
    let server = RtspServer::bind(config).await.unwrap();
    let mount = server
        .register_mount(
            Arc::from("/latency"),
            MountConfig::Local {
                description: description("latency", &[Codec::H264]),
            },
        )
        .await
        .unwrap();
    let mut client = RtspClient::connect(
        &format!("rtsp://{}/latency", server.local_addr()),
        ClientOptions::builder()
            .transport(options.transport)
            .output_queue_capacity(256)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let publisher = mount.publisher().unwrap();
    let sent: Arc<Mutex<HashMap<u32, Instant>>> = Arc::new(Mutex::new(HashMap::new()));
    let sent_by_pusher = sent.clone();
    let frames = options.frames as u64;
    let mut pusher = JoinSet::new();
    pusher.spawn(async move {
        let start = Instant::now();
        for index in 0..frames {
            let target = start + FRAME.mul_f64(index as f64);
            tokio::time::sleep_until(tokio::time::Instant::from_std(target)).await;
            let keyframe = index % 30 == 0;
            let unit = video_frame(index, keyframe, if keyframe { 120_000 } else { 15_000 });
            sent_by_pusher
                .lock()
                .unwrap()
                .insert(unit.rtp_timestamp, Instant::now());
            if publisher.push(unit).is_err() {
                return;
            }
        }
    });
    let mut latencies = Vec::with_capacity(options.frames);
    let mut received = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while latencies.len() + options.warmup < options.frames {
        let unit = tokio::time::timeout_at(deadline, client.next())
            .await
            .expect("receive timeout")
            .expect("session ended")
            .expect("media error");
        received += 1;
        if let Some(at) = sent.lock().unwrap().remove(&unit.rtp_timestamp)
            && received > options.warmup
        {
            latencies.push(at.elapsed());
        }
    }
    pusher.abort_all();
    while pusher.join_next().await.is_some() {}
    client.teardown().await.unwrap();
    server.shutdown().await.unwrap();
    percentiles(latencies)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn steady_state_latency_by_transport() {
    for transport in [UpstreamTransport::Udp, UpstreamTransport::TcpInterleaved] {
        let (p50, p95, p99, p999) = measure_steady(SteadyOptions {
            transport,
            startup_replay: true,
            frames: 90,
            warmup: 15,
        })
        .await;
        eprintln!("{transport:?}: p50={p50:?} p95={p95:?} p99={p99:?} p999={p999:?}");
        assert!(
            p50 < Duration::from_millis(30),
            "{transport:?} p50 too high"
        );
        assert!(
            p99 < Duration::from_millis(200),
            "{transport:?} p99 too high"
        );
    }
}

async fn zap_once(replay: bool, honor_keyframe: bool) -> (Duration, bool) {
    let config = ServerConfig::builder("127.0.0.1:0".parse().unwrap())
        .startup_replay(replay)
        .build()
        .unwrap();
    let server = RtspServer::bind(config).await.unwrap();
    let mount = server
        .register_mount(
            Arc::from("/zap"),
            MountConfig::Local {
                description: description("zap", &[Codec::H264]),
            },
        )
        .await
        .unwrap();
    let publisher = mount.publisher().unwrap();
    let forced = Arc::new(AtomicBool::new(false));
    let mut requests = publisher.keyframe_requests();
    let forced_task = forced.clone();
    let source = tokio::spawn(async move {
        let start = Instant::now();
        let mut index = 0u64;
        let mut next_key = 0u64;
        loop {
            if honor_keyframe {
                tokio::select! {
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(start + FRAME.mul_f64(index as f64))) => {}
                    request = requests.recv() => {
                        if request.is_ok() {
                            forced_task.store(true, Ordering::Relaxed);
                        }
                        continue;
                    }
                }
            } else {
                tokio::time::sleep_until(tokio::time::Instant::from_std(
                    start + FRAME.mul_f64(index as f64),
                ))
                .await;
            }
            let key = index >= next_key || forced.swap(false, Ordering::Relaxed);
            if key {
                next_key = index + 60;
            }
            let unit = video_frame(index, key, if key { 80_000 } else { 15_000 });
            if publisher.push(unit).is_err() {
                return;
            }
            index += 1;
        }
    });
    // Let the stream run into the middle of a GOP before joining.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let started = Instant::now();
    let mut client = RtspClient::connect(
        &format!("rtsp://{}/zap", server.local_addr()),
        ClientOptions::builder()
            .transport(UpstreamTransport::Udp)
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let unit = tokio::time::timeout(Duration::from_secs(3), client.next())
        .await
        .expect("zapping timed out")
        .expect("session ended")
        .expect("media error");
    let latency = started.elapsed();
    source.abort();
    let _ = source.await;
    client.teardown().await.unwrap();
    server.shutdown().await.unwrap();
    (latency, unit.is_keyframe)
}

/// The opt-in low-latency profiles (server: no startup replay; client: tighter
/// jitter/queue/NACK timing) must interoperate and deliver a live keyframe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn low_latency_profiles_deliver() {
    let server = RtspServer::bind(
        ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .low_latency()
            .build()
            .unwrap(),
    )
    .await
    .unwrap();
    let mount = server
        .register_mount(
            Arc::from("/ll"),
            MountConfig::Local {
                description: description("ll", &[Codec::H264]),
            },
        )
        .await
        .unwrap();
    let publisher = mount.publisher().unwrap();
    let mut client = RtspClient::connect(
        &format!("rtsp://{}/ll", server.local_addr()),
        ClientOptions::low_latency(),
    )
    .await
    .unwrap();
    let source = tokio::spawn(async move {
        for index in 0..30u64 {
            tokio::time::sleep(FRAME).await;
            let keyframe = index == 0;
            if publisher
                .push(video_frame(
                    index,
                    keyframe,
                    if keyframe { 40_000 } else { 8_000 },
                ))
                .is_err()
            {
                return;
            }
        }
    });
    let first = tokio::time::timeout(Duration::from_secs(3), client.next())
        .await
        .expect("low-latency profile timed out")
        .expect("session ended")
        .expect("media error");
    assert!(first.is_keyframe, "first unit must be a live keyframe");
    source.abort();
    let _ = source.await;
    client.teardown().await.unwrap();
    server.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zapping_latency_with_keyframe_request() {
    for (replay, honor) in [(false, true), (false, false), (true, true)] {
        let (latency, keyframe) = zap_once(replay, honor).await;
        eprintln!("zap replay={replay} honor_keyframe={honor}: {latency:?} keyframe={keyframe}");
        // GOP is 2 s; without a keyframe request the join waits for the next
        // IDR, so only the honoured paths can be tight.
        if honor {
            assert!(
                latency < Duration::from_millis(600),
                "zapping took {latency:?}"
            );
            assert!(keyframe, "first video unit must be a keyframe");
        }
    }
}
