use super::{
    control::{ControlTransport, control_task, effective_keep_alive},
    emit_client_event,
    options::ClientOptions,
    session::{PlaySession, SessionParts},
    wire::{
        process_expired_jitter, process_rtp_packet_at, request, response_session_id,
        response_session_timeout, unwrap_rtx, unwrap_rtx_config,
    },
};
use rtflow_core::{
    error::{Error, Result},
    identity::SessionId,
    observe::ClientEvent,
};
use rtflow_media::{AccessUnit, MediaDescription};
use rtflow_rtcp::{Packet as RtcpPacket, RtcpSession};
use rtflow_rtp::{Depacketizer, JitterBuffer, RtpPacket};
use rtflow_rtsp::Response;
use rtflow_rtsp::transport::{InterleavedFrame, TransportSpec, UdpPair};
use rtflow_rtsp_framing::{ConnectionFramer, InboundFrame};
use rtflow_runtime::io::ControlConnection;
use std::{collections::HashMap, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

/// Parsed per-track `RTP-Info` entry from a PLAY response.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct RtpInfo {
    pub sequence: Option<u16>,
    pub rtptime: Option<u32>,
}

/// Parse `RTP-Info` and pair entries with tracks by control URI, falling back
/// to declaration order when the server omits `url`.
pub(super) fn parse_rtp_info(
    response: &Response,
    description: &MediaDescription,
    setup_base: &str,
) -> HashMap<u8, RtpInfo> {
    let Some(value) = response.headers.get("rtp-info") else {
        return HashMap::new();
    };
    let mut entries = Vec::new();
    for entry in value.split(',') {
        let mut url = None;
        let mut sequence = None;
        let mut rtptime = None;
        for part in entry.split(';') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "url" => url = Some(value.trim().to_owned()),
                "seq" => sequence = value.trim().parse().ok(),
                "rtptime" => rtptime = value.trim().parse().ok(),
                _ => {}
            }
        }
        if sequence.is_some() || rtptime.is_some() {
            entries.push((url, RtpInfo { sequence, rtptime }));
        }
    }
    let mut out = HashMap::new();
    for (index, (url, info)) in entries.into_iter().enumerate() {
        let track = url
            .as_deref()
            .and_then(|url| {
                description.tracks.iter().find(|track| {
                    rtflow_rtsp::sdp::control_uri(setup_base, &track.control)
                        .is_ok_and(|control| control == url)
                })
            })
            .or_else(|| description.tracks.get(index));
        if let Some(track) = track {
            out.insert(track.id, info);
        }
    }
    out
}

/// NPT base from the PLAY `Range` response (live `now` and absent ranges are 0).
pub(super) fn play_pts_base(response: &Response) -> std::time::Duration {
    response
        .headers
        .get("range")
        .and_then(|value| rtflow_rtsp::range::NptRange::parse(value).ok())
        .map(|range| match range.start {
            rtflow_rtsp::range::NptPosition::Time(value) => value,
            rtflow_rtsp::range::NptPosition::Now => std::time::Duration::ZERO,
        })
        .unwrap_or(std::time::Duration::ZERO)
}

/// A SETUP/PLAY-phase rejection: the negotiation failed at the RTSP status
/// level, but the control connection and the parsed SDP are still healthy,
/// so the caller can retry with a different transport without redoing
/// OPTIONS+DESCRIBE (audit RT-9).
pub(super) struct SetupFailure {
    pub(super) error: Error,
    pub(super) stream: ControlConnection,
    pub(super) setup_base: String,
    pub(super) description: MediaDescription,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn connect(
    stream: ControlConnection,
    uri: String,
    setup_base: String,
    description: MediaDescription,
    capabilities: crate::ServerCapabilities,
    options: ClientOptions,
    id: SessionId,
    expected_ssrc: &std::collections::HashMap<u8, u32>,
) -> std::result::Result<PlaySession, Box<SetupFailure>> {
    // Keyframe requests (RTCP PLI) flow from the session to the per-track
    // transport tasks through this broadcast channel.
    let (keyframe_tx, _) = tokio::sync::broadcast::channel(16);
    match options.transport {
        rtflow_rtsp::transport::UpstreamTransport::Udp => {
            connect_udp(
                stream,
                uri,
                setup_base,
                description,
                capabilities,
                options,
                id,
                keyframe_tx,
                expected_ssrc,
            )
            .await
        }
        rtflow_rtsp::transport::UpstreamTransport::TcpInterleaved => {
            connect_interleaved(
                stream,
                uri,
                setup_base,
                description,
                capabilities,
                options,
                id,
                keyframe_tx,
                expected_ssrc,
            )
            .await
        }
        rtflow_rtsp::transport::UpstreamTransport::Auto | _ => Err(Box::new(SetupFailure {
            error: Error::Rtsp(
                "automatic transport selection must be resolved before SETUP".into(),
            ),
            stream,
            setup_base,
            description,
        })),
    }
}

mod interleaved;
mod interleaved_rtcp;
#[cfg(feature = "multicast")]
mod multicast;
mod udp;

use super::queue::FrameSender;
use interleaved::connect_interleaved;
use udp::connect_udp;

/// Delay before the first retransmission request. Must stay below the jitter
/// buffer playout delay (40 ms by default) or the packet is already gone.
const NACK_FIRST_DELAY: std::time::Duration = std::time::Duration::from_millis(15);
/// Spacing between retries for a still-missing packet.
const NACK_RETRY: std::time::Duration = std::time::Duration::from_millis(30);
/// Give up asking for a sequence after this many requests.
const NACK_MAX_ATTEMPTS: u8 = 3;
/// A jump larger than this is a stream restart, not packet loss.
const NACK_MAX_GAP: u16 = 128;

/// Detects RTP sequence gaps and asks for retransmission (RFC 4585 NACK).
///
/// Requests are timer driven (not tied to packet arrival) so the first one
/// leaves before the jitter buffer releases the gap.
pub(super) struct NackTracker {
    highest: Option<u16>,
    missing: std::collections::BTreeMap<u16, u8>,
    first_gap: Option<std::time::Instant>,
    last_flush: Option<std::time::Instant>,
    first_delay: std::time::Duration,
    retry: std::time::Duration,
}

impl Default for NackTracker {
    fn default() -> Self {
        Self::new(NACK_FIRST_DELAY, NACK_RETRY)
    }
}

impl NackTracker {
    /// Build a tracker with the client's configured NACK timing.
    pub(super) fn new(first_delay: std::time::Duration, retry: std::time::Duration) -> Self {
        Self {
            highest: None,
            missing: std::collections::BTreeMap::new(),
            first_gap: None,
            last_flush: None,
            first_delay,
            retry,
        }
    }

    /// Record a received sequence and the gaps it reveals.
    pub(super) fn on_packet(&mut self, sequence: u16, now: std::time::Instant) {
        if let Some(highest) = self.highest {
            let expected = highest.wrapping_add(1);
            let ahead = sequence.wrapping_sub(expected);
            if ahead != 0 && ahead < NACK_MAX_GAP {
                for offset in 0..ahead {
                    self.missing.insert(expected.wrapping_add(offset), 0);
                }
            } else if ahead >= NACK_MAX_GAP {
                // A big jump means the stream restarted: start over.
                self.missing.clear();
            }
        }
        self.highest = Some(sequence);
        self.missing.remove(&sequence);
        if self.missing.is_empty() {
            self.first_gap = None;
            self.last_flush = None;
        } else {
            self.first_gap.get_or_insert(now);
        }
    }

    /// When the next NACK batch is due (`None` while nothing is missing).
    pub(super) fn next_deadline(&self) -> Option<std::time::Instant> {
        if self.missing.is_empty() {
            return None;
        }
        let base = self.last_flush.or(self.first_gap)?;
        let delay = if self.last_flush.is_some() {
            self.retry
        } else {
            self.first_delay
        };
        Some(base.checked_add(delay).unwrap_or(base))
    }

    /// Sequences to request now; entries that exhausted their attempts are
    /// dropped (the consumer has already moved past them).
    pub(super) fn flush(&mut self, now: std::time::Instant) -> Vec<u16> {
        self.missing
            .retain(|_, attempts| *attempts < NACK_MAX_ATTEMPTS);
        if self.missing.is_empty() {
            self.first_gap = None;
            self.last_flush = None;
            return Vec::new();
        }
        self.last_flush = Some(now);
        self.missing
            .values_mut()
            .for_each(|attempts| *attempts = attempts.saturating_add(1));
        self.missing.keys().copied().take(32).collect()
    }
}
/// Build the feedback packets a receiver sends when it needs a keyframe.
///
/// Both a PLI (RFC 4585) and a FIR (RFC 5104) are sent: many IP cameras honor
/// only one of them, and the pair is harmless when both are understood.
/// `fir_sequence` must increment for every FIR sent for the same media SSRC.
pub(super) fn encode_keyframe_request(
    local_ssrc: u32,
    media_ssrc: u32,
    fir_sequence: &mut u8,
) -> Vec<bytes::Bytes> {
    let mut packets = Vec::with_capacity(2);
    if let Ok(bytes) = rtflow_rtcp::Packet::pli(local_ssrc, media_ssrc).try_encode() {
        packets.push(bytes);
    }
    *fir_sequence = fir_sequence.wrapping_add(1);
    if let Ok(bytes) =
        rtflow_rtcp::Packet::fir(local_ssrc, media_ssrc, media_ssrc, *fir_sequence).try_encode()
    {
        packets.push(bytes);
    }
    packets
}
/// Encode one Generic NACK packet for the given sequences (sorted ascending).
pub(super) fn encode_nack(
    local_ssrc: u32,
    media_ssrc: u32,
    sequences: &[u16],
) -> Option<bytes::Bytes> {
    let mut entries = Vec::new();
    let mut index = 0usize;
    while index < sequences.len() {
        let Some(packet_id) = sequences.get(index).copied() else {
            break;
        };
        let mut lost = 0u16;
        index = index.saturating_add(1);
        while index < sequences.len() {
            let Some(current) = sequences.get(index).copied() else {
                break;
            };
            let offset = current.wrapping_sub(packet_id);
            if offset == 0 || offset > 16 {
                break;
            }
            lost |= 1u16
                .checked_shl(offset.saturating_sub(1) as u32)
                .unwrap_or(0);
            index = index.saturating_add(1);
        }
        entries.push(rtflow_rtcp::NackEntry { packet_id, lost });
    }
    rtflow_rtcp::Packet::nack(local_ssrc, media_ssrc, &entries)
        .ok()?
        .try_encode()
        .ok()
}
/// Reusable deadline timer for the receive loops.
///
/// `sleep_until` is created, inserted into the timer wheel and dropped on
/// every iteration otherwise; the receive loops recompute the jitter/NACK
/// deadline once per packet, so most of those timers never fired. Keep one
/// `Sleep` per deadline kind and reset it only when the deadline changes.
pub(super) struct DeadlineTimer {
    sleep: std::pin::Pin<Box<tokio::time::Sleep>>,
    deadline: Option<std::time::Instant>,
}

impl DeadlineTimer {
    pub(super) fn new() -> Self {
        Self {
            sleep: Box::pin(tokio::time::sleep_until(
                tokio::time::Instant::now()
                    .checked_add(std::time::Duration::from_secs(3600))
                    .unwrap_or_else(tokio::time::Instant::now),
            )),
            deadline: None,
        }
    }

    pub(super) fn set(&mut self, deadline: Option<std::time::Instant>) {
        if deadline == self.deadline {
            return;
        }
        let target = match deadline {
            Some(deadline) => tokio::time::Instant::from_std(deadline),
            None => tokio::time::Instant::now()
                .checked_add(std::time::Duration::from_secs(3600))
                .unwrap_or_else(tokio::time::Instant::now),
        };
        self.sleep.as_mut().reset(target);
        self.deadline = deadline;
    }

    pub(super) async fn wait(&mut self) {
        if self.deadline.is_some() {
            self.sleep.as_mut().await;
            // The caller recomputes and re-arms through set().
            self.deadline = None;
        } else {
            std::future::pending::<()>().await;
        }
    }
}

/// Non-blocking delivery into the frame channel: a full queue drops the
/// frame instead of stalling the receive loop (audit RT-17). Returns false
/// when the consumer is gone.
fn try_deliver(tx: &FrameSender, result: Result<AccessUnit>, dropped: &mut u64) -> bool {
    match tx.try_send(result) {
        Ok(outcome) => {
            *dropped = dropped.saturating_add(outcome.dropped as u64);
            if outcome.dropped > 0 && *dropped % 64 <= outcome.dropped as u64 {
                tracing::debug!(
                    dropped = *dropped,
                    evicted = outcome.dropped,
                    "client output queue evicted oldest frames"
                );
            }
            true
        }
        Err(()) => false,
    }
}

fn ssrc_process_seed() -> u32 {
    use std::sync::OnceLock;
    static SEED: OnceLock<u32> = OnceLock::new();
    *SEED.get_or_init(|| {
        let mut bytes = [0u8; 4];
        if getrandom::fill(&mut bytes).is_ok() {
            u32::from_le_bytes(bytes)
        } else {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u32
        }
    })
}

/// Per-session SSRC: unique enough for RTCP collision detection and never
/// shared between two concurrently connected clients.
pub(super) fn client_ssrc(session: rtflow_core::identity::SessionId, track_id: u8) -> u32 {
    let session = session.get() as u32;
    ssrc_process_seed()
        .wrapping_mul(0x9e37_79b9)
        .wrapping_add(session.rotate_left(13))
        ^ u32::from(track_id).wrapping_mul(0x85eb_ca6b)
}

fn client_cname(local_ssrc: u32) -> bytes::Bytes {
    bytes::Bytes::from(format!("rtflow@{local_ssrc:08x}"))
}

/// Per-track RTCP quality sessions, indexed by track id (no HashMap lookup
/// or cross-track lock contention on every media packet).
pub(super) struct QualityTracker {
    slots: Vec<std::sync::Mutex<Option<Box<RtcpSession>>>>,
}

impl QualityTracker {
    pub(super) fn new() -> Self {
        Self {
            slots: (0..=u8::MAX).map(|_| std::sync::Mutex::new(None)).collect(),
        }
    }

    fn slot(&self, track_id: u8) -> Option<&std::sync::Mutex<Option<Box<RtcpSession>>>> {
        self.slots.get(usize::from(track_id))
    }

    pub(super) fn snapshot(
        &self,
    ) -> Vec<(
        u8,
        rtflow_rtcp::ReceptionSnapshot,
        rtflow_rtcp::FeedbackSnapshot,
    )> {
        let mut out = Vec::new();
        for (index, slot) in self.slots.iter().enumerate() {
            let guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(session) = guard.as_deref() {
                out.push((index as u8, session.snapshot(), session.feedback()));
            }
        }
        out
    }
}

fn observe_quality_at(
    quality: &QualityTracker,
    track_id: u8,
    clock_rate: u32,
    local_ssrc: u32,
    packet: &RtpPacket,
    report_interval: std::time::Duration,
    now: tokio::time::Instant,
) -> Result<()> {
    let Some(slot_mutex) = quality.slot(track_id) else {
        return Ok(());
    };
    let mut slot = slot_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(Box::new(RtcpSession::new(
            local_ssrc,
            packet.header.ssrc,
            clock_rate,
            client_cname(local_ssrc),
            report_interval,
            now,
        )?));
    }
    let Some(session) = slot.as_mut() else {
        return Ok(());
    };
    if session.on_rtp(packet, now).is_err() {
        **session = RtcpSession::new(
            local_ssrc,
            packet.header.ssrc,
            clock_rate,
            client_cname(local_ssrc),
            report_interval,
            now,
        )?;
        session.on_rtp(packet, now)?;
    }
    Ok(())
}

fn quality_report(
    quality: &QualityTracker,
    track_id: u8,
    clock_rate: u32,
    local_ssrc: u32,
    packets: &[RtcpPacket],
    report_interval: std::time::Duration,
) -> Result<Option<rtflow_rtcp::CompoundPacket>> {
    let now = tokio::time::Instant::now();
    let Some(slot_mutex) = quality.slot(track_id) else {
        return Ok(None);
    };
    let mut slot = slot_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none()
        && let Some(remote_ssrc) = packets.iter().find_map(|packet| match packet {
            RtcpPacket::SenderReport { ssrc, .. }
            | RtcpPacket::SenderReportWithReports { ssrc, .. } => Some(*ssrc),
            _ => None,
        })
    {
        *slot = Some(Box::new(RtcpSession::new(
            local_ssrc,
            remote_ssrc,
            clock_rate,
            client_cname(local_ssrc),
            report_interval,
            now,
        )?));
    }
    let Some(session) = slot.as_mut() else {
        return Ok(None);
    };
    for packet in packets {
        session.on_rtcp(packet, now);
    }
    session.report_now(now).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nack_tracker_arms_a_deadline_and_gives_up_after_retries() {
        let mut tracker = NackTracker::default();
        let start = std::time::Instant::now();
        tracker.on_packet(1, start);
        tracker.on_packet(2, start);
        assert_eq!(tracker.next_deadline(), None);
        // 4 arrives while 3 is expected: the gap is armed, not sent yet.
        tracker.on_packet(4, start);
        assert_eq!(tracker.next_deadline(), Some(start + NACK_FIRST_DELAY));
        assert_eq!(tracker.flush(start + NACK_FIRST_DELAY), vec![3]);
        // Retry spacing, then give up after NACK_MAX_ATTEMPTS.
        assert_eq!(
            tracker.next_deadline(),
            Some(start + NACK_FIRST_DELAY + NACK_RETRY)
        );
        assert_eq!(
            tracker.flush(start + NACK_FIRST_DELAY + NACK_RETRY),
            vec![3]
        );
        assert_eq!(
            tracker.flush(start + NACK_FIRST_DELAY + NACK_RETRY * 2),
            vec![3]
        );
        assert!(
            tracker
                .flush(start + NACK_FIRST_DELAY + NACK_RETRY * 3)
                .is_empty()
        );
        assert_eq!(tracker.next_deadline(), None);
    }

    #[test]
    fn nack_tracker_clears_the_gap_when_the_late_packet_arrives() {
        let mut tracker = NackTracker::default();
        let start = std::time::Instant::now();
        tracker.on_packet(1, start);
        tracker.on_packet(3, start);
        assert!(tracker.next_deadline().is_some());
        tracker.on_packet(2, start);
        assert_eq!(tracker.next_deadline(), None);
    }

    #[test]
    fn nack_tracker_treats_a_stream_restart_as_no_loss() {
        let mut tracker = NackTracker::default();
        let start = std::time::Instant::now();
        tracker.on_packet(10, start);
        tracker.on_packet(4000, start);
        assert_eq!(tracker.next_deadline(), None);
    }
    #[test]
    fn keyframe_request_carries_a_pli_and_an_incrementing_fir() {
        let mut sequence = 0u8;
        let packets = encode_keyframe_request(7, 9, &mut sequence);
        assert_eq!(packets.len(), 2, "PLI and FIR are both sent");
        for (index, bytes) in packets.iter().enumerate() {
            let parsed = rtflow_rtcp::Packet::parse(bytes.clone()).expect("parse");
            let packet = parsed.into_iter().next().expect("packet");
            match packet {
                rtflow_rtcp::Packet::PayloadFeedback {
                    fmt,
                    sender_ssrc,
                    media_ssrc,
                    ..
                } => {
                    assert_eq!(sender_ssrc, 7);
                    assert_eq!(media_ssrc, 9);
                    assert_eq!(fmt, if index == 0 { 1 } else { 4 });
                }
                other => panic!("unexpected packet: {other:?}"),
            }
        }
        // The FIR sequence must advance for every request.
        let _ = encode_keyframe_request(7, 9, &mut sequence);
        assert_eq!(sequence, 2);
    }
    #[test]
    fn nack_encoder_groups_consecutive_sequences() {
        let bytes = encode_nack(7, 9, &[100, 101, 102, 105]).expect("nack");
        assert!(!bytes.is_empty());
        // 100 + bits 0,1 (101, 102), then 105.
        assert_eq!(bytes[0] & 0x1f, 1); // FMT = Generic NACK
        assert_eq!(bytes[1], 205); // RTCP RTPFB
    }
    #[test]
    fn quality_tracker_snapshots_each_track_independently() {
        let tracker = QualityTracker::new();
        let packet = |sequence: u16| RtpPacket {
            header: rtflow_rtp::RtpHeader {
                marker: true,
                payload_type: 96,
                sequence,
                timestamp: 0,
                ssrc: 0x1234,
            },
            payload: bytes::Bytes::from_static(&[1, 2, 3]),
        };
        let now = tokio::time::Instant::now();
        observe_quality_at(
            &tracker,
            0,
            90_000,
            7,
            &packet(1),
            std::time::Duration::from_secs(1),
            now,
        )
        .unwrap();
        observe_quality_at(
            &tracker,
            1,
            90_000,
            8,
            &packet(1),
            std::time::Duration::from_secs(1),
            now,
        )
        .unwrap();
        let snapshot = tracker.snapshot();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].0, 0);
        assert_eq!(snapshot[1].0, 1);
        assert_eq!(snapshot[0].1.packets_received, 1);
        assert_eq!(snapshot[1].1.packets_received, 1);
    }

    #[test]
    fn client_ssrc_is_deterministic_and_distinct_per_track() {
        let session = rtflow_core::identity::SessionId::new(7);
        for track_id in 0..=255u8 {
            assert_eq!(
                client_ssrc(session, track_id),
                client_ssrc(session, track_id)
            );
        }
        let first = client_ssrc(session, 0);
        assert!((1..=255u8).all(|track_id| client_ssrc(session, track_id) != first));
        assert_ne!(
            client_ssrc(session, 0),
            client_ssrc(rtflow_core::identity::SessionId::new(8), 0)
        );
    }
}
