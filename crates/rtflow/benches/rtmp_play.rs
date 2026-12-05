//! RTMP play path: FLV tag construction plus chunk encoding for one frame.
//!
//! This measures the per-player cost of a 60 KB H.264 frame including the
//! Annex-B -> AVCC conversion. Each additional player of the same mount reuses
//! that conversion (`DerivedPayloadCache`) and only pays the two remaining
//! copies (tag buffer + chunked output, roughly 2 x 60 KB). The conversion is
//! what this benchmark isolates: a cached run with a loop-invariant payload is
//! optimised down to the allocations and does not produce a meaningful number.

use bytes::{Bytes, BytesMut};
use criterion::{Criterion, criterion_group, criterion_main};
use rtflow::media::{AccessUnit, Codec};
use rtflow::rtmp::chunk::{Chunker, MessageType, RtmpMessage};
use rtflow::rtmp::flv;
use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

fn frame() -> Arc<AccessUnit> {
    let mut data = vec![0u8; 60_000];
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

/// Fingerprint of the encoded bytes: sampling every 64th byte keeps the
/// encoder copies observable without adding meaningful work.
fn sample(bytes: &[u8]) -> u64 {
    let mut hash = 0u64;
    for index in (0..bytes.len()).step_by(64) {
        hash = hash.wrapping_mul(31).wrapping_add(u64::from(bytes[index]));
    }
    hash
}

fn bench_play(c: &mut Criterion) {
    let unit = frame();
    let chunker = Chunker::new();
    c.bench_function("rtmp_play_tag_60k", |b| {
        b.iter(|| {
            let payload = flv::build_video_tag(black_box(&unit), false);
            let message = RtmpMessage {
                chunk_stream_id: 6,
                timestamp: 0,
                msg_type: MessageType::Video as u8,
                msg_stream_id: 1,
                payload,
            };
            // A fresh output buffer per call, like the writer task uses.
            let mut out = BytesMut::with_capacity(message.payload.len() + 64);
            chunker.encode_into(&message, &mut out);
            black_box(sample(out.freeze().as_ref()));
        })
    });
}

criterion_group!(benches, bench_play);
criterion_main!(benches);
