//! Multi-threaded mount fan-out measurement.
//!
//! `mount_fanout` (criterion) measures the publish path single-threaded; this
//! test exercises the cross-thread path that limits fan-out in production: one
//! wake-up per subscriber per frame, with every receiver on its own worker and
//! all of them contending for the `FrameBus` state lock.
//!
//! It is a measurement, not an assertion: run it with
//! `cargo test -p rtflow --test system -- --ignored --nocapture fanout_threads`.

use bytes::Bytes;
use rtflow::media::{AccessUnit, Codec, MediaDescription, TrackDescription};
use rtflow::mount::{FrameRecvError, MountConfig, MountRegistry};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn description() -> MediaDescription {
    MediaDescription::new(
        "fanout",
        vec![TrackDescription::h264_video(0, &[], &[], 1920, 1080, 30)],
    )
}

fn unit() -> AccessUnit {
    AccessUnit::video(
        0,
        Codec::H264,
        Duration::ZERO,
        90_000,
        false,
        Bytes::from(vec![0x41u8; 1_200]),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement: run explicitly with --ignored --nocapture"]
async fn fanout_threads_delivery() {
    let rounds = 500usize;
    for subscribers in [1usize, 8, 32] {
        let registry = MountRegistry::new(8);
        let handle = registry
            .register(
                Arc::from("/fanout"),
                MountConfig::Local {
                    description: description(),
                },
            )
            .unwrap();
        let delivered = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        for _ in 0..subscribers {
            let mut receiver = handle.subscribe();
            let counter = delivered.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    match receiver.recv().await {
                        Ok(_) => {
                            counter.fetch_add(1, Ordering::Release);
                        }
                        Err(FrameRecvError::Lagged(dropped)) => {
                            counter.fetch_add(dropped, Ordering::Release);
                        }
                        Err(FrameRecvError::Closed) => return,
                        Err(_) => return,
                    }
                }
            }));
        }
        // Let every receiver register its waiter before the first publish.
        tokio::task::yield_now().await;

        let started = Instant::now();
        for round in 1..=rounds {
            handle.mount().publish_cached(unit()).unwrap();
            let target = round * subscribers;
            let deadline = Instant::now() + Duration::from_secs(5);
            while delivered.load(Ordering::Acquire) < target {
                if Instant::now() >= deadline {
                    panic!("fan-out stalled at round {round} ({subscribers} subscribers)");
                }
                tokio::task::yield_now().await;
            }
        }
        let elapsed = started.elapsed();
        for task in tasks {
            task.abort();
        }
        let deliveries = rounds * subscribers;
        eprintln!(
            "fanout_threads: {subscribers} subscribers, {rounds} rounds -> {deliveries} deliveries in {elapsed:?} ({:.0} ns/delivery, {:.0} frames/s)",
            elapsed.as_secs_f64() * 1e9 / deliveries as f64,
            rounds as f64 / elapsed.as_secs_f64(),
        );
    }
}
