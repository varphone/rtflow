//! Hot-path benchmarks for RTP packetization and wire assembly.
//!
//! These exist to keep the per-frame allocation count and the per-packet
//! encoding cost honest: the send path runs once per track per subscriber, so
//! a regression here multiplies across the whole fan-out.

use bytes::{Bytes, BytesMut};
use criterion::{Criterion, criterion_group, criterion_main};
use rtflow::media::{AccessUnit, Codec};
use rtflow::rtp::{Packetizer, RtpHeader, RtpPacket, WireFrame};
use std::hint::black_box;
use std::time::Duration;

fn video_frame(size: usize) -> AccessUnit {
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

fn bench_packetize(c: &mut Criterion) {
    for size in [1_200usize, 15_000, 150_000] {
        let frame = video_frame(size);
        let mut packetizer = Packetizer::new(Codec::H264, 96, 1, 1_200).unwrap();
        c.bench_function(&format!("rtp_packetize_{size}"), |b| {
            b.iter(|| {
                black_box(packetizer.packetize(black_box(&frame)).unwrap());
            })
        });
    }
}

fn bench_wire_assembly(c: &mut Criterion) {
    let payload = Bytes::from(vec![0x65u8; 1_200]);
    let packets = (0..26u16)
        .map(|sequence| RtpPacket {
            header: RtpHeader {
                marker: sequence == 25,
                payload_type: 96,
                sequence,
                timestamp: 90_000,
                ssrc: 7,
            },
            payload: payload.clone(),
        })
        .collect::<Vec<_>>();
    let mut frame = WireFrame::new();
    c.bench_function("rtp_wire_frame_26_packets", |b| {
        b.iter(|| {
            frame.clear();
            for packet in &packets {
                frame.push_packet(packet);
            }
            black_box(frame.segments().len())
        })
    });
}

fn bench_encode_into(c: &mut Criterion) {
    let packets = (0..26u16)
        .map(|sequence| RtpPacket {
            header: RtpHeader {
                marker: false,
                payload_type: 96,
                sequence,
                timestamp: 90_000,
                ssrc: 7,
            },
            payload: Bytes::from(vec![0x65u8; 1_200]),
        })
        .collect::<Vec<_>>();
    let mut buffer = BytesMut::with_capacity(1_500);
    c.bench_function("rtp_encode_into_26_packets", |b| {
        b.iter(|| {
            for packet in &packets {
                packet.encode_into(black_box(&mut buffer));
            }
        })
    });
}

criterion_group!(
    benches,
    bench_packetize,
    bench_wire_assembly,
    bench_encode_into
);
criterion_main!(benches);
