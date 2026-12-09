use super::*;
use std::time::Duration;

#[test]
fn sender_reports_are_compound_and_include_cname() {
    let wire = encode_sender_report(7, 8, 9, 10, 11).unwrap();
    let packets = RtcpPacket::parse(wire).unwrap();
    assert!(matches!(
        packets.first(),
        Some(RtcpPacket::SenderReport { .. })
    ));
    assert!(matches!(
        packets.get(1),
        Some(RtcpPacket::SourceDescription { .. })
    ));
}

#[test]
fn rtp_ntp_clock_advances_at_the_media_clock_rate() {
    let mut clock = RtpNtpClock {
        anchor_ntp: NTP_UNIX_EPOCH_OFFSET_SECS << 32,
        clock_rate: rtflow_media::clock::VIDEO_CLOCK_RATE,
        last_rtp: 90_000,
        extended_delta: 0,
    };
    assert_eq!(
        clock.ntp_for(180_000),
        (NTP_UNIX_EPOCH_OFFSET_SECS + 1) << 32
    );
    assert_eq!(
        clock.ntp_for(45_000),
        (NTP_UNIX_EPOCH_OFFSET_SECS << 32) - (1 << 31)
    );
}

#[test]
fn unix_epoch_maps_to_ntp_epoch_offset() {
    assert_eq!(
        system_time_to_ntp(std::time::UNIX_EPOCH),
        Some(NTP_UNIX_EPOCH_OFFSET_SECS << 32)
    );
    assert_eq!(
        system_time_to_ntp(std::time::UNIX_EPOCH + Duration::from_millis(500)),
        Some((NTP_UNIX_EPOCH_OFFSET_SECS << 32) | (1 << 31))
    );
}

#[test]
fn initial_sequence_is_random_and_never_zero() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..64 {
        let value = random_sequence();
        assert_ne!(value, 0, "RTP-Info seq=0 reads as \"no packet yet\"");
        seen.insert(value);
    }
    assert!(seen.len() > 1, "initial sequences repeated: {seen:?}");
}

#[test]
fn sender_report_ntp_is_utc_not_local() {
    // Embedded boards keep local time in the system clock, so an SR built
    // from it would be 8h ahead of UTC on a UTC+8 device.
    const OFFSET: i64 = 8 * 3_600;
    let seconds = |ntp: u64| ntp >> 32;
    let sr = ntp_now(OFFSET);
    let utc = system_time_to_ntp(
        std::time::SystemTime::now() - Duration::from_secs(OFFSET.unsigned_abs()),
    )
    .unwrap();
    let drift = seconds(sr).abs_diff(seconds(utc));
    assert!(drift <= 1, "sender report is {drift}s away from UTC");
    let local = system_time_to_ntp(std::time::SystemTime::now()).unwrap();
    assert!(
        seconds(local).abs_diff(seconds(sr)) >= OFFSET.unsigned_abs() - 1,
        "the offset was not applied at all"
    );
}
