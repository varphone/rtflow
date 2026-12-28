use super::*;

/// SRT connection state machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConnState {
    /// Data transfer active.
    Established,
    /// Shutdown requested, draining.
    Closing,
}

/// Per-connection receiver state.
pub struct SrtConnection {
    /// Peer socket ID (destination for our packets).
    pub(super) peer_socket_id: u32,
    /// Our socket ID (destination for the peer's packets).
    pub(super) local_socket_id: u32,
    /// Connection start time for timestamp calculation.
    pub(super) start_time: Instant,
    pub(super) state: ConnState,
    /// TSBPD reorder buffer.
    pub(super) tsbpd: TsbpdBuffer,
    /// TS demuxer for this connection.
    pub(super) demuxer: ts_demux::TsStreamDemuxer,
    /// Mount path for this stream.
    pub(super) mount_path: Option<String>,
    /// Whether the mount has been registered.
    pub(super) mount_registered: bool,
    /// Track IDs in the description the mount was registered/updated
    /// with; a change means the demuxer discovered tracks late
    /// (e.g. teletext/synthetic captions) and the mount must be updated.
    pub(super) registered_track_ids: Vec<u8>,
    /// Cached mount for this connection.
    pub(super) mount: Option<Arc<rtflow_mount::Mount>>,
    /// Publisher lease held for the lifetime of the connection, so the mount
    /// reports `publisher_connected`.
    pub(super) publisher: Option<rtflow_mount::LocalPublisher>,
    /// AES-CTR receiver state when the connection is encrypted.
    pub(super) crypto: Option<crate::crypto::SessionCrypto>,
    /// Retransmitted packets received.
    pub(super) retransmitted: u64,
    /// Packets dropped because they were not decryptable.
    pub(super) undecryptable: u64,
    /// Raw Stream ID from the handshake (may carry `?token=...`).
    pub(super) stream_id: Option<String>,
    /// Peer capabilities negotiated in HSREQ.
    pub(super) peer_caps: HandshakeInfo,
    /// Negotiated receiver latency, milliseconds.
    pub(super) latency_ms: u32,
    pub(super) last_recv_time: Instant,
    pub(super) last_sent_time: Instant,
    pub(super) last_keepalive_time: Instant,
    /// Last ACK / NAK send times.
    pub(super) last_ack_time: Instant,
    pub(super) last_nak_time: Instant,
    /// Throttles the O(buffer) loss-gap scan in maintenance (≤ nak interval).
    pub(super) last_loss_scan: Instant,
    /// Packets accepted since the last ACK.
    pub(super) pkts_since_ack: u32,
    /// Monotonic ACK sequence (starts at 1).
    pub(super) ack_seq: u32,
    /// ACK sequence and send time awaiting ACKACK (RTT probe).
    pub(super) last_ack_sent: Option<(u32, Instant)>,
    /// Smoothed RTT / variance in microseconds.
    pub(super) rtt_us: u32,
    pub(super) rtt_var_us: u32,
    /// Receive counters for ACK rate estimates.
    pub(super) packets_received: u64,
    pub(super) bytes_received: u64,
    /// Loss ranges already reported via NAK.
    pub(super) last_nak_losses: Vec<(u32, u32)>,
    /// Consecutive NAKs sent for an unchanged loss set (exponential backoff).
    pub(super) nak_repeats: u8,
    /// TSBPD delivered packets since the last ACK, so the ACK number still
    /// advances when no new packets arrive afterwards.
    pub(super) ack_pending: bool,
}

/// Retry interval for a repeated NAK of an unchanged loss set: base * 2^n,
/// capped at one second so losses are still recovered promptly.
pub(super) fn nak_retry_interval(base_ms: u64, repeats: u8) -> std::time::Duration {
    let factor = 1u64 << u32::from(repeats.min(5));
    std::time::Duration::from_millis(base_ms.max(1).saturating_mul(factor).min(1_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_nak_interval_backs_off_with_a_cap() {
        assert_eq!(nak_retry_interval(20, 0).as_millis(), 20);
        assert_eq!(nak_retry_interval(20, 1).as_millis(), 40);
        assert_eq!(nak_retry_interval(20, 3).as_millis(), 160);
        assert_eq!(nak_retry_interval(20, 20).as_millis(), 640);
        assert_eq!(nak_retry_interval(500, 5).as_millis(), 1_000);
    }
}

/// Capabilities negotiated during the handshake.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct HandshakeInfo {
    pub(super) srt_version: u32,
    pub(super) flags: u32,
    pub(super) recv_latency_ms: u16,
    pub(super) send_latency_ms: u16,
}
