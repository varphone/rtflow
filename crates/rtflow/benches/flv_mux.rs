//! HTTP-FLV tag encoding: per-frame cost with and without the shared AVCC
//! payload cache. The cached variant adds one subscriber for near-zero extra
//! allocation, which is what lets one mount serve many browser viewers.

use bytes::Bytes;
use criterion::{Criterion, criterion_group, criterion_main};
use rtflow::http_flv::mux::FlvMuxer;
use rtflow::media::{AccessUnit, Codec, MediaDescription, TrackDescription};
use rtflow::mount::derived::DerivedPayloadCache;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

fn description() -> MediaDescription {
    MediaDescription::new(
        "bench",
        vec![TrackDescription::h264_video(0, &[], &[], 1920, 1080, 30)],
    )
}

fn frame(size: usize) -> Arc<AccessUnit> {
    let mut data = vec![0u8; size];
    data[..5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
    Arc::new(AccessUnit::video(
        0,
        Codec::H264,
        Duration::ZERO,
        90_000,
        true,
        Bytes::from(data),
    ))
}

fn bench_flv(c: &mut Criterion) {
    for size in [1_200usize, 60_000] {
        let unit = frame(size);
        let cache = DerivedPayloadCache::new(2);
        let mut muxer = FlvMuxer::new(&description());
        c.bench_function(&format!("flv_encode_cached_{size}"), |b| {
            b.iter(|| {
                black_box(muxer.encode_cached(black_box(&unit), &cache));
            })
        });
    }
}

fn bench_flv_uncached(c: &mut Criterion) {
    let unit = frame(60_000);
    let mut muxer = FlvMuxer::new(&description());
    c.bench_function("flv_encode_uncached_60000", |b| {
        b.iter(|| {
            black_box(muxer.encode(black_box(&unit)));
        })
    });
}

criterion_group!(benches, bench_flv, bench_flv_uncached);
criterion_main!(benches);
