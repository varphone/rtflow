//! SRT sender (caller → listener): push MPEG-TS or arbitrary payloads.
//!
//! The caller handshake is shared with [`SrtCaller`](crate::SrtCaller); this
//! role additionally packetises the payload, keeps a retransmission window,
//! answers NAK/ACK, and advertises TSBPD sends via the standard HSREQ flags.
use crate::SrtConnectionStats;
use crate::caller::{SrtCallerConfig, connect_handshake};
use crate::crypto::SessionCrypto;
use crate::handshake::{SRT_CMD_KMREQ, SRT_CMD_KMRSP};
use crate::packet::{
    ControlPacket, ControlType, SrtPacket, ackack_packet, encode_control_packet,
    encode_data_header, keepalive_packet, parse_ack, parse_nak_loss_list, parse_packet_borrowed,
    shutdown_packet, user_defined_packet,
};
use bytes::{Bytes, BytesMut};
use rtflow_core::error::{Error, Result};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tracing::{debug, info};

const MAX_NAK_SPAN: u32 = 1 << 20;

/// Retained retransmission-window byte ceiling, in addition to the
/// packet-count flow window.
const MAX_SEND_BUFFER_BYTES: usize = 16 * 1024 * 1024;

/// Sentences to retransmit for a NAK range, capped and independent of the
/// numeric span: the buffer is bounded by the send window, so iterate it
/// instead of walking `start..=end` (a forged NAK could otherwise stall the
/// sender for minutes).
fn nak_sequences(buffer: &VecDeque<SentPacket>, losses: &[(u32, u32)]) -> Vec<u32> {
    let mut ranges = Vec::with_capacity(losses.len());
    for &(start, end) in losses {
        let span = crate::tsbpd::seq_distance(start, end.wrapping_add(1));
        if span == 0 || span > MAX_NAK_SPAN {
            debug!(start, end, span, "SRT sender: ignoring oversized NAK range");
            continue;
        }
        ranges.push((start, span));
    }
    if ranges.is_empty() {
        return Vec::new();
    }
    // Single pass over the window: each buffered packet is matched against
    // the (few) loss ranges once, instead of rescanning per range.
    let mut out = Vec::new();
    for packet in buffer {
        if ranges
            .iter()
            .any(|&(start, span)| crate::tsbpd::seq_distance(start, packet.sequence) < span)
        {
            out.push(packet.sequence);
        }
    }
    out
}

struct SentPacket {
    sequence: u32,
    timestamp: u32,
    position: u8,
    message_number: u32,
    payload: Bytes,
}

/// SRT sender connected to a listener.
pub struct SrtSender {
    socket: UdpSocket,
    remote: SocketAddr,
    local_id: u32,
    peer_id: u32,
    started: Instant,
    crypto: Option<SessionCrypto>,
    payload_size: usize,
    next_sequence: u32,
    next_message: u32,
    buffer: VecDeque<SentPacket>,
    buffer_bytes: usize,
    last_ack: u32,
    have_ack: bool,
    rtt_us: u32,
    last_recv: Instant,
    last_sent: Instant,
    closed: bool,
    bytes_sent: u64,
    packets_sent: u64,
    retransmits: u64,
    stream_id: Option<String>,
    latency_ms: u32,
    max_inflight: usize,
    key_refresh_packets: u32,
    key_packets: u32,
    /// Time the currently pending KMREQ was sent; the new key is only used
    /// for outgoing packets after the peer's KMRSP acknowledges it.
    pending_key_refresh: Option<Instant>,
    /// Last time the peer advanced its ACK; used to retransmit the tail when
    /// the last packet(s) of a message were lost and no later packet exists
    /// to reveal the gap through a NAK.
    last_ack_progress: Instant,
    tail_backoff: Duration,
    srt_version: u32,
    /// Reused datagram buffer for transmit (header + payload).
    wire: BytesMut,
}

const MAX_SEND_BUFFER: usize = 8192;

impl SrtSender {
    /// Connect and complete the HSv5 handshake.
    pub async fn connect(config: SrtCallerConfig) -> Result<Self> {
        let outcome = connect_handshake(&config).await?;
        let now = Instant::now();
        info!(
            remote = %config.remote,
            stream_id = ?config.stream_id,
            encrypted = outcome.crypto.is_some(),
            "SRT sender: connected"
        );
        let mut sender = Self {
            socket: outcome.socket,
            remote: outcome.remote,
            local_id: outcome.local_id,
            peer_id: outcome.peer_id,
            started: now,
            crypto: outcome.crypto,
            payload_size: config
                .payload_size
                .clamp(188, (config.mtu as usize).saturating_sub(16)),
            next_sequence: outcome.initial_sequence,
            next_message: 1,
            buffer: VecDeque::new(),
            buffer_bytes: 0,
            last_ack: 1,
            have_ack: false,
            rtt_us: 0,
            last_recv: now,
            last_sent: now,
            closed: false,
            bytes_sent: 0,
            packets_sent: 0,
            retransmits: 0,
            stream_id: config.stream_id.clone(),
            latency_ms: config.latency_ms,
            max_inflight: config.flow_window.clamp(64, 8192) as usize,
            key_refresh_packets: config.key_refresh_packets,
            key_packets: 0,
            srt_version: outcome.srt_version,
            wire: BytesMut::new(),
            pending_key_refresh: None,
            last_ack_progress: now,
            tail_backoff: Duration::from_millis(100),
        };
        // Consume any immediate handshake leftovers (e.g. duplicate conclusion).
        sender.poll_inbound().await?;
        Ok(sender)
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn encrypted(&self) -> bool {
        self.crypto.is_some()
    }

    /// Send one payload as an SRT message (split into MTU-sized packets).
    pub async fn send(&mut self, data: &[u8]) -> Result<()> {
        if self.closed {
            return Err(Error::Closed);
        }
        self.poll_inbound().await?;
        if data.is_empty() {
            return Ok(());
        }
        let timestamp = self.started.elapsed().as_micros() as u32;
        let message_number = self.next_message;
        self.next_message = self.next_message.saturating_add(1) & 0x03FF_FFFF;
        let chunks: Vec<&[u8]> = data.chunks(self.payload_size).collect();
        let count = chunks.len();
        for (index, chunk) in chunks.into_iter().enumerate() {
            self.wait_for_inflight().await?;
            let position = match (index, count) {
                (0, 1) => 3,                             // single
                (0, _) => 2,                             // first
                (i, n) if i.saturating_add(1) == n => 1, // last
                _ => 0,                                  // middle
            };
            let sequence = self.next_sequence;
            self.next_sequence = self.next_sequence.wrapping_add(1) & 0x7FFF_FFFF;
            self.transmit(sequence, timestamp, position, message_number, chunk, false)
                .await?;
            self.buffer_bytes = self.buffer_bytes.saturating_add(chunk.len());
            self.buffer.push_back(SentPacket {
                sequence,
                timestamp,
                position,
                message_number,
                payload: Bytes::copy_from_slice(chunk),
            });
            self.trim_buffer();
            self.key_packets = self.key_packets.wrapping_add(1);
            if self.key_refresh_packets > 0
                && self.key_packets >= self.key_refresh_packets
                && self.crypto.is_some()
                && self.pending_key_refresh.is_none()
            {
                self.refresh_key().await?;
            }
        }
        Ok(())
    }

    /// Keep the unacknowledged window bounded so a fast producer cannot
    /// overrun the receiver's flow window.
    async fn wait_for_inflight(&mut self) -> Result<()> {
        if self.buffer.len() < self.max_inflight && self.buffer_bytes < MAX_SEND_BUFFER_BYTES {
            return Ok(());
        }
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(5))
            .unwrap_or_else(Instant::now);
        while self.buffer.len() >= self.max_inflight || self.buffer_bytes >= MAX_SEND_BUFFER_BYTES {
            if Instant::now() >= deadline {
                return Err(Error::Srt("SRT sender: flow window timeout".into()));
            }
            self.poll_inbound().await?;
            self.retransmit_tail_if_due().await?;
            if self.buffer.len() < self.max_inflight && self.buffer_bytes < MAX_SEND_BUFFER_BYTES {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        Ok(())
    }

    async fn refresh_key(&mut self) -> Result<()> {
        let Some(crypto) = self.crypto.as_mut() else {
            return Ok(());
        };
        let message = match crypto.refresh() {
            Ok(message) => message,
            Err(error) => {
                debug!(%error, "SRT sender: key refresh skipped");
                self.key_packets = 0;
                return Ok(());
            }
        };
        // Keep sending with the current key until KMRSP arrives; the peer
        // already accepts both keys during the switch window.
        self.pending_key_refresh = Some(Instant::now());
        self.key_packets = 0;
        let timestamp = self.started.elapsed().as_micros() as u32;
        let packet =
            user_defined_packet(SRT_CMD_KMREQ, Bytes::from(message), self.peer_id, timestamp);
        self.send_control(&packet).await;
        info!(peer = %self.remote, "SRT sender: key refreshed");
        Ok(())
    }

    async fn transmit(
        &mut self,
        sequence: u32,
        timestamp: u32,
        position: u8,
        message_number: u32,
        payload: &[u8],
        retransmitted: bool,
    ) -> Result<()> {
        let key_flags = self.crypto.as_ref().map_or(0, |crypto| crypto.key_flags());
        let header = encode_data_header(
            sequence,
            position,
            true,
            retransmitted,
            key_flags,
            message_number,
            timestamp,
            self.peer_id,
        );
        let mut wire = std::mem::take(&mut self.wire);
        wire.clear();
        wire.extend_from_slice(&header);
        let payload_start = wire.len();
        wire.extend_from_slice(payload);
        if let Some(crypto) = &self.crypto
            && !wire
                .get_mut(payload_start..)
                .is_some_and(|slice| crypto.encrypt(sequence, slice))
        {
            self.wire = wire;
            return Err(Error::Srt("SRT sender: encryption key missing".into()));
        }
        let result = self.socket.send_to(&wire, self.remote).await;
        self.wire = wire;
        result.map_err(|error| Error::Srt(format!("SRT sender send: {error}")))?;
        self.last_sent = Instant::now();
        self.packets_sent = self.packets_sent.saturating_add(1);
        self.bytes_sent = self.bytes_sent.saturating_add(payload.len() as u64);
        if retransmitted {
            self.retransmits = self.retransmits.saturating_add(1);
        }
        Ok(())
    }

    fn trim_buffer(&mut self) {
        if self.have_ack {
            while let Some(front) = self.buffer.front() {
                if seq_before(front.sequence, self.last_ack) {
                    let removed_len = front.payload.len();
                    self.buffer.pop_front();
                    self.buffer_bytes = self.buffer_bytes.saturating_sub(removed_len);
                } else {
                    break;
                }
            }
            if self.buffer.len() > MAX_SEND_BUFFER {
                let excess = self.buffer.len().saturating_sub(MAX_SEND_BUFFER);
                let removed: usize = self.buffer.drain(..excess).map(|p| p.payload.len()).sum();
                self.buffer_bytes = self.buffer_bytes.saturating_sub(removed);
            }
            while self.buffer_bytes > MAX_SEND_BUFFER_BYTES && self.buffer.len() > 1 {
                if let Some(evicted) = self.buffer.pop_front() {
                    self.buffer_bytes = self.buffer_bytes.saturating_sub(evicted.payload.len());
                }
            }
        }
    }

    /// Process ACK/NAK/keepalive and answer ACKs.
    pub async fn poll_inbound(&mut self) -> Result<()> {
        let mut buffer = vec![0u8; 2048];
        loop {
            match self.socket.try_recv_from(&mut buffer) {
                Ok((size, _peer)) => {
                    self.last_recv = Instant::now();
                    let data = Bytes::copy_from_slice(buffer.get(..size).unwrap_or(&[]));
                    let Some(SrtPacket::Control(ctrl)) = parse_packet_borrowed(data) else {
                        continue;
                    };
                    self.handle_control(&ctrl).await?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => {
                    return Err(Error::Srt(format!("SRT sender recv: {error}")));
                }
            }
        }
        Ok(())
    }

    async fn handle_control(&mut self, ctrl: &ControlPacket) -> Result<()> {
        // Control packets must target the socket id we were assigned.
        if ctrl.socket_id != 0 && ctrl.socket_id != self.local_id {
            debug!(
                socket_id = ctrl.socket_id,
                "SRT sender: control for another socket"
            );
            return Ok(());
        }
        match ctrl.control_type {
            ControlType::Ack => {
                if let Some(fields) = parse_ack(ctrl) {
                    if fields.last_ack_sequence != self.last_ack {
                        self.last_ack_progress = Instant::now();
                        self.tail_backoff = Duration::from_millis(100)
                            .max(Duration::from_micros(u64::from(fields.rtt_us) * 2));
                    }
                    self.last_ack = fields.last_ack_sequence;
                    self.have_ack = true;
                    self.rtt_us = fields.rtt_us;
                    self.trim_buffer();
                    // A full ACK must be acknowledged for the receiver's RTT.
                    if ctrl.data.len() >= 28 {
                        let ackack =
                            ackack_packet(fields.ack_sequence, self.peer_id, ctrl.timestamp);
                        self.send_control(&ackack).await;
                    }
                }
            }
            ControlType::Nak => {
                let losses = parse_nak_loss_list(&ctrl.data);
                let sequences = nak_sequences(&self.buffer, &losses);
                let index_by_sequence: HashMap<u32, usize> = self
                    .buffer
                    .iter()
                    .enumerate()
                    .map(|(index, packet)| (packet.sequence, index))
                    .collect();
                for sequence in sequences {
                    let Some(&index) = index_by_sequence.get(&sequence) else {
                        continue;
                    };
                    let Some(packet) = self.buffer.get(index) else {
                        continue;
                    };
                    let (timestamp, position, message_number) =
                        (packet.timestamp, packet.position, packet.message_number);
                    let payload = packet.payload.clone();
                    self.transmit(
                        sequence,
                        timestamp,
                        position,
                        message_number,
                        &payload,
                        true,
                    )
                    .await?;
                }
            }
            ControlType::Keepalive => {
                let timestamp = self.started.elapsed().as_micros() as u32;
                let packet = keepalive_packet(self.peer_id, timestamp);
                self.send_control(&packet).await;
            }
            ControlType::Shutdown => {
                info!(remote = %self.remote, "SRT sender: peer shutdown");
                self.closed = true;
                return Err(Error::Closed);
            }
            ControlType::PeerError => {
                self.closed = true;
                return Err(Error::Closed);
            }
            ControlType::UserDefined => {
                if ctrl.type_specific == SRT_CMD_KMRSP {
                    if self.pending_key_refresh.take().is_some() {
                        if let Some(crypto) = self.crypto.as_mut() {
                            crypto.switch_to_odd();
                        }
                        info!(peer = %self.remote, "SRT sender: KMRSP acknowledged, switched to new key");
                    } else {
                        debug!(peer = %self.remote, "SRT sender: KMRSP without a pending refresh");
                    }
                } else {
                    debug!(peer = %self.remote, subtype = ctrl.type_specific, "SRT sender: KM response");
                }
            }
            ControlType::AckAck | ControlType::DropReq | ControlType::Handshake => {}
            _ => {
                debug!(remote = %self.remote, kind = ?ctrl.control_type, "SRT sender: control");
            }
        }
        Ok(())
    }

    async fn send_control(&mut self, packet: &ControlPacket) {
        let encoded = encode_control_packet(packet);
        if self.socket.send_to(&encoded, self.remote).await.is_ok() {
            self.last_sent = Instant::now();
        }
    }

    /// Keepalive when idle, process inbound, and drop acknowledged packets.
    pub async fn tick(&mut self) -> Result<()> {
        self.poll_inbound().await?;
        if let Some(sent) = self.pending_key_refresh
            && sent.elapsed() >= Duration::from_secs(1)
        {
            // KMRSP was lost; regenerate and resend the KMREQ.
            self.refresh_key().await?;
        }
        if self.last_sent.elapsed() >= Duration::from_secs(1) {
            let timestamp = self.started.elapsed().as_micros() as u32;
            let packet = keepalive_packet(self.peer_id, timestamp);
            self.send_control(&packet).await;
        }
        self.retransmit_tail_if_due().await?;
        self.trim_buffer();
        Ok(())
    }

    /// The last packet(s) of a message can be lost without any later packet
    /// revealing the gap, so no NAK is generated. When the receiver's ACK has
    /// not advanced for a while, retransmit the oldest unacknowledged packet.
    async fn retransmit_tail_if_due(&mut self) -> Result<()> {
        if self.buffer.is_empty() || self.last_ack_progress.elapsed() < self.tail_backoff {
            return Ok(());
        }
        let Some(packet) = self.buffer.front() else {
            return Ok(());
        };
        let (sequence, timestamp, position, message_number, payload) = (
            packet.sequence,
            packet.timestamp,
            packet.position,
            packet.message_number,
            packet.payload.clone(),
        );
        self.transmit(
            sequence,
            timestamp,
            position,
            message_number,
            &payload,
            true,
        )
        .await?;
        self.last_ack_progress = Instant::now();
        self.tail_backoff = self
            .tail_backoff
            .checked_mul(2)
            .unwrap_or(Duration::from_secs(1))
            .min(Duration::from_secs(1));
        Ok(())
    }

    /// Current sender statistics.
    pub fn stats(&self) -> SrtConnectionStats {
        SrtConnectionStats {
            peer: self.remote,
            stream_id: self.stream_id.clone(),
            mount: None,
            encrypted: self.crypto.is_some(),
            latency_ms: self.latency_ms,
            rtt_us: self.rtt_us,
            packets_received: 0,
            bytes_received: 0,
            bytes_sent: self.bytes_sent,
            delivered: self.packets_sent,
            skipped: 0,
            loss_events: 0,
            retransmitted: self.retransmits,
            undecryptable: 0,
            duration_secs: self.started.elapsed().as_secs(),
            srt_version: self.srt_version,
        }
    }

    /// Send SHUTDOWN and release the socket.
    pub async fn close(mut self) -> Result<()> {
        let timestamp = self.started.elapsed().as_micros() as u32;
        let packet = shutdown_packet(self.peer_id, timestamp);
        self.send_control(&packet).await;
        self.closed = true;
        Ok(())
    }
}

fn seq_before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(sequence: u32) -> SentPacket {
        SentPacket {
            sequence,
            timestamp: 0,
            position: 3,
            message_number: 1,
            payload: Bytes::from_static(&[0, 0, 0, 0]),
        }
    }

    #[test]
    fn nak_sequences_ignore_oversized_ranges_and_walk_only_the_buffer() {
        let buffer: VecDeque<SentPacket> = [10u32, 11, 12, 13, 14].into_iter().map(sent).collect();
        assert_eq!(nak_sequences(&buffer, &[(11, 12)]), vec![11, 12]);
        // A forged enormous range is skipped instead of looping billions of
        // sequence numbers.
        assert!(nak_sequences(&buffer, &[(0, 0x7000_0000)]).is_empty());
    }
}
