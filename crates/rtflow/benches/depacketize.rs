//! Receive-path benchmark: RTP depacketization (reassembly) per access unit.
//!
//! The receive path is exercised once per tracked stream per packet; a proxy
//! pays it for every upstream it serves. The benchmark assembles one H.264 AU
//! (FU-A over many fragments) and one multi-NAL AU, both built by the real
//! packetizer so the payloads match what a peer sends.

use bytes::Bytes;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use rtflow::media::{AccessUnit, Codec};
use rtflow::rtp::{Depacketizer, Packetizer};
use std::hint::black_box;
use std::time::Duration;

fn frame(size: usize) -> AccessUnit {
    let mut data = vec![0u8; size];
    data[..5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
    AccessUnit::video(
        0,
        Codec::H264,
        Duration::ZERO,
        90_000,
        true,
        Bytes::from(data),
    )
}

/// Re-feed `packets` with a fresh sequence/timestamp range so the depacketizer
/// sees a new access unit.
fn feed(depacketizer: &mut Depacketizer, packets: &[rtflow::rtp::RtpPacket], round: u32) -> usize {
    let mut units = 0usize;
    for (index, packet) in packets.iter().enumerate() {
        let mut packet = packet.clone();
        packet.header.sequence = (round as u16).wrapping_mul(4096).wrapping_add(index as u16);
        packet.header.timestamp = 90_000 * (round + 1);
        if let Ok(ready) = depacketizer.push(packet) {
            units += ready.len();
        }
    }
    units
}

fn bench_depacketize(c: &mut Criterion) {
    let mut packetizer = Packetizer::new(Codec::H264, 96, 1, 1_200).unwrap();
    let packets = packetizer.packetize(&frame(150_000)).unwrap();
    c.bench_function("depacketize_h264_fu_150k", |b| {
        b.iter_batched(
            || Depacketizer::new(Codec::H264, 0, 90_000),
            |mut depacketizer| black_box(feed(&mut depacketizer, &packets, 0)),
            BatchSize::SmallInput,
        )
    });

    // Many small AUs: the marker packet emits after a single-NAL payload.
    let small = packetizer.packetize(&frame(1_000)).unwrap();
    c.bench_function("depacketize_h264_single_nal_1k", |b| {
        b.iter_batched(
            || Depacketizer::new(Codec::H264, 0, 90_000),
            |mut depacketizer| black_box(feed(&mut depacketizer, &small, 0)),
            BatchSize::SmallInput,
        )
    });
}

criterion_group!(benches, bench_depacketize);
criterion_main!(benches);
