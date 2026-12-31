use super::*;
use rtc_rtcp::transport_feedbacks::transport_layer_cc::{
    StatusChunkTypeTcc, StatusVectorChunk, SymbolSizeTypeTcc,
};

fn feedback_with_deltas(deltas_us: &[i64]) -> TransportLayerCc {
    let symbols: Vec<SymbolTypeTcc> = deltas_us
        .iter()
        .map(|_| SymbolTypeTcc::PacketReceivedSmallDelta)
        .collect();
    TransportLayerCc {
        base_sequence_number: 100,
        packet_status_count: u16::try_from(deltas_us.len()).unwrap_or(u16::MAX),
        reference_time: 0,
        packet_chunks: vec![PacketStatusChunk::StatusVectorChunk(StatusVectorChunk {
            type_tcc: StatusChunkTypeTcc::StatusVectorChunk,
            symbol_size: SymbolSizeTypeTcc::TwoBit,
            symbol_list: symbols,
        })],
        recv_deltas: deltas_us
            .iter()
            .map(|delta| RecvDelta {
                type_tcc_packet: SymbolTypeTcc::PacketReceivedSmallDelta,
                delta: *delta,
            })
            .collect(),
        ..Default::default()
    }
}

fn send_times_at(offsets_ms: &[u64]) -> TransportSendTimes {
    let base = Instant::now();
    let mut times = TransportSendTimes::new();
    for (index, offset) in offsets_ms.iter().enumerate() {
        let at = base
            .checked_add(Duration::from_millis(*offset))
            .unwrap_or(base);
        let seq = 100u16.saturating_add(u16::try_from(index).unwrap_or(u16::MAX));
        times.insert(seq, at);
    }
    times
}

#[test]
fn delay_trend_cuts_factor_on_overuse() {
    // Arrivals stretch out (gaps 1,3,3,... ms) while departures
    // are 1 ms apart: queue building -> factor drops.
    let fb = feedback_with_deltas(&[0, 1000, 3000, 3000, 3000, 3000, 3000, 3000, 3000]);
    let times = send_times_at(&[0, 1, 2, 3, 4, 5, 6, 7, 8]);
    let mut pacer = Pacer::new();
    pacer.on_transport_feedback(&fb, &times);
    assert!(pacer.delay_factor < 0.99, "factor {}", pacer.delay_factor);
}

#[test]
fn delay_trend_recovers_on_underuse() {
    // Arrivals compressed (1 ms gaps) vs departures 3 ms apart:
    // queue draining -> factor recovers toward 1.
    let fb = feedback_with_deltas(&[0, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000]);
    let times = send_times_at(&[0, 3, 6, 9, 12, 15, 18, 21, 24]);
    let mut pacer = Pacer::new();
    pacer.delay_factor = 0.5;
    pacer.on_transport_feedback(&fb, &times);
    assert!(pacer.delay_factor > 0.5, "factor {}", pacer.delay_factor);
}

#[test]
fn send_times_ring_evicts_older_sequence() {
    let mut times = TransportSendTimes::new();
    let now = Instant::now();
    times.insert(7, now);
    assert_eq!(times.get(7), Some(now));
    times.insert(7u16.wrapping_add(1024), now);
    assert_eq!(times.get(7), None);
}
