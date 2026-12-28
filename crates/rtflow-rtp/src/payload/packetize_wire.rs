//! Direct-to-WireFrame packetization for the RTSP senders.
//!
//! Packetizer::packetize copies each fragment into a payload Bytes and the
//! sender then copies header+payload into the wire arena a second time.
//! For the dominant video/audio codecs this module writes descriptor and
//! chunk slices straight into the caller's WireFrame segments (one copy
//! from the source access unit), returning per-packet metadata instead of
//! RtpPackets. Other codecs fall back to packetize plus segment append so
//! behaviour (including internal sequence accounting) is unchanged.

use crate::{RtpHeader, RtpPacket, WireFrame};
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec};

use super::packetizer::{Packetizer, annex_b_nals, split_by_offsets};

/// (sequence, payload_len, timestamp, marker) for one written packet.
pub type WirePacketMeta = (u16, u32, u32, bool);

struct WireSink<'a> {
    wire: &'a mut WireFrame,
    seq: u16,
    timestamp: u32,
    payload_type: u8,
    ssrc: u32,
    interleave: Option<u8>,
    meta: Vec<WirePacketMeta>,
}

impl WireSink<'_> {
    fn emit(&mut self, descriptor: &[u8], chunk: &[u8], marker: bool) {
        let payload_len = (descriptor.len().saturating_add(chunk.len())) as u32;
        if self.interleave.is_some() && 12u32.saturating_add(payload_len) > u16::MAX as u32 {
            return;
        }
        let start = self.wire.begin_segment();
        if let Some(channel) = self.interleave {
            let len = 12u32.saturating_add(payload_len);
            self.wire
                .append(&[36u8, channel, (len >> 8) as u8, len as u8]);
        }
        let header = RtpPacket {
            header: RtpHeader {
                marker,
                payload_type: self.payload_type,
                sequence: self.seq,
                timestamp: self.timestamp,
                ssrc: self.ssrc,
            },
            payload: bytes::Bytes::new(),
        }
        .encode_header();
        self.wire.append(&header);
        self.wire.append(descriptor);
        self.wire.append(chunk);
        self.wire.finish_segment(start);
        self.meta
            .push((self.seq, payload_len, self.timestamp, marker));
        self.seq = self.seq.wrapping_add(1);
    }
}

impl Packetizer {
    /// Packetize frame directly into wire segments.
    ///
    /// seq_start is the first sequence number to assign (the caller owns
    /// the shared sequence counter and advances it by the returned count);
    /// timestamp_offset is subtracted (wrapping) from every RTP timestamp;
    /// interleave_channel prefixes each segment with the 4-byte RTSP
    /// interleaved header inside the same segment.
    pub fn packetize_into_wire(
        &mut self,
        frame: &AccessUnit,
        wire: &mut WireFrame,
        seq_start: u16,
        timestamp_offset: u32,
        interleave_channel: Option<u8>,
    ) -> Result<Vec<WirePacketMeta>> {
        if frame.codec != self.codec {
            return Err(Error::Media("frame codec does not match packetizer".into()));
        }
        let mut sink = WireSink {
            wire,
            seq: seq_start,
            timestamp: frame.rtp_timestamp.wrapping_sub(timestamp_offset),
            payload_type: self.payload_type,
            ssrc: self.ssrc,
            interleave: interleave_channel,
            meta: Vec::new(),
        };
        match self.codec {
            Codec::VP8 => self.vp8_into(frame, &mut sink)?,
            Codec::VP9 => self.vp9_into(frame, &mut sink)?,
            Codec::H264 => self.h264_into(frame, &mut sink)?,
            Codec::H265 => self.h265_into(frame, &mut sink)?,
            Codec::PCMA | Codec::PCMU | Codec::OPUS => {
                self.ensure_single_packet_fits(frame)?;
                sink.emit(&[], &frame.data, true);
            }
            Codec::G726_16 | Codec::G726_24 | Codec::G726_32 | Codec::G726_40 => {
                let frame_bytes = match self.codec {
                    Codec::G726_16 => 40,
                    Codec::G726_24 => 60,
                    Codec::G726_32 => 80,
                    Codec::G726_40 => 100,
                    _ => return Err(Error::Media("unsupported G.726 codec".into())),
                };
                if frame.data.is_empty() || !frame.data.len().is_multiple_of(frame_bytes) {
                    return Err(Error::Media("invalid G.726 access unit length".into()));
                }
                self.ensure_single_packet_fits(frame)?;
                sink.emit(&[], &frame.data, true);
            }
            Codec::AAC => {
                let size_bytes = frame.data.len();
                if size_bytes > 0x1fff {
                    return Err(Error::Media(
                        "AAC AU exceeds the 13-bit AU-size field".into(),
                    ));
                }
                if frame.data.len().saturating_add(4) > self.mtu.saturating_sub(12) {
                    return Err(Error::Media(
                        "AAC AU exceeds MTU; fragmentation is unsupported".into(),
                    ));
                }
                let au_header = (size_bytes as u16) << 3;
                let descriptor = [0, 16, (au_header >> 8) as u8, au_header as u8];
                sink.emit(&descriptor, &frame.data, true);
            }
            Codec::MP3 => self.mpa_into(frame, &mut sink)?,
            Codec::AC3 => self.ac3_into(frame, &mut sink, false)?,
            Codec::EAC3 => self.ac3_into(frame, &mut sink, true)?,
            _ => {
                let mut packets = self.packetize(frame)?;
                let mut meta = Vec::with_capacity(packets.len());
                let base_seq = sink.seq;
                for (index, packet) in packets.iter_mut().enumerate() {
                    packet.header.sequence = base_seq.wrapping_add(index as u16);
                    packet.header.timestamp =
                        packet.header.timestamp.wrapping_sub(timestamp_offset);
                    let payload_len = packet.payload.len() as u32;
                    if sink.interleave.is_some()
                        && 12u32.saturating_add(payload_len) > u16::MAX as u32
                    {
                        continue;
                    }
                    let start = sink.wire.begin_segment();
                    if let Some(channel) = sink.interleave {
                        let len = 12u32.saturating_add(payload_len);
                        sink.wire
                            .append(&[36u8, channel, (len >> 8) as u8, len as u8]);
                    }
                    sink.wire.append(&packet.encode_header());
                    sink.wire.append(&packet.payload);
                    sink.wire.finish_segment(start);
                    meta.push((
                        packet.header.sequence,
                        payload_len,
                        packet.header.timestamp,
                        packet.header.marker,
                    ));
                }
                return Ok(meta);
            }
        }
        Ok(sink.meta)
    }

    fn vp9_into(&mut self, f: &AccessUnit, sink: &mut WireSink<'_>) -> Result<()> {
        if f.data.is_empty() {
            return Err(Error::Media("empty VP9 access unit".into()));
        }
        let max = self.mtu.saturating_sub(12);
        let fragment_size = max.saturating_sub(3);
        if fragment_size == 0 {
            return Err(Error::Media("MTU too small for VP9".into()));
        }
        let total = f.data.len().div_ceil(fragment_size);
        let picture_id = self.vp9_picture_id;
        self.vp9_picture_id = self.vp9_picture_id.wrapping_add(1);
        sink.wire
            .reserve(f.data.len().saturating_add(total.saturating_mul(15)));
        for (index, chunk) in f.data.chunks(fragment_size).enumerate() {
            let first = index == 0;
            let last = index.saturating_add(1) == total;
            let descriptor = [
                0x80 | ((first as u8) << 3) | ((last as u8) << 2),
                0x80 | ((picture_id >> 8) & 0x7f) as u8,
                (picture_id & 0xff) as u8,
            ];
            sink.emit(&descriptor, chunk, last);
        }
        Ok(())
    }

    fn vp8_into(&mut self, f: &AccessUnit, sink: &mut WireSink<'_>) -> Result<()> {
        if f.data.is_empty() {
            return Err(Error::Media("empty VP8 access unit".into()));
        }
        let max = self.mtu.saturating_sub(12);
        let fragment_size = max.saturating_sub(1);
        if fragment_size == 0 {
            return Err(Error::Media("MTU too small for VP8".into()));
        }
        let total = f.data.len().div_ceil(fragment_size);
        sink.wire
            .reserve(f.data.len().saturating_add(total.saturating_mul(13)));
        for (index, chunk) in f.data.chunks(fragment_size).enumerate() {
            let start = index == 0;
            let descriptor = [((start as u8) << 4) | (index & 0x0f) as u8];
            sink.emit(&descriptor, chunk, index.saturating_add(1) == total);
        }
        Ok(())
    }

    fn h264_into(&mut self, f: &AccessUnit, sink: &mut WireSink<'_>) -> Result<()> {
        if f.data.is_empty() {
            return Err(Error::Media("empty H264 access unit".into()));
        }
        let max = self.mtu.saturating_sub(12);
        if max <= 2 {
            return Err(Error::Media("MTU too small for H264".into()));
        }
        let nals = match split_by_offsets(f) {
            Some(v) => v,
            None => {
                let v = annex_b_nals(&f.data);
                if v.is_empty() {
                    vec![f.data.clone()]
                } else {
                    v
                }
            }
        };
        for nal in &nals {
            let nal_type = nal.first().copied().unwrap_or(0) & 0x1f;
            if nal_type == 0 || nal_type >= 24 {
                return Err(Error::Media(format!(
                    "unsupported H264 NAL type {nal_type}"
                )));
            }
        }
        let total = nals.len();
        let fragments: usize = nals
            .iter()
            .map(|nal| {
                if nal.len() <= max {
                    1
                } else {
                    (nal.len().saturating_sub(1)).div_ceil(max.saturating_sub(2).max(1))
                }
            })
            .sum();
        sink.wire
            .reserve(f.data.len().saturating_add(fragments.saturating_mul(14)));
        for (i, nal) in nals.into_iter().enumerate() {
            if nal.len() <= max {
                sink.emit(&[], &nal, i.saturating_add(1) == total);
                continue;
            }
            if nal.len() < 2 {
                return Err(Error::Media("short H264 NAL".into()));
            }
            let hdr = nal.first().copied().unwrap_or(0);
            let size = max.saturating_sub(2).max(1);
            let mut pos = 1;
            while pos < nal.len() {
                let end = pos.saturating_add(size).min(nal.len());
                let descriptor = [
                    (hdr & 0xe0) | 28,
                    ((pos == 1) as u8) << 7 | ((end == nal.len()) as u8) << 6 | (hdr & 0x1f),
                ];
                sink.emit(
                    &descriptor,
                    nal.get(pos..end).unwrap_or(&[]),
                    end == nal.len() && i.saturating_add(1) == total,
                );
                pos = end;
            }
        }
        Ok(())
    }

    fn h265_into(&mut self, f: &AccessUnit, sink: &mut WireSink<'_>) -> Result<()> {
        if f.data.len() < 2 {
            return Err(Error::Media("short H265 access unit".into()));
        }
        let max = self.mtu.saturating_sub(12);
        if max <= 3 {
            return Err(Error::Media("MTU too small for H265".into()));
        }
        let nals = match split_by_offsets(f) {
            Some(v) => v,
            None => {
                let v = annex_b_nals(&f.data);
                if v.is_empty() {
                    vec![f.data.clone()]
                } else {
                    v
                }
            }
        };
        for nal in &nals {
            let nal_type = (nal.first().copied().unwrap_or(0) >> 1) & 0x3f;
            if nal_type >= 48 {
                return Err(Error::Media(format!(
                    "unsupported H265 NAL type {nal_type}"
                )));
            }
        }
        let total = nals.len();
        let fragments: usize = nals
            .iter()
            .map(|nal| {
                if nal.len() <= max {
                    1
                } else {
                    (nal.len().saturating_sub(2)).div_ceil(max.saturating_sub(3).max(1))
                }
            })
            .sum();
        sink.wire
            .reserve(f.data.len().saturating_add(fragments.saturating_mul(15)));
        for (index, nal) in nals.into_iter().enumerate() {
            if nal.len() < 2 {
                return Err(Error::Media("short H265 NAL".into()));
            }
            if nal.len() <= max {
                sink.emit(&[], &nal, index.saturating_add(1) == total);
                continue;
            }
            let h0 = nal.first().copied().unwrap_or(0);
            let h1 = nal.get(1).copied().unwrap_or(0);
            let size = max.saturating_sub(3).max(1);
            let mut pos = 2;
            while pos < nal.len() {
                let end = pos.saturating_add(size).min(nal.len());
                let descriptor = [
                    (h0 & 0x81) | (49 << 1),
                    h1,
                    ((pos == 2) as u8) << 7 | ((end == nal.len()) as u8) << 6 | ((h0 >> 1) & 0x3f),
                ];
                sink.emit(
                    &descriptor,
                    nal.get(pos..end).unwrap_or(&[]),
                    end == nal.len() && index.saturating_add(1) == total,
                );
                pos = end;
            }
        }
        Ok(())
    }

    fn ac3_into(&mut self, f: &AccessUnit, sink: &mut WireSink<'_>, eac3: bool) -> Result<()> {
        if f.data.is_empty() {
            return Err(Error::Media("empty AC-3 frame".into()));
        }
        let max = self.mtu.saturating_sub(12);
        if max <= 2 {
            return Err(Error::Media("MTU too small for AC-3".into()));
        }
        let plan = super::ac3::ac3_plan(f.data.len(), max, eac3);
        if plan.len() > 255 {
            return Err(Error::Media("too many AC-3 fragments".into()));
        }
        sink.wire
            .reserve(f.data.len().saturating_add(plan.len().saturating_mul(16)));
        for chunk in plan {
            sink.emit(
                &chunk.header,
                f.data
                    .get(chunk.offset..chunk.offset.saturating_add(chunk.len))
                    .unwrap_or(&[]),
                chunk.marker,
            );
        }
        Ok(())
    }

    fn mpa_into(&mut self, f: &AccessUnit, sink: &mut WireSink<'_>) -> Result<()> {
        if f.data.is_empty() {
            return Err(Error::Media("empty MPEG audio frame".into()));
        }
        let max = self.mtu.saturating_sub(12);
        if max <= 4 {
            return Err(Error::Media("MTU too small for MPEG audio".into()));
        }
        let chunk = max.saturating_sub(4).max(1);
        let total = f.data.len().div_ceil(chunk);
        sink.wire
            .reserve(f.data.len().saturating_add(total.saturating_mul(16)));
        for (index, data) in f.data.chunks(chunk).enumerate() {
            let offset = u16::try_from(index.saturating_mul(chunk)).map_err(|_| {
                Error::Media("MPEG audio frame exceeds 16-bit fragment offset".into())
            })?;
            let descriptor = [0, 0, (offset >> 8) as u8, offset as u8];
            sink.emit(&descriptor, data, index.saturating_add(1) == total);
        }
        Ok(())
    }
}
