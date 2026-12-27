//! Bounded RTP reordering, duplicate suppression and sequence wrap handling.
//!
//! Reordering is kept in a fixed-size ring indexed by `sequence & mask`. The
//! previous implementation used a `BTreeMap`, which allocates and frees a node
//! per received packet and re-scans the tree whenever the earliest deadline is
//! released; a ring does neither, which matters because this runs once per RTP
//! packet per tracked stream.
use super::RtpPacket;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JitterBufferConfig {
    pub max_packets: usize,
    pub max_reorder_window: u16,
    pub max_delay: Duration,
}
impl Default for JitterBufferConfig {
    fn default() -> Self {
        Self {
            max_packets: 128,
            max_reorder_window: 64,
            // 40ms is enough for typical LAN/edge jitter while keeping the
            // live edge close; 100ms added a fixed latency even when the
            // network had none.
            max_delay: Duration::from_millis(40),
        }
    }
}

#[derive(Debug)]
struct Pending {
    sequence: u16,
    arrival: Instant,
    packet: RtpPacket,
}

#[derive(Debug)]
pub struct JitterBuffer {
    config: JitterBufferConfig,
    next: Option<u16>,
    slots: Box<[Option<Pending>]>,
    mask: usize,
    pending: usize,
    /// Cached (arrival + max_delay, sequence) of the earliest deadline.
    earliest: Option<(Instant, u16)>,
    /// The cached earliest entry was taken; recompute lazily on demand
    /// instead of scanning every slot after each in-order packet.
    earliest_dirty: bool,
    primed: bool,
}
impl JitterBuffer {
    pub fn new(config: JitterBufferConfig) -> Self {
        let capacity = config.max_packets.clamp(2, 1 << 15).next_power_of_two();
        Self {
            config,
            next: None,
            slots: (0..capacity).map(|_| None).collect(),
            mask: capacity.saturating_sub(1),
            pending: 0,
            earliest: None,
            earliest_dirty: false,
            primed: false,
        }
    }

    fn index(&self, sequence: u16) -> usize {
        (sequence as usize) & self.mask
    }

    fn slot(&self, sequence: u16) -> Option<&Pending> {
        self.slots
            .get(self.index(sequence))?
            .as_ref()
            .filter(|pending| pending.sequence == sequence)
    }

    fn contains(&self, sequence: u16) -> bool {
        self.slot(sequence).is_some()
    }

    /// Hint the expected first sequence from RTSP `RTP-Info` so the first
    /// packet is released immediately instead of being treated as a gap.
    pub fn prime(&mut self, sequence: u16) {
        if self.next.is_none() {
            self.next = Some(sequence);
            self.primed = true;
        }
    }

    pub fn push(&mut self, packet: RtpPacket) -> Vec<RtpPacket> {
        let mut out = Vec::new();
        self.push_into(packet, &mut out);
        out
    }

    /// Append releasable packets to `out` (cleared by the caller between
    /// calls) and stamp arrival with the caller's clock reading, so a
    /// receive loop can share one `Instant` across jitter/NACK/quality.
    pub fn push_into(&mut self, packet: RtpPacket, out: &mut Vec<RtpPacket>) {
        self.push_at(packet, Instant::now(), out);
    }

    pub fn push_at(&mut self, packet: RtpPacket, arrival: Instant, out: &mut Vec<RtpPacket>) {
        let sequence = packet.header.sequence;
        // RTP-Info is a hint, not a hard drop rule: if the first packet does
        // not use the announced sequence (stale cache, restarted sender),
        // fall back to normal "first packet wins" behaviour.
        if self.primed {
            self.primed = false;
            if self.next != Some(sequence) {
                self.next = Some(sequence);
            }
        }
        let expected = *self.next.get_or_insert(sequence);
        let distance = sequence.wrapping_sub(expected);
        if distance >= 0x8000 || self.contains(sequence) {
            return;
        }
        let deadline = arrival
            .checked_add(self.config.max_delay)
            .unwrap_or(arrival);
        if !self.earliest_dirty && self.earliest.is_none_or(|(current, _)| deadline < current) {
            self.earliest = Some((deadline, sequence));
        }
        let index = self.index(sequence);
        // The ring is ordered by sequence, so the slot being replaced always
        // holds the packet one full window older.
        if let Some(slot) = self.slots.get_mut(index) {
            if slot.is_none() {
                self.pending = self.pending.saturating_add(1);
            }
            *slot = Some(Pending {
                sequence,
                arrival,
                packet,
            });
        }
        if self.pending > self.config.max_packets
            || distance > self.config.max_reorder_window
            || (!self.contains(expected) && self.is_expired())
        {
            self.advance_to_nearest();
        }
        self.drain_contiguous_into(out)
    }

    /// Releases packets after `max_delay` even when no newer RTP packet arrives.
    /// Callers should invoke this from a timer while a stream is active.
    pub fn drain_expired(&mut self) -> Vec<RtpPacket> {
        let mut out = Vec::new();
        self.drain_expired_into(&mut out);
        out
    }

    pub fn drain_expired_into(&mut self, out: &mut Vec<RtpPacket>) {
        let Some(expected) = self.next else {
            return;
        };
        if !self.contains(expected) && self.is_expired() {
            self.advance_to_nearest();
        }
        self.drain_contiguous_into(out)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let expected = self.next?;
        if self.contains(expected) {
            return Some(Instant::now());
        }
        self.earliest_deadline().map(|(deadline, _)| deadline)
    }

    pub fn reset(&mut self) {
        self.next = None;
        for slot in self.slots.iter_mut() {
            *slot = None;
        }
        self.pending = 0;
        self.earliest = None;
        self.earliest_dirty = false;
    }

    fn earliest_deadline(&self) -> Option<(Instant, u16)> {
        if self.earliest_dirty {
            self.slots
                .iter()
                .flatten()
                .map(|pending| {
                    (
                        pending
                            .arrival
                            .checked_add(self.config.max_delay)
                            .unwrap_or(pending.arrival),
                        pending.sequence,
                    )
                })
                .min_by_key(|(deadline, _)| *deadline)
        } else {
            self.earliest
        }
    }

    fn is_expired(&self) -> bool {
        self.earliest_deadline()
            .is_some_and(|(deadline, _)| deadline <= Instant::now())
    }

    fn advance_to_nearest(&mut self) {
        let Some(expected) = self.next else {
            return;
        };
        if let Some(candidate) = self
            .slots
            .iter()
            .flatten()
            .map(|pending| pending.sequence)
            .min_by_key(|sequence| sequence.wrapping_sub(expected))
        {
            self.next = Some(candidate);
        }
    }

    fn take(&mut self, sequence: u16) -> Option<RtpPacket> {
        let index = self.index(sequence);
        let slot = self.slots.get(index)?.as_ref()?;
        if slot.sequence != sequence {
            return None;
        }
        let pending = self.slots.get_mut(index)?.take()?;
        self.pending = self.pending.saturating_sub(1);
        Some(pending.packet)
    }

    fn drain_contiguous_into(&mut self, out: &mut Vec<RtpPacket>) {
        while let Some(next) = self.next {
            let Some(packet) = self.take(next) else {
                break;
            };
            if !self.earliest_dirty && self.earliest.is_some_and(|(_, sequence)| sequence == next) {
                self.earliest = None;
                self.earliest_dirty = true;
            }
            out.push(packet);
            self.next = Some(next.wrapping_add(1));
        }
    }
}
