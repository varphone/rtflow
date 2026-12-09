use crate::timed_writer::TimedWriter;
use bytes::{Bytes, BytesMut};
use rtflow_media::{MediaKind, TrackDescription};
use rtflow_mount::{Mount, MountConfig, startup_dedup_keys};
use rtflow_rtcp::{CompoundPacket, Packet as RtcpPacket, RtcpSession, SdesChunk, SdesItem};
use rtflow_rtp::{Depacketizer, Packetizer, RtpPacket};
use rtflow_rtsp::transport::{InterleavedFrame, UdpPair};
use std::{
    collections::VecDeque,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU16, Ordering},
    },
};
use tokio::{io::AsyncWriteExt, sync::Mutex, task::JoinHandle};

/// Bounded RTP retransmission cache shared by UDP and interleaved senders.
struct CachedRtp {
    sequence: u16,
    wire: Bytes,
    rtp: Option<RtpPacket>,
}

/// Retransmission window indexed by `sequence & mask`.
///
/// A NACK asks for specific sequences, so a linear scan over the window made
/// every requested packet O(window); the previous implementation scanned up to
/// 512 entries per sequence. Ring indexing makes lookup O(1) and overwrites
/// exactly the packet one full window older.
pub(super) struct RetransmitCache {
    slots: Vec<Option<CachedRtp>>,
    mask: usize,
    max_bytes: usize,
    bytes: usize,
}

impl RetransmitCache {
    pub(super) fn new(max: usize) -> Self {
        let capacity = max.max(1).next_power_of_two();
        Self {
            slots: (0..capacity).map(|_| None).collect(),
            mask: capacity - 1,
            max_bytes: 2 * 1024 * 1024,
            bytes: 0,
        }
    }

    pub(super) fn insert(&mut self, sequence: u16, wire: Bytes, rtp: Option<RtpPacket>) {
        if wire.len() > self.max_bytes {
            return;
        }
        let index = (sequence as usize) & self.mask;
        if let Some(previous) = self.slots[index].take() {
            self.bytes = self.bytes.saturating_sub(previous.wire.len());
        }
        self.bytes = self.bytes.saturating_add(wire.len());
        self.slots[index] = Some(CachedRtp {
            sequence,
            wire,
            rtp,
        });
        self.trim_oldest(sequence);
    }

    /// Evict from the oldest slot onwards while the byte budget is exceeded.
    fn trim_oldest(&mut self, newest: u16) {
        let newest_index = (newest as usize) & self.mask;
        let mut cursor = (newest_index + 1) & self.mask;
        while self.bytes > self.max_bytes && cursor != newest_index {
            if let Some(entry) = self.slots[cursor].take() {
                self.bytes = self.bytes.saturating_sub(entry.wire.len());
            }
            cursor = (cursor + 1) & self.mask;
        }
    }

    fn entry(&self, sequence: u16) -> Option<&CachedRtp> {
        let slot = self.slots[(sequence as usize) & self.mask].as_ref()?;
        (slot.sequence == sequence).then_some(slot)
    }

    pub(super) fn get(&self, sequence: u16) -> Option<Bytes> {
        self.entry(sequence).map(|packet| packet.wire.clone())
    }

    pub(super) fn get_rtp(&self, sequence: u16) -> Option<RtpPacket> {
        self.entry(sequence).and_then(|packet| packet.rtp.clone())
    }
}

fn build_rtx_packet(original: &RtpPacket, rtx: rtflow_media::RtxConfig, sequence: u16) -> Bytes {
    let mut payload = BytesMut::with_capacity(2 + original.payload.len());
    payload.extend_from_slice(&original.header.sequence.to_be_bytes());
    payload.extend_from_slice(&original.payload);
    RtpPacket {
        header: rtflow_rtp::RtpHeader {
            marker: original.header.marker,
            payload_type: rtx.payload_type,
            sequence,
            timestamp: original.header.timestamp,
            ssrc: rtx.ssrc,
        },
        payload: payload.freeze(),
    }
    .encode()
}

/// Send one UDP datagram, falling back to the async path only when the
/// socket is not immediately writable. Avoids a task wake-up per RTP packet.
async fn send_udp(
    socket: &tokio::net::UdpSocket,
    buf: &[u8],
    target: SocketAddr,
) -> std::io::Result<usize> {
    match socket.try_send_to(buf, target) {
        Ok(written) => Ok(written),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            socket.send_to(buf, target).await
        }
        Err(error) => Err(error),
    }
}

/// Write to the shared interleaved writer with a hard timeout.
/// Returns `false` on timeout/error (caller should tear down the session).
async fn write_interleaved(writer: &Arc<Mutex<TimedWriter>>, wire: &[u8]) -> bool {
    // `TimedWriter` already enforces the write deadline with one reusable
    // timer per connection; wrapping it in a second `timeout` registered a
    // second timer for every write. Waiting for the lock is bounded by the
    // holder's own deadline (it must finish or fail within WRITE_TIMEOUT).
    let mut guard = writer.lock().await;
    guard.write_all(wire).await.is_ok()
}

#[derive(Clone)]
pub(super) struct RtpNtpClock {
    anchor_ntp: u64,
    clock_rate: u32,
    /// Last observed RTP timestamp, for wrap-extended deltas.
    last_rtp: u32,
    /// Cumulative signed RTP-clock delta since the anchor (wrap-free).
    extended_delta: i64,
}

impl RtpNtpClock {
    fn new_with_anchor(
        anchor_rtp_timestamp: u32,
        clock_rate: u32,
        anchor_ntp: Option<u64>,
        utc_offset_secs: i64,
    ) -> Option<Self> {
        (clock_rate != 0).then(|| Self {
            anchor_ntp: anchor_ntp.unwrap_or_else(|| ntp_now(utc_offset_secs)),
            clock_rate,
            last_rtp: anchor_rtp_timestamp,
            extended_delta: 0,
        })
    }

    /// NTP wall clock for an RTP timestamp. The per-packet delta is
    /// interpreted as a signed 32-bit difference (so short backward jumps
    /// and wrap-arounds are right) and accumulated into a wrap-free 64-bit
    /// clock — a plain signed delta would make the sender-report NTP jump
    /// backwards after ~6.6h of continuous playback.
    fn ntp_for(&mut self, rtp_timestamp: u32) -> u64 {
        let raw_delta = rtp_timestamp.wrapping_sub(self.last_rtp) as i32 as i64;
        self.extended_delta = self.extended_delta.wrapping_add(raw_delta);
        self.last_rtp = rtp_timestamp;
        let delta_ntp =
            i128::from(self.extended_delta) * (1i128 << 32) / i128::from(self.clock_rate);
        self.anchor_ntp.wrapping_add_signed(delta_ntp as i64)
    }
}

/// Per-process random SSRC seed: RFC 3550 wants a random initial SSRC so
/// two servers on the same network do not collide (and a receiver must not
/// merge sessions from different sources).
pub(crate) fn initial_ssrc(track_id: u8) -> u32 {
    let mut bytes = [0u8; 4];
    let seed = if getrandom::fill(&mut bytes).is_ok() {
        u32::from_le_bytes(bytes)
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u32
    };
    seed ^ (track_id as u32).rotate_left(24) ^ 0x5254_5350
}

/// Random initial RTP sequence number for a fresh sender (RFC 3550 §5.1).
///
/// RTP-Info reports the value the sender is about to use, so the counter
/// starts here (at SETUP) instead of at 0: a predictable start let two
/// sessions — or a restarted server — emit identical sequences, which
/// receivers use to detect duplicates and reordering. 0 is skipped because
/// clients (and our own diagnostics) read `seq=0` as "no packet yet".
pub(crate) fn random_sequence() -> u16 {
    let mut bytes = [0u8; 2];
    let value = if getrandom::fill(&mut bytes).is_ok() {
        u16::from_be_bytes(bytes)
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as u16
    };
    if value == 0 { 1 } else { value }
}

/// SDES CNAME: RFC 3550 wants a globally unique per-session identifier;
/// `user@host` is the canonical form (statistics tools aggregate by it).
fn sdes_cname(ssrc: u32) -> Bytes {
    // The host part never changes; `env::var` takes a lock and allocates, so
    // read it once per process instead of once per sender report.
    static HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let host =
        HOST.get_or_init(|| std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into()));
    Bytes::from(format!("rtflow@{host}-{ssrc:08x}"))
}

pub(super) struct SenderInput {
    pub receiver: rtflow_mount::FrameReceiver,
    pub startup: Vec<Arc<rtflow_media::AccessUnit>>,
    pub sequence: Arc<AtomicU16>,
    /// SSRC this sender will put in every RTP/RTCP packet. It is allocated
    /// at SETUP, because the SETUP response advertises it (`ssrc=`) and it
    /// must match the wire.
    pub ssrc: u32,
    pub crypto: MediaCrypto,
}

/// SRTP/SRTCP contexts for one track; empty when the `srtp` feature is off
/// or the track has no `a=crypto` attribute.
#[derive(Default)]
pub(super) struct MediaCrypto {
    #[cfg(feature = "srtp")]
    srtp: Option<rtflow_srtp::SrtpContext>,
    #[cfg(feature = "srtp")]
    srtcp: Option<rtflow_srtp::SrtcpContext>,
}

impl MediaCrypto {
    /// Whether packets for this track are actually encrypted. When false the
    /// senders can hand the kernel plain wire slices straight from the
    /// per-frame arena instead of building one buffer per packet.
    pub(super) fn is_active(&self) -> bool {
        #[cfg(feature = "srtp")]
        {
            self.srtp.is_some()
        }
        #[cfg(not(feature = "srtp"))]
        {
            false
        }
    }

    pub(super) fn from_track(
        track: &rtflow_media::TrackDescription,
    ) -> rtflow_core::error::Result<Self> {
        #[cfg(feature = "srtp")]
        if let Some(crypto) = &track.crypto {
            let (srtp, srtcp) = rtflow_srtp::from_sdp_crypto(crypto)?;
            return Ok(Self {
                srtp: Some(srtp),
                srtcp: Some(srtcp),
            });
        }
        let _ = track;
        Ok(Self::default())
    }

    pub(super) fn protect_rtp(&mut self, wire: Bytes) -> rtflow_core::error::Result<Bytes> {
        #[cfg(feature = "srtp")]
        if let Some(srtp) = self.srtp.as_mut() {
            return srtp.protect_rtp(&wire);
        }
        Ok(wire)
    }

    pub(super) fn unprotect_rtp(&mut self, wire: Bytes) -> rtflow_core::error::Result<Bytes> {
        #[cfg(feature = "srtp")]
        if let Some(srtp) = self.srtp.as_mut() {
            return srtp.unprotect_rtp(&wire);
        }
        Ok(wire)
    }

    pub(super) fn protect_rtcp(&mut self, wire: Bytes) -> rtflow_core::error::Result<Bytes> {
        #[cfg(feature = "srtp")]
        if let Some(srtcp) = self.srtcp.as_mut() {
            return srtcp.protect(&wire);
        }
        Ok(wire)
    }

    pub(super) fn unprotect_rtcp(&mut self, wire: Bytes) -> rtflow_core::error::Result<Bytes> {
        #[cfg(feature = "srtp")]
        if let Some(srtcp) = self.srtcp.as_mut() {
            return srtcp.unprotect(&wire);
        }
        Ok(wire)
    }
}

fn encode_sender_report(
    ssrc: u32,
    ntp: u64,
    rtp_timestamp: u32,
    packets: u32,
    octets: u32,
) -> rtflow_core::error::Result<Bytes> {
    CompoundPacket::new(vec![
        RtcpPacket::SenderReport {
            ssrc,
            ntp,
            rtp_timestamp,
            packets,
            octets,
        },
        RtcpPacket::SourceDescription {
            chunks: vec![SdesChunk {
                ssrc,
                items: vec![SdesItem {
                    kind: 1,
                    value: sdes_cname(ssrc),
                }],
            }],
        },
    ])
    .and_then(|compound| compound.try_encode())
}

const NTP_UNIX_EPOCH_OFFSET_SECS: u64 = 2_208_988_800;

/// Current UTC time as an NTP timestamp.
///
/// The device clock runs at `utc + utc_offset_secs` (embedded boards store
/// local time), while an RTCP sender report must carry UTC (RFC 3550 §4).
fn ntp_now(utc_offset_secs: i64) -> u64 {
    let now = std::time::SystemTime::now();
    let now = if utc_offset_secs >= 0 {
        now.checked_sub(std::time::Duration::from_secs(
            utc_offset_secs.unsigned_abs(),
        ))
        .unwrap_or(now)
    } else {
        now.checked_add(std::time::Duration::from_secs(
            utc_offset_secs.unsigned_abs(),
        ))
        .unwrap_or(now)
    };
    system_time_to_ntp(now).unwrap_or(0)
}

fn system_time_to_ntp(time: std::time::SystemTime) -> Option<u64> {
    let value = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    let seconds = value.as_secs().checked_add(NTP_UNIX_EPOCH_OFFSET_SECS)?;
    let fraction = (value.subsec_nanos() as u64 * (1u64 << 32)) / 1_000_000_000;
    Some((seconds << 32) | fraction)
}

/// Sends an RTCP BYE when the sender task ends.
struct ByeGuard {
    pair: UdpPair,
    target: SocketAddr,
    ssrc: u32,
}
fn bye_compound(ssrc: u32) -> rtflow_core::error::Result<Bytes> {
    CompoundPacket::new(vec![
        RtcpPacket::ReceiverReport { ssrc },
        RtcpPacket::ByeSources {
            sources: vec![ssrc],
            reason: None,
        },
        RtcpPacket::SourceDescription {
            chunks: vec![SdesChunk {
                ssrc,
                items: vec![SdesItem {
                    kind: 1,
                    value: sdes_cname(ssrc),
                }],
            }],
        },
    ])
    .and_then(|compound| compound.try_encode())
}

impl Drop for ByeGuard {
    fn drop(&mut self) {
        if let Ok(wire) = bye_compound(self.ssrc) {
            let pair = self.pair.clone();
            let target = self.target;
            tokio::spawn(async move {
                let _ = pair.rtcp.send_to(&wire, target).await;
            });
        }
    }
}

/// Interleaved variant of [`ByeGuard`]: writes BYE over the shared RTSP
/// control connection instead of a UDP socket.
struct InterleavedByeGuard {
    writer: Arc<Mutex<TimedWriter>>,
    channel: u8,
    ssrc: u32,
}
impl Drop for InterleavedByeGuard {
    fn drop(&mut self) {
        let Ok(wire) = bye_compound(self.ssrc) else {
            return;
        };
        let Ok(frame) = InterleavedFrame {
            channel: self.channel,
            payload: wire,
        }
        .try_encode() else {
            return;
        };
        let writer = self.writer.clone();
        tokio::spawn(async move {
            let mut guard = writer.lock().await;
            let _ = guard.write_all(&frame).await;
        });
    }
}

mod interleaved;
#[cfg(test)]
mod tests;
mod udp;

pub(super) use interleaved::spawn_interleaved_sender_from;
pub(super) use udp::{spawn_udp_receiver, spawn_udp_sender_from};
