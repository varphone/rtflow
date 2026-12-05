//! Mount fan-out benchmark: cost of publishing one frame to N subscribers.
//!
//! The publish path is shared by every protocol server, and the fan-out cost
//! (one wake-up per subscriber per frame) is what limits how many viewers one
//! mount can serve. `try_recv` keeps the measurement synchronous so it reflects
//! the registry/bus work rather than the scheduler.

use bytes::Bytes;
use criterion::{Criterion, criterion_group, criterion_main};
use rtflow::media::{AccessUnit, Codec, MediaDescription, TrackDescription};
use rtflow::mount::{MountConfig, MountRegistry};
use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

fn description() -> MediaDescription {
    MediaDescription::new(
        "bench",
        vec![TrackDescription::h264_video(0, &[], &[], 1920, 1080, 30)],
    )
}

fn frame(size: usize) -> AccessUnit {
    AccessUnit::video(
        0,
        Codec::H264,
        Duration::from_millis(33),
        90_000,
        false,
        Bytes::from(vec![0x41u8; size]),
    )
}

fn bench_fanout(c: &mut Criterion) {
    for subscribers in [1usize, 8, 32] {
        let registry = MountRegistry::new(8);
        let handle = registry
            .register(
                Arc::from("/bench"),
                MountConfig::Local {
                    description: description(),
                },
            )
            .unwrap();
        let mut receivers = (0..subscribers)
            .map(|_| handle.subscribe())
            .collect::<Vec<_>>();
        let unit = frame(1_200);
        c.bench_function(&format!("mount_fanout_{subscribers}"), |b| {
            b.iter(|| {
                handle
                    .mount()
                    .publish_cached(black_box(unit.clone()))
                    .unwrap();
                for receiver in &mut receivers {
                    let _ = receiver.try_recv();
                }
            })
        });
    }
}

criterion_group!(benches, bench_fanout);
criterion_main!(benches);
