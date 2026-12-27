//! SRT TSBPD (Time-Stamp Based Packet Delivery) reorder buffer.
//!
//! Implements the receiver-side packet ordering and timing mechanism
//! defined in the SRT specification. Packets arrive potentially out of
//! order over UDP and are held in a buffer until their scheduled
//! delivery time (arrival + TSBPD delay).
use bytes::Bytes;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Default TSBPD delay (receiver buffer depth).
pub const DEFAULT_TSBPD_DELAY_MS: u32 = 120;

/// Maximum forward sequence jump a single packet may cause before it is
/// treated as an anomaly and dropped. Real traffic stays within the flow
/// window (thousands); a jump near half the sequence space would advance
/// the delivery cursor past every in-flight packet.
pub const MAX_GAP_SKIP: u32 = 1 << 20;

/// Largest sequence span accepted from a DROPREQ. A legitimate sender only
/// drops messages around the receiver's reorder window; keeping this bounded
/// stops a forged request from jumping the delivery cursor across the
/// sequence space (the buffer itself is never scanned per sequence number).
pub const MAX_DROP_SPAN: u32 = 1 << 16;

/// Default reorder-buffer memory bound: 120ms at ~17k packets/s (≈2.6Mbps
/// of 188B TS) ≈ 2048 packets; raised for higher-bitrate SRT feeds.
pub const DEFAULT_MAX_BUFFERED: usize = 4096;

/// Default reorder-buffer byte ceiling, in addition to the packet cap:
/// 4096 packets of large payloads would otherwise pin unbounded memory.
pub const DEFAULT_MAX_BUFFERED_BYTES: usize = 8 * 1024 * 1024;

/// A buffered SRT data packet awaiting ordered delivery.
#[derive(Clone, Debug)]
pub struct BufferedPacket {
    /// Packet sequence number.
    pub sequence: u32,
    /// Payload data (typically 188-byte TS packets or fragments).
    pub payload: Bytes,
    /// When this packet was received from the network.
    pub arrival_time: Instant,
    /// When this packet becomes eligible for delivery (sender-clock
    /// timestamp + TSBPD delay, mapped onto the local clock).
    pub deliver_at: Instant,
    /// Whether this is a retransmitted packet.
    pub retransmitted: bool,
}

/// TSBPD reorder buffer state.
pub struct TsbpdBuffer {
    /// Packets sorted by sequence number.
    buffer: BTreeMap<u32, BufferedPacket>,
    /// TSBPD delay before releasing packets.
    delay: Duration,
    /// Hard cap on buffered packets (memory bound for small-RAM IPC:
    /// ~delay×packet_rate×188B worst case; excess arrivals are dropped
    /// instead of letting the reorder map grow without bound).
    max_buffered: usize,
    max_bytes: usize,
    current_bytes: usize,
    /// Next expected sequence number for in-order delivery.
    next_deliver_seq: u32,
    /// Highest sequence number received (for loss detection).
    highest_received: u32,
    /// Whether we've been initialized with a starting sequence.
    initialized: bool,
    /// Local clock anchor for sender-timestamp scheduling.
    base_local: Option<Instant>,
    /// Extended sender timestamp (µs, wrap-extended to 64 bits) anchor.
    base_extended_ts: Option<u64>,
    /// Last raw sender timestamp (µs).
    last_timestamp: u32,
    /// Extended (wrap-free) sender clock in microseconds.
    extended_timestamp: u64,
    /// Count of packets delivered in order.
    delivered_count: u64,
    /// Count of packets dropped (too late).
    dropped_count: u64,
    /// Loss events detected.
    loss_events: u64,
    /// Count of packets skipped by TLPKTDROP.
    skipped_count: u64,
    /// Whether TLPKTDROP skips packets whose play time passed.
    tlpktdrop: bool,
}

impl TsbpdBuffer {
    /// Create a new TSBPD buffer with the given delay and a memory bound
    /// of `max_buffered` packets (`usize::MAX` disables the cap).
    pub fn new(delay_ms: u32, max_buffered: usize) -> Self {
        Self {
            buffer: BTreeMap::new(),
            delay: Duration::from_millis(delay_ms as u64),
            max_buffered,
            max_bytes: DEFAULT_MAX_BUFFERED_BYTES,
            current_bytes: 0,
            next_deliver_seq: 0,
            highest_received: 0,
            initialized: false,
            base_local: None,
            base_extended_ts: None,
            last_timestamp: 0,
            extended_timestamp: 0,
            delivered_count: 0,
            dropped_count: 0,
            loss_events: 0,
            skipped_count: 0,
            tlpktdrop: true,
        }
    }

    /// Create with default delay (120ms).
    pub fn with_default_delay() -> Self {
        Self::new(DEFAULT_TSBPD_DELAY_MS, DEFAULT_MAX_BUFFERED)
    }

    /// Enable or disable TLPKTDROP (default enabled).
    pub fn set_tlpktdrop(&mut self, enabled: bool) {
        self.tlpktdrop = enabled;
    }

    /// Anchor the sender clock: `TsbpdTimeBase = now - handshake_timestamp`.
    ///
    /// `handshake_timestamp` is the timestamp field of the CONCLUSION
    /// control packet, in microseconds since the caller started its
    /// connection. A zero timestamp falls back to the first data packet.
    pub fn set_time_base(&mut self, now: Instant, handshake_timestamp: u32) {
        if handshake_timestamp == 0 {
            return;
        }
        // Delivery time is `now + (packet_ts - handshake_ts) + delay`: the
        // handshake timestamp and the data timestamps share the sender's
        // clock, so both sides of the difference use the same origin. The
        // previous `base_local = now - handshake_ts` form subtracted the
        // handshake offset twice, which made packets look late on arrival and
        // defeated both the reorder buffer and ARQ.
        self.base_local = Some(now);
        self.base_extended_ts = Some(u64::from(handshake_timestamp));
        self.last_timestamp = handshake_timestamp;
        self.extended_timestamp = u64::from(handshake_timestamp);
    }

    /// Initialize the buffer with the first expected sequence number.
    pub fn init(&mut self, initial_seq: u32) {
        self.next_deliver_seq = initial_seq;
        self.highest_received = initial_seq;
        self.initialized = true;
    }

    /// Insert a packet into the reorder buffer.
    ///
    /// `timestamp` is the sender-clock timestamp in microseconds relative to
    /// connection start (SRT data packet header). Scheduling delivery from
    /// the sender clock — instead of the local arrival time — makes the
    /// buffer absorb network jitter instead of reflecting it 1:1.
    ///
    /// Returns `true` if the packet was accepted, `false` if it's a
    /// duplicate or too old (already delivered).
    pub fn push(&mut self, seq: u32, payload: Bytes, timestamp: u32, retransmitted: bool) -> bool {
        if !self.initialized {
            self.init(seq);
        }

        // Reject packets that are too old (before our delivery cursor)
        if seq_before(seq, self.next_deliver_seq) {
            self.dropped_count = self.dropped_count.saturating_add(1);
            return false;
        }

        // Reject absurdly large forward jumps: a single packet must not be
        // able to advance the delivery cursor by a huge amount, which would
        // make every in-flight packet look "too old" afterwards.
        if seq_after(seq, self.next_deliver_seq)
            && seq_distance(self.next_deliver_seq, seq) > MAX_GAP_SKIP
        {
            self.dropped_count = self.dropped_count.saturating_add(1);
            return false;
        }

        // Reject duplicates
        if self.buffer.contains_key(&seq) {
            return false;
        }

        // Memory bound: refuse to grow the reorder map beyond the cap.
        if self.buffer.len() >= self.max_buffered
            || self.current_bytes.saturating_add(payload.len()) > self.max_bytes
        {
            self.dropped_count = self.dropped_count.saturating_add(1);
            return false;
        }

        // Update highest received
        if !self.initialized || seq_after(seq, self.highest_received) {
            self.highest_received = seq;
        }

        let arrival_time = Instant::now();
        // Delivery scheduling: sender-clock timestamp when trustworthy,
        // local arrival time otherwise (e.g. peers that send 0).
        let deliver_at = if timestamp == 0 && self.last_timestamp == 0 {
            arrival_time.checked_add(self.delay).unwrap_or(arrival_time)
        } else {
            // Extend the 32-bit µs timestamp (wraps every ~71 min) into a
            // monotonic 64-bit clock. The delta is interpreted as a signed
            // 32-bit difference so out-of-order arrivals (negative deltas)
            // and wrap-arounds both extend correctly.
            let delta = timestamp.wrapping_sub(self.last_timestamp) as i32 as i64;
            self.extended_timestamp = self.extended_timestamp.wrapping_add(delta as u64);
            self.last_timestamp = timestamp;
            if self.base_local.is_none() {
                self.base_local = Some(arrival_time);
                self.base_extended_ts = Some(self.extended_timestamp);
            }
            let base_local = self.base_local.unwrap_or(arrival_time);
            let base_ts = self.base_extended_ts.unwrap_or(self.extended_timestamp);
            let elapsed = Duration::from_micros(self.extended_timestamp.saturating_sub(base_ts));
            base_local
                .checked_add(elapsed)
                .and_then(|t| t.checked_add(self.delay))
                .unwrap_or(base_local)
        };

        self.current_bytes = self.current_bytes.saturating_add(payload.len());
        self.buffer.insert(
            seq,
            BufferedPacket {
                sequence: seq,
                payload,
                arrival_time,
                deliver_at,
                retransmitted,
            },
        );

        true
    }

    /// Release packets that are ready for delivery.
    ///
    /// A packet is ready when:
    /// 1. It's the next expected sequence AND has been buffered for >= delay, OR
    /// 2. It has been buffered for >= 2x delay (timeout, skip gaps)
    ///
    /// Returns packets in sequence order.
    pub fn pop_ready(&mut self) -> Vec<BufferedPacket> {
        let now = Instant::now();
        let mut ready = Vec::new();

        // Find the smallest sequence in the buffer.
        while let Some((&seq, packet)) = self.buffer.iter().next() {
            if seq == self.next_deliver_seq {
                // In-order: release once the sender-clock delivery time is
                // reached (this absorbs network jitter).
                if now >= packet.deliver_at {
                    let Some(pkt) = self.buffer.remove(&seq) else {
                        break;
                    };
                    self.current_bytes = self.current_bytes.saturating_sub(pkt.payload.len());
                    self.next_deliver_seq = seq.wrapping_add(1);
                    self.delivered_count = self.delivered_count.saturating_add(1);
                    ready.push(pkt);
                } else {
                    break; // not yet time
                }
            } else if seq_after(seq, self.next_deliver_seq) {
                // There is a gap. With TLPKTDROP the missing packets are
                // skipped once the next available packet reached its play
                // time; without it, fall back to a 2x delay timeout.
                let late = if self.tlpktdrop {
                    now >= packet.deliver_at
                } else {
                    now.duration_since(packet.arrival_time)
                        >= self.delay.checked_mul(2).unwrap_or_default()
                };
                if late {
                    let gap = seq_distance(self.next_deliver_seq, seq);
                    if gap > MAX_GAP_SKIP {
                        // Defensive: an anomalous far-jump packet must not
                        // advance the cursor; drop it and keep waiting.
                        let removed_len = packet.payload.len();
                        self.buffer.remove(&seq);
                        self.current_bytes = self.current_bytes.saturating_sub(removed_len);
                        self.dropped_count = self.dropped_count.saturating_add(1);
                        continue;
                    }
                    // Skip the gap: advance cursor and count loss.
                    self.loss_events = self.loss_events.saturating_add(1);
                    self.skipped_count = self.skipped_count.saturating_add(u64::from(gap));
                    self.dropped_count = self.dropped_count.saturating_add(u64::from(gap));
                    self.next_deliver_seq = seq;
                    // Loop again to deliver this packet
                } else {
                    break; // wait for retransmission
                }
            } else {
                // seq before next_deliver_seq: shouldn't happen (filtered in push)
                let removed_len = packet.payload.len();
                self.buffer.remove(&seq);
                self.current_bytes = self.current_bytes.saturating_sub(removed_len);
            }
        }

        ready
    }

    /// Detect sequence gaps and return loss ranges for NAK generation.
    ///
    /// Returns a list of (start, end) inclusive sequence ranges that are missing.
    pub fn detect_losses(&self) -> Vec<(u32, u32)> {
        if !self.initialized || self.buffer.is_empty() {
            return Vec::new();
        }

        let mut losses = Vec::new();
        let mut expected = self.next_deliver_seq;

        for &seq in self.buffer.keys() {
            if seq_after(seq, expected) {
                // Gap from expected to seq-1
                losses.push((expected, seq.wrapping_sub(1)));
            }
            expected = seq.wrapping_add(1);
        }

        losses
    }

    /// Reorder-buffer capacity in packets.
    pub fn capacity(&self) -> usize {
        self.max_buffered
    }

    /// Payload bytes currently retained in the reorder buffer.
    pub fn buffered_bytes(&self) -> usize {
        self.current_bytes
    }

    /// Drop buffered packets in `[first, last]` (DROPREQ).
    ///
    /// Only entries that are actually buffered are visited (the map is bounded
    /// by `max_buffered`), never every sequence number in the range. A range
    /// larger than [`MAX_DROP_SPAN`] is ignored: a forged DROPREQ could
    /// otherwise occupy the single listener loop for minutes, or move the
    /// delivery cursor across the whole sequence space. Returns whether the
    /// request was applied.
    pub fn drop_range(&mut self, first: u32, last: u32) -> bool {
        let span = seq_distance(first, last.wrapping_add(1));
        if span == 0 || span > MAX_DROP_SPAN {
            return false;
        }
        self.buffer
            .retain(|sequence, _| seq_distance(first, *sequence) >= span);
        self.current_bytes = self
            .buffer
            .values()
            .map(|packet| packet.payload.len())
            .sum();
        // Only advance when the cursor itself falls inside the dropped range;
        // packets missing before `first` stay governed by TLPKTDROP and the
        // normal loss recovery path.
        if seq_distance(first, self.next_deliver_seq) < span {
            let skipped = seq_distance(self.next_deliver_seq, last.wrapping_add(1));
            self.next_deliver_seq = last.wrapping_add(1);
            self.skipped_count = self.skipped_count.saturating_add(u64::from(skipped));
            self.dropped_count = self.dropped_count.saturating_add(u64::from(skipped));
        }
        if seq_after(self.next_deliver_seq, self.highest_received) {
            self.highest_received = self.next_deliver_seq;
        }
        true
    }

    /// First unacknowledged sequence number (the SRT ACK field).
    ///
    /// Advanced only when packets are delivered or skipped, so a missing
    /// packet keeps the sender's retransmission window open until TLPKTDROP
    /// decides it is too late.
    pub fn ack_number(&self) -> u32 {
        self.next_deliver_seq
    }

    /// Packets skipped by TLPKTDROP since the connection started.
    pub fn dropped_count(&self) -> u64 {
        self.dropped_count
    }

    pub fn skipped_count(&self) -> u64 {
        self.skipped_count
    }

    /// Number of packets currently buffered.
    pub fn buffered_count(&self) -> usize {
        self.buffer.len()
    }

    /// Statistics snapshot.
    pub fn stats(&self) -> TsbpdStats {
        TsbpdStats {
            buffered: self.buffer.len(),
            delivered: self.delivered_count,
            dropped: self.dropped_count,
            loss_events: self.loss_events,
            skipped: self.skipped_count,
        }
    }
}

/// TSBPD buffer statistics.
#[derive(Clone, Debug, Default)]
pub struct TsbpdStats {
    pub buffered: usize,
    pub delivered: u64,
    pub dropped: u64,
    pub loss_events: u64,
    pub skipped: u64,
}

// --- Sequence number arithmetic (31-bit wraparound) ---

/// SRT sequence numbers are 31-bit on the wire (bit 31 is reserved for the
/// encryption key flag), so sequence arithmetic must wrap at 2^31 rather
/// than at 2^32.
pub const SEQUENCE_MASK: u32 = 0x7FFF_FFFF;

/// Returns true if `a` is "after" `b` in sequence space (wrapping).
pub fn seq_after(a: u32, b: u32) -> bool {
    let distance = a.wrapping_sub(b) & SEQUENCE_MASK;
    distance != 0 && distance < (1 << 30)
}

/// Returns true if `a` is "before" `b` in sequence space (wrapping).
pub fn seq_before(a: u32, b: u32) -> bool {
    seq_after(b, a)
}

/// Distance from `a` to `b` (how many steps from a to reach b).
pub fn seq_distance(a: u32, b: u32) -> u32 {
    b.wrapping_sub(a) & SEQUENCE_MASK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_order_delivery() {
        let mut buf = TsbpdBuffer::new(0, 64); // 0ms delay for testing
        buf.init(100);

        buf.push(100, Bytes::from_static(b"pkt0"), 100000, false);
        buf.push(101, Bytes::from_static(b"pkt1"), 101000, false);
        buf.push(102, Bytes::from_static(b"pkt2"), 102000, false);

        // With 0 delay, all should be immediately ready once their
        // sender-clock delivery times pass (timestamps are 1ms apart).
        std::thread::sleep(Duration::from_millis(5));
        let ready = buf.pop_ready();
        assert_eq!(ready.len(), 3);
        assert_eq!(ready[0].sequence, 100);
        assert_eq!(ready[1].sequence, 101);
        assert_eq!(ready[2].sequence, 102);
        // The ACK field is the first unacknowledged sequence.
        assert_eq!(buf.ack_number(), 103);
    }

    #[test]
    fn out_of_order_reorder() {
        let mut buf = TsbpdBuffer::new(0, 64);
        buf.init(0);

        // Arrive out of order: 2, 0, 1
        buf.push(2, Bytes::from_static(b"pkt2"), 2000, false);
        buf.push(0, Bytes::from_static(b"pkt0"), 0, false);
        buf.push(1, Bytes::from_static(b"pkt1"), 1000, false);

        std::thread::sleep(Duration::from_millis(5));
        let ready = buf.pop_ready();
        assert_eq!(ready.len(), 3);
        assert_eq!(ready[0].sequence, 0);
        assert_eq!(ready[1].sequence, 1);
        assert_eq!(ready[2].sequence, 2);
    }

    #[test]
    fn duplicate_rejected() {
        let mut buf = TsbpdBuffer::new(0, 64);
        buf.init(0);

        assert!(buf.push(0, Bytes::from_static(b"pkt0"), 0, false));
        assert!(!buf.push(0, Bytes::from_static(b"dup"), 0, false)); // duplicate
        assert_eq!(buf.buffered_count(), 1);
    }

    #[test]
    fn loss_detection() {
        let mut buf = TsbpdBuffer::new(50, 64);
        buf.init(0);

        buf.push(0, Bytes::from_static(b"pkt0"), 0, false);
        buf.push(1, Bytes::from_static(b"pkt1"), 1000, false);
        // seq 2 is missing
        buf.push(3, Bytes::from_static(b"pkt3"), 3000, false);

        let losses = buf.detect_losses();
        assert_eq!(losses.len(), 1);
        assert_eq!(losses[0], (2, 2));
    }

    #[test]
    fn gap_timeout_skip() {
        // Use a very short delay so timeout triggers quickly
        let mut buf = TsbpdBuffer::new(1, 64); // 1ms delay, 2ms timeout
        buf.init(0);

        buf.push(0, Bytes::from_static(b"pkt0"), 0, false);
        // seq 1 is lost
        buf.push(2, Bytes::from_static(b"pkt2"), 2000, false);

        // Wait for 2x delay timeout
        std::thread::sleep(Duration::from_millis(5));
        let ready = buf.pop_ready();

        // Should deliver pkt0, then skip gap and deliver pkt2
        assert_eq!(ready.len(), 2);
        assert_eq!(ready[0].sequence, 0);
        assert_eq!(ready[1].sequence, 2);
        assert_eq!(buf.stats().loss_events, 1);
    }

    #[test]
    fn sequence_wrapping() {
        assert!(seq_after(1, 0));
        assert!(seq_after(0, 0x7FFF_FFFF)); // 31-bit wrap
        assert!(seq_before(0x7FFF_FFFF, 0));
        assert!(!seq_before(0, 0x7FFF_FFFF));
        assert!(!seq_after(5, 5)); // equal
        assert_eq!(seq_distance(0x7FFF_FFFE, 1), 3); // 31-bit wrap distance
        assert_eq!(seq_distance(0xFFFF_FFFE, 0x8000_0001), 3);
    }

    #[test]
    fn handshake_time_base_waits_for_tsbpd() {
        let mut buffer = TsbpdBuffer::new(50, 128);
        buffer.set_time_base(Instant::now(), 5_000_000);
        buffer.init(1);
        buffer.push(1, bytes::Bytes::from_static(b"x"), 5_000_000, false);
        assert!(
            buffer.pop_ready().is_empty(),
            "a packet at the handshake timestamp must still wait one TSBPD delay"
        );
    }

    #[test]
    fn gaps_are_reported_for_nak() {
        let mut buffer = TsbpdBuffer::new(50, 128);
        buffer.set_time_base(Instant::now(), 5_000_000);
        buffer.init(1);
        buffer.push(1, bytes::Bytes::from_static(b"a"), 5_000_000, false);
        buffer.push(3, bytes::Bytes::from_static(b"c"), 5_040_000, false);
        assert_eq!(buffer.detect_losses(), vec![(2, 2)]);
    }

    #[test]
    fn drop_range_removes_buffered_packets_and_advances_cursor() {
        let mut buffer = TsbpdBuffer::new(100, 64);
        buffer.init(10);
        for sequence in [10u32, 11, 12, 14] {
            buffer.push(
                sequence,
                bytes::Bytes::from_static(b"x"),
                sequence.wrapping_mul(1_000),
                false,
            );
        }
        // Cursor 10 is before the range: buffered entries go, cursor stays.
        assert!(buffer.drop_range(11, 13));
        assert_eq!(buffer.buffered_count(), 2);
        assert_eq!(buffer.ack_number(), 10);
        // Cursor inside the range (and wrap-safe): it advances past the drop.
        assert!(buffer.drop_range(10, 10));
        assert_eq!(buffer.buffered_count(), 1);
        assert_eq!(buffer.ack_number(), 11);
        assert_eq!(buffer.stats().skipped, 1);
    }

    #[test]
    fn drop_range_rejects_oversized_span() {
        let mut buffer = TsbpdBuffer::new(100, 64);
        buffer.init(0);
        buffer.push(0, bytes::Bytes::from_static(b"x"), 0, false);
        // A forged DROPREQ must neither scan the sequence space nor move the
        // cursor: this returns immediately.
        assert!(!buffer.drop_range(0, 0x7FFF_FFFF));
        assert!(!buffer.drop_range(0, 0x20000), "span above MAX_DROP_SPAN");
        assert_eq!(buffer.ack_number(), 0);
        assert_eq!(buffer.buffered_count(), 1);
        // A full-space wrapped range is also rejected (span 0).
        assert!(!buffer.drop_range(5, 4));
    }

    #[test]
    fn drop_range_wraps_across_31bit_sequence_boundary() {
        let mut buffer = TsbpdBuffer::new(100, 64);
        buffer.init(0x7FFF_FFFE);
        for sequence in [0x7FFF_FFFEu32, 0x7FFF_FFFF] {
            buffer.push(
                sequence,
                bytes::Bytes::from_static(b"x"),
                sequence.wrapping_mul(1_000),
                false,
            );
        }
        assert!(buffer.drop_range(0x7FFF_FFFF, 0));
        assert_eq!(buffer.buffered_count(), 1);
        assert_eq!(buffer.ack_number(), 0x7FFF_FFFE);
        assert!(buffer.drop_range(0x7FFF_FFFE, 0x7FFF_FFFE));
        assert_eq!(buffer.ack_number(), 0x7FFF_FFFF);
    }
}
