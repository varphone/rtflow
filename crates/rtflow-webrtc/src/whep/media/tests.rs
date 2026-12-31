use super::*;

#[test]
fn rid_extension_marshals_ascii() {
    let ext = RidExtension(b"l1".to_vec());
    assert_eq!(ext.marshal_size(), 2);
    let mut buf = vec![0u8; 2];
    assert_eq!(ext.marshal_to(&mut buf).unwrap(), 2);
    assert_eq!(&buf[..], b"l1");
}

#[test]
fn pacer_seeds_from_measured_rate_and_backs_off_on_loss() {
    let mut pacer = Pacer::new();
    // No estimate yet: unpaced.
    assert!(pacer.acquire(10_000).is_zero());
    // Simulate 1 MB sent over the last second, then a clean RR.
    pacer.observe_sent(1_000_000);
    pacer.window_start = Instant::now() - Duration::from_secs(1);
    pacer.on_receiver_report(0.0);
    assert!(pacer.estimate_bps > 7_000_000.0 && pacer.estimate_bps < 9_000_000.0);
    // Clean RR grows the estimate by 10%.
    let before = pacer.estimate_bps;
    pacer.on_receiver_report(0.0);
    assert!(pacer.estimate_bps > before);
    // 20% loss cuts it roughly in half-ish (factor 0.9).
    let before = pacer.estimate_bps;
    pacer.on_receiver_report(0.2);
    assert!(pacer.estimate_bps < before * 0.95);
    // A burst larger than the token bucket must wait.
    pacer.tokens = 0.0;
    pacer.last_refill = Instant::now();
    let wait = pacer.acquire(1_000_000);
    assert!(!wait.is_zero() && wait <= Duration::from_millis(25));
}

fn packet(sequence: u16) -> RtpPacket {
    RtpPacket {
        header: RtpHeader {
            sequence_number: sequence,
            ..Default::default()
        },
        payload: Vec::new().into(),
    }
}

#[test]
fn retransmit_ring_is_fixed_size_and_wrap_safe() {
    let mut ring = SentPackets::new();
    for sequence in 0u16..=300 {
        ring.insert(packet(sequence));
    }
    assert!(ring.get(0).is_none());
    assert!(ring.get(44).is_none(), "sequence 44 was overwritten by 300");
    assert!(ring.get(45).is_some());
    assert!(ring.get(300).is_some());

    let mut wrap = SentPackets::new();
    for sequence in [0xFFFE, 0xFFFF, 0, 1] {
        wrap.insert(packet(sequence));
    }
    assert!(wrap.get(0xFFFE).is_some());
    assert!(wrap.get(0).is_some());
    assert!(wrap.get(1).is_some());
    assert!(wrap.get(0xFFFD).is_none());
}
