
use super::{MediaCrypto, RetransmitCache, retransmit_cached};
use bytes::Bytes;

#[test]
fn rtp_cache_retains_recent_packets_and_evicts_oldest() {
    let mut cache = RetransmitCache::new(2);
    cache.insert(1, Bytes::from_static(b"one"), None);
    cache.insert(2, Bytes::from_static(b"two"), None);
    assert_eq!(cache.get(1).as_deref(), Some(&b"one"[..]));
    cache.insert(3, Bytes::from_static(b"three"), None);
    assert!(cache.get(1).is_none());
    assert_eq!(cache.get(2).as_deref(), Some(&b"two"[..]));
    assert_eq!(cache.get(3).as_deref(), Some(&b"three"[..]));
}

#[test]
fn rtx_packet_carries_original_sequence_in_osn() {
    let original = rtflow_rtp::RtpPacket {
        header: rtflow_rtp::RtpHeader {
            marker: true,
            payload_type: 96,
            sequence: 100,
            timestamp: 9000,
            ssrc: 7,
        },
        payload: bytes::Bytes::from_static(b"payload"),
    };
    let rtx = rtflow_media::RtxConfig {
        payload_type: 97,
        ssrc: 99,
        apt: 96,
    };
    let wire = super::build_rtx_packet(&original, rtx, 5);
    let parsed = rtflow_rtp::RtpPacket::parse(wire).unwrap();
    assert_eq!(parsed.header.payload_type, 97);
    assert_eq!(parsed.header.sequence, 5);
    assert_eq!(parsed.header.timestamp, 9000);
    assert_eq!(parsed.header.ssrc, 99);
    assert_eq!(&parsed.payload[..2], &100u16.to_be_bytes());
    assert_eq!(&parsed.payload[2..], b"payload");
}

#[tokio::test]
async fn retransmit_cache_sends_requested_packets() {
    let receiver = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sender = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = receiver.local_addr().unwrap();
    let mut cache = RetransmitCache::new(8);
    cache.insert(7, Bytes::from_static(b"packet"), None);
    let (packets, octets) = retransmit_cached(
        &cache,
        &sender,
        target,
        &[7, 8],
        None,
        &mut 0,
        &mut MediaCrypto::default(),
    )
    .await;
    assert_eq!((packets, octets), (1, 6));
    let mut buffer = [0u8; 32];
    let (size, _) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        receiver.recv_from(&mut buffer),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(&buffer[..size], b"packet");
}

#[test]
fn rtp_cache_evicts_by_byte_budget() {
    let mut cache = RetransmitCache::new(16);
    let megabyte = Bytes::from(vec![0u8; 1024 * 1024]);
    cache.insert(1, megabyte.clone(), None);
    cache.insert(2, megabyte.clone(), None);
    cache.insert(3, megabyte, None);
    assert!(cache.get(1).is_none());
    assert!(cache.get(2).is_some());
    assert!(cache.get(3).is_some());
}

#[test]
fn rtp_cache_normalizes_zero_capacity_without_panicking() {
    let mut cache = RetransmitCache::new(0);
    cache.insert(7, Bytes::from_static(b"packet"), None);
    assert!(cache.get(7).is_some());
}
