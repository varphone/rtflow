mod audio;
mod h264;
mod h265;
mod vp;

use crate::RtpPacket;
use bytes::BytesMut;
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec, TrackId};

/// Upper bound for a reassembled access unit (FU fragments + multi-NAL
/// aggregation). A malicious or broken peer must not be able to grow
/// per-connection buffers without limit; 16 MB covers 8K HEVC frames with
/// headroom while bounding each session's memory.
pub(crate) const MAX_ASSEMBLY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub struct Depacketizer {
    codec: Codec,
    track_id: TrackId,
    clock_rate: u32,
    /// Access unit under assembly, already in Annex-B framing (start codes
    /// included). NAL payloads are copied here once as they arrive and the
    /// completed frame is frozen in place; the previous design kept a vector
    /// of NAL slices and copied the whole frame a second time at the marker.
    au: BytesMut,
    /// Length of the last emitted AU, so the next frame can pre-allocate.
    au_capacity: usize,
    /// Annex-B start offset of every NAL in `au` (length sentinel appended at
    /// emission). Exposed on `AccessUnit::nal_offsets` so a proxy can
    /// re-packetize without scanning for start codes.
    nal_offsets: Vec<u32>,
    /// True while an H.264 FU-A / H.265 FU NAL is still being appended.
    fu_in_flight: bool,
    /// Keyframe flag of the in-flight FU NAL (latched on its start fragment;
    /// continuation packets do not carry the NAL type).
    fu_is_keyframe: bool,
    /// VP8/VP9 frame reassembly (RFC 7741 / draft-ietf-payload-vp9): fragments share one timestamp,
    /// the S bit of the payload descriptor starts a new frame.
    vp_assembling: Option<BytesMut>,
    /// Keyframe flag of the VP8/VP9 frame being assembled (VP8 frame header
    /// P bit, only present on the fragment with S=1).
    vp_is_keyframe: bool,
    current_timestamp: Option<u32>,
    expected_sequence: Option<u16>,
    damaged_timestamp: Option<u32>,
    /// Keyframe flag accumulated while assembling the current AU (avoids a
    /// second full-frame Annex-B scan after assembly).
    assembled_is_keyframe: bool,
    /// Last raw RTP timestamp, for wrap-extended PTS.
    last_rtp_ts: u32,
    /// Wrap-free RTP timestamp clock (units of `clock_rate` ticks).
    extended_ts: i128,
    /// Whether the first RTP timestamp has been anchored.
    timestamp_initialized: bool,
    av1: super::av1::Av1State,
    /// H.263 payload header dialect, latched from the first unambiguous
    /// packet: RFC 4629 (2-byte header) or RFC 2190 mode A (4-byte header).
    h263_rfc2190: Option<bool>,
    /// NPT base added to the RTP-timestamp-derived PTS.
    pts_base: std::time::Duration,
}
impl Depacketizer {
    pub fn new(codec: Codec, track_id: TrackId, clock_rate: u32) -> Self {
        Self {
            codec,
            track_id,
            clock_rate,
            au: BytesMut::new(),
            au_capacity: 0,
            nal_offsets: Vec::new(),
            fu_in_flight: false,
            fu_is_keyframe: false,
            vp_assembling: None,
            vp_is_keyframe: false,
            current_timestamp: None,
            expected_sequence: None,
            damaged_timestamp: None,
            assembled_is_keyframe: false,
            last_rtp_ts: 0,
            extended_ts: 0,
            timestamp_initialized: false,
            av1: super::av1::Av1State::default(),
            h263_rfc2190: None,
            pts_base: std::time::Duration::ZERO,
        }
    }

    /// PTS from the RTP timestamp, extended across the 32-bit wrap:
    /// without extension the PTS resets to zero every ~13.1h at 90kHz.
    /// The delta is interpreted as signed so out-of-order timestamps and
    /// wrap-arounds both extend correctly.
    /// Anchor the RTP timestamp clock and PTS to the PLAY `RTP-Info`
    /// `rtptime`/`Range` response, so the first access unit starts at the
    /// requested NPT position rather than at an arbitrary RTP tick.
    pub fn set_time_base(&mut self, rtp_base: u32, pts_base: std::time::Duration) {
        self.last_rtp_ts = rtp_base;
        self.extended_ts = 0;
        self.timestamp_initialized = true;
        self.pts_base = pts_base;
    }

    /// Drop the partially assembled access unit (and its NAL offsets).
    fn reset_au(&mut self) {
        self.au.clear();
        self.nal_offsets.clear();
        self.assembled_is_keyframe = false;
        self.fu_in_flight = false;
        self.fu_is_keyframe = false;
    }

    /// Bound the access unit before appending; on overflow drop the partial
    /// frame so the next one does not inherit half of a damaged AU.
    fn reserve_au(&mut self, additional: usize) -> Result<()> {
        if self.au.len().saturating_add(additional) > MAX_ASSEMBLY_BYTES {
            self.reset_au();
            return Err(Error::Media(format!(
                "access unit exceeds {MAX_ASSEMBLY_BYTES} bytes"
            )));
        }
        Ok(())
    }

    /// Emit the assembled access unit: freeze the buffer in place (no copy)
    /// and expose the Annex-B NAL offsets for downstream re-packetization.
    fn take_au(&mut self, timestamp: u32, is_keyframe: bool, with_offsets: bool) -> AccessUnit {
        self.nal_offsets.push(self.au.len() as u32);
        let capacity = self.au.len();
        let data = std::mem::take(&mut self.au).freeze();
        self.au_capacity = capacity;
        let nal_offsets = if with_offsets && self.nal_offsets.len() >= 2 {
            // Copy into the `Arc` but keep the `Vec` for the next frame: taking
            // it would reallocate on the next AU's first NAL.
            let offsets = std::sync::Arc::from(self.nal_offsets.as_slice());
            self.nal_offsets.clear();
            Some(offsets)
        } else {
            self.nal_offsets.clear();
            None
        };
        AccessUnit {
            nal_offsets,
            track_id: self.track_id,
            codec: self.codec,
            pts: self.pts_from_timestamp(timestamp),
            dts: None,
            rtp_timestamp: timestamp,
            is_keyframe,
            data,
        }
    }

    fn pts_from_timestamp(&mut self, rtp_ts: u32) -> std::time::Duration {
        if self.clock_rate == 0 {
            return std::time::Duration::ZERO;
        }
        if !self.timestamp_initialized {
            // Anchor at the first timestamp. RTP timestamps begin at a
            // random offset (RFC 3550 §5), so their absolute tick value is
            // meaningless as a PTS; anchoring some tracks absolutely and
            // others relatively (the old i32::MAX split) made cross-track
            // timestamps incomparable — segmenters subtracting a common
            // base then clamped the relative track's PTS to a constant
            // zero and never cut a segment.
            self.last_rtp_ts = rtp_ts;
            self.extended_ts = 0;
            self.timestamp_initialized = true;
        } else {
            let raw_delta = rtp_ts.wrapping_sub(self.last_rtp_ts) as i32 as i64;
            self.extended_ts = self.extended_ts.saturating_add(raw_delta as i128);
            self.last_rtp_ts = rtp_ts;
        }
        let micros = self
            .extended_ts
            .saturating_mul(1_000_000)
            .checked_div(i128::from(self.clock_rate).max(1))
            .unwrap_or(0);
        self.pts_base
            .checked_add(std::time::Duration::from_micros(
                u64::try_from(micros.max(0)).unwrap_or(u64::MAX),
            ))
            .unwrap_or(self.pts_base)
    }
    pub fn push(&mut self, p: RtpPacket) -> Result<Vec<AccessUnit>> {
        let mut out = Vec::new();
        self.push_into(p, &mut out)?;
        Ok(out)
    }

    /// Append completed access units to `out` (caller reuses and clears it
    /// between packets) instead of allocating a fresh result Vec per packet.
    pub fn push_into(&mut self, p: RtpPacket, out: &mut Vec<AccessUnit>) -> Result<()> {
        let timestamp = p.header.timestamp;
        let marker = p.header.marker;
        if self
            .expected_sequence
            .is_some_and(|e| e != p.header.sequence)
            && matches!(
                self.codec,
                Codec::H264
                    | Codec::H265
                    | Codec::VP8
                    | Codec::VP9
                    | Codec::AV1
                    | Codec::JPEG
                    | Codec::H263
                    | Codec::MPEG4
            )
        {
            let d = self.current_timestamp == Some(timestamp);
            self.reset_au();
            // VP8 fragments share one timestamp; a gap must discard the
            // in-flight frame too, otherwise fragments of two different
            // frames get spliced into one corrupted frame.
            self.vp_assembling = None;
            self.vp_is_keyframe = false;
            self.current_timestamp = None;
            self.damaged_timestamp = d.then_some(timestamp);
        }
        self.expected_sequence = Some(p.header.sequence.wrapping_add(1));
        if self.damaged_timestamp.is_some_and(|d| d != timestamp) {
            self.damaged_timestamp = None;
        }
        if matches!(self.codec, Codec::VP8 | Codec::VP9) {
            return self.vp9_depacketize(&p, out);
        }
        if self.codec == Codec::AV1 {
            return self.av1_depacketize(p, out);
        }
        if matches!(self.codec, Codec::JPEG | Codec::H263 | Codec::MPEG4) {
            return self.opaque_video(p, out);
        }
        if matches!(self.codec, Codec::H264 | Codec::H265) {
            if self.current_timestamp.is_some_and(|v| v != timestamp) {
                self.reset_au();
            }
            self.current_timestamp = Some(timestamp);
            let completed = match self.codec {
                Codec::H264 => self.h264(p.payload)?,
                Codec::H265 => self.h265(p.payload)?,
                other => {
                    return Err(Error::Media(format!(
                        "depacketization not implemented for {other:?}"
                    )));
                }
            };
            let Some(keyframe_nal) = completed else {
                // A fragment of an FU NAL is in flight; the AU is incomplete.
                return Ok(());
            };
            // Keyframe classification happens inside h264/h265 while the NAL
            // headers are already being parsed — no second scan.
            self.assembled_is_keyframe |= keyframe_nal;
            if !marker || self.fu_in_flight || self.au.is_empty() {
                return Ok(());
            }
            if self.damaged_timestamp == Some(timestamp) {
                self.reset_au();
                self.current_timestamp = None;
                self.damaged_timestamp = None;
                return Ok(());
            }
            let is_keyframe = std::mem::take(&mut self.assembled_is_keyframe);
            self.current_timestamp = None;
            out.push(self.take_au(timestamp, is_keyframe, true));
            return Ok(());
        }
        self.audio(p, out)
    }

    fn av1_depacketize(&mut self, packet: RtpPacket, out: &mut Vec<AccessUnit>) -> Result<()> {
        let timestamp = packet.header.timestamp;
        let Some((data, keyframe)) = self
            .av1
            .depacketize(&packet.payload, packet.header.marker)?
        else {
            return Ok(());
        };
        out.push(AccessUnit {
            nal_offsets: None,
            track_id: self.track_id,
            codec: Codec::AV1,
            pts: self.pts_from_timestamp(timestamp),
            dts: None,
            rtp_timestamp: timestamp,
            is_keyframe: keyframe,
            data,
        });
        Ok(())
    }

    fn opaque_video(&mut self, packet: RtpPacket, out: &mut Vec<AccessUnit>) -> Result<()> {
        let timestamp = packet.header.timestamp;
        if self
            .current_timestamp
            .is_some_and(|value| value != timestamp)
        {
            self.reset_au();
        }
        self.current_timestamp = Some(timestamp);
        let payload = packet.payload;
        match self.codec {
            Codec::AV1 => {
                if payload.is_empty() {
                    return Err(Error::Media("short AV1 payload".into()));
                }
                self.reserve_au(payload.len().saturating_sub(1))?;
                self.au.extend_from_slice(payload.get(1..).unwrap_or(&[]));
                self.assembled_is_keyframe |= payload.first().is_some_and(|byte| byte & 0x40 != 0);
            }
            Codec::JPEG => {
                // RFC 2435: the 8-byte RTP payload header is stripped and
                // the entropy-coded scan is returned. JPEG tables/frame
                // headers are intentionally NOT reconstructed here; callers
                // that need a decodable JFIF must prepend the matching
                // DQT/DHT/SOF/SOS headers (the packetizer likewise accepts a
                // complete JPEG or a bare scan).
                if payload.len() < 8 {
                    return Err(Error::Media("short JPEG payload header".into()));
                }
                self.reserve_au(payload.len().saturating_sub(8))?;
                self.au.extend_from_slice(payload.get(8..).unwrap_or(&[]));
                self.assembled_is_keyframe = true;
            }
            Codec::H263 => {
                if payload.len() < 2 {
                    return Err(Error::Media("short H263 payload header".into()));
                }
                // RFC 4629 has a 2-byte header whose top 5 bits (RR) are
                // zero; RFC 2190 mode A has a 4-byte header. Latch the
                // dialect so fragmented continuation packets (whose RFC 2190
                // header is all zeros) are stripped by the same length as
                // their start packet.
                let first = u16::from_be_bytes([
                    payload.first().copied().unwrap_or(0),
                    payload.get(1).copied().unwrap_or(0),
                ]);
                let first_byte = payload.first().copied().unwrap_or(0);
                if first & 0xF800 != 0 {
                    self.h263_rfc2190 = Some(true);
                } else if self.h263_rfc2190.is_none() {
                    self.h263_rfc2190 = Some(false);
                }
                if self.h263_rfc2190 == Some(true) {
                    if payload.len() < 4 {
                        return Err(Error::Media("short H263 mode-A header".into()));
                    }
                    // F=1 selects modes B/C; SBIT/EBIT are bit-level
                    // offsets. We only implement byte-aligned mode A.
                    if first_byte & 0x80 != 0 {
                        return Err(Error::Media(
                            "H.263 RFC 2190 mode B/C is unsupported".into(),
                        ));
                    }
                    if first_byte & 0x3f != 0 {
                        return Err(Error::Media(
                            "H.263 RFC 2190 bit offsets are unsupported".into(),
                        ));
                    }
                    // Mode A has the picture/GOB start code in-band; strip
                    // only the 4-byte RTP payload header.
                    self.reserve_au(payload.len().saturating_sub(4))?;
                    self.au.extend_from_slice(payload.get(4..).unwrap_or(&[]));
                } else {
                    let startcode = first & 0x0400 != 0;
                    let mut offset = 2usize;
                    if first & 0x0200 != 0 {
                        offset = offset.saturating_add(1); // VRC byte
                    }
                    offset = offset.saturating_add(((first & 0x01f8) >> 3) as usize);
                    if offset > payload.len() {
                        return Err(Error::Media("short H263 payload header".into()));
                    }
                    self.reserve_au(payload.len().saturating_sub(offset).saturating_add(2))?;
                    if startcode {
                        self.au.extend_from_slice(&[0, 0]);
                    }
                    self.au
                        .extend_from_slice(payload.get(offset..).unwrap_or(&[]));
                }
                self.assembled_is_keyframe = true;
            }
            Codec::MPEG4 => {
                let keyframe = payload.len() >= 5
                    && payload.get(..4) == Some([0, 0, 1, 0xb6].as_slice())
                    && payload.get(4).is_some_and(|byte| byte >> 6 == 0);
                self.reserve_au(payload.len())?;
                self.au.extend_from_slice(&payload);
                self.assembled_is_keyframe |= keyframe;
            }
            _ => return Err(Error::Media("not an opaque video codec".into())),
        }
        if !packet.header.marker {
            return Ok(());
        }
        let is_keyframe = if self.codec == Codec::MPEG4 {
            mpeg4_is_keyframe(&self.au)
        } else {
            self.assembled_is_keyframe
        };
        self.assembled_is_keyframe = false;
        self.current_timestamp = None;
        let unit = self.take_au(timestamp, is_keyframe, false);
        out.push(unit);
        Ok(())
    }
}

/// True when the MPEG-4 Visual access unit contains an I-VOP start code.
fn mpeg4_is_keyframe(data: &[u8]) -> bool {
    let mut index: usize = 0;
    while index.saturating_add(5) <= data.len() {
        if data
            .get(index..)
            .is_some_and(|rest| rest.starts_with(&[0, 0, 1, 0xb6]))
        {
            return data
                .get(index.saturating_add(4))
                .is_some_and(|byte| byte >> 6 == 0);
        }
        index = index.saturating_add(1);
    }
    false
}
