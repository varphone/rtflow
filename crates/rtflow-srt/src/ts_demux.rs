//! Streaming MPEG-TS demuxer for SRT input.
//!
//! Processes TS packets as they arrive from the network and produces
//! AccessUnits suitable for pushing to a mount.
use bytes::BytesMut;
use std::collections::HashMap;
use std::time::Duration;

use rtflow_media::{AccessUnit, Codec, MediaDescription, MediaKind, TrackDescription};

const TS_PACKET_SIZE: usize = rtflow_media::TS_PACKET_SIZE;
const TS_SYNC_BYTE: u8 = 0x47;
const PTS_MODULUS: u64 = 1 << 33;
/// Per-PID cap for PES accumulation (a PES packet larger than this is
/// dropped instead of buffered; see `handle_pes`). Aligned with the RTP
/// access-unit assembly cap so 8K IDR frames (which can reach several MB)
/// are never misclassified as runaway buffers.
const MAX_PES_BUFFER_BYTES: usize = 16 * 1024 * 1024;

/// Streaming MPEG-TS demuxer.
pub struct TsStreamDemuxer {
    /// Accumulated TS data not yet processed.
    buffer: BytesMut,
    /// Discovered tracks (pid -> track info).
    tracks: HashMap<u16, TrackInfo>,
    /// PES assembly buffers (pid -> data).
    pes_buffers: HashMap<u16, BytesMut>,
    /// Track ID assignment counter.
    next_track_id: u8,
    /// Origin PTS for timestamp normalization.
    origin_pts: Option<u64>,
    /// Whether we've detected the program map.
    pmt_pid: Option<u16>,
    /// CEA-608/708 caption extraction state (A/53 SEI in video PES).
    caption_decoders: HashMap<u16, rtflow_media::caption::Caption608Decoder>,
    caption708_decoders: HashMap<u16, rtflow_media::caption708::Caption708Decoder>,
    caption708_seen: std::collections::HashSet<u16>,
    teletext_decoders: HashMap<u16, rtflow_media::teletext::TeletextDecoder>,
    teletext_pending: HashMap<u16, (u8, Duration, String)>,
    teletext_last: HashMap<u16, String>,
    output: Vec<AccessUnit>,
    caption_track_id: Option<u8>,
    caption_last_text: Option<String>,
}

struct TrackInfo {
    track_id: u8,
    codec: Codec,
    clock_rate: u32,
    channels: Option<u8>,
    last_pts: Option<u64>,
    last_dts: Option<u64>,
    /// Codec parameters are known (AAC learns sample rate/channels from its
    /// first ADTS frame, which may arrive after the video keyframe).
    configured: bool,
}

impl TsStreamDemuxer {
    pub fn new() -> Self {
        Self {
            buffer: BytesMut::with_capacity(TS_PACKET_SIZE * 100),
            tracks: HashMap::new(),
            pes_buffers: HashMap::new(),
            next_track_id: 0,
            origin_pts: None,
            pmt_pid: None,
            output: Vec::new(),
            caption_decoders: HashMap::new(),
            caption708_decoders: HashMap::new(),
            caption708_seen: std::collections::HashSet::new(),
            teletext_decoders: HashMap::new(),
            teletext_pending: HashMap::new(),
            teletext_last: HashMap::new(),
            caption_track_id: None,
            caption_last_text: None,
        }
    }

    /// Feed raw data into the demuxer.
    pub fn push(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
        self.process_buffer();
    }

    /// Take completed access units.
    pub fn take_units(&mut self) -> Vec<AccessUnit> {
        std::mem::take(&mut self.output)
    }

    /// Get the media description based on discovered tracks.
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    pub fn description(&self) -> Option<MediaDescription> {
        if self.tracks.is_empty() || self.tracks.values().any(|track| !track.configured) {
            return None;
        }

        let mut tracks: Vec<_> = self.tracks.values().collect();
        tracks.sort_by_key(|t| t.track_id);

        let track_descriptions: Vec<TrackDescription> = tracks
            .iter()
            .map(|t| TrackDescription {
                simulcast_id: None,
                extradata: Default::default(),
                id: t.track_id,
                kind: match t.codec {
                    Codec::H264 | Codec::H265 | Codec::Vp8 | Codec::Vp9 => MediaKind::Video,
                    Codec::Text => MediaKind::Subtitle,
                    Codec::Scte35 => MediaKind::Metadata,
                    _ => MediaKind::Audio,
                },
                codec: t.codec,
                clock_rate: t.clock_rate,
                channels: t.channels,
                payload_type: 96u8.saturating_add(t.track_id),
                fmtp: None,
                control: format!("trackID={}", t.track_id).into(),
                width: None,
                height: None,
                frame_rate: None,
                crypto: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
            })
            .collect();

        Some(MediaDescription {
            session_name: "srt-stream".into(),
            tracks: track_descriptions,
            connection: None,
        })
    }

    fn process_buffer(&mut self) {
        // Find sync byte alignment
        while self
            .buffer
            .first()
            .is_some_and(|byte| *byte != TS_SYNC_BYTE)
        {
            let _ = self.buffer.split_to(1);
        }

        // Process complete TS packets
        while self.buffer.len() >= TS_PACKET_SIZE {
            if self.buffer.first() != Some(&TS_SYNC_BYTE) {
                // Lost sync, try to recover
                let _ = self.buffer.split_to(1);
                continue;
            }

            let packet = self.buffer.split_to(TS_PACKET_SIZE);
            self.process_ts_packet(&packet);
        }
    }

    fn process_ts_packet(&mut self, packet: &[u8]) {
        let pid = (((packet.get(1).copied().unwrap_or(0) & 0x1F) as u16) << 8)
            | (packet.get(2).copied().unwrap_or(0) as u16);
        let payload_unit_start = (packet.get(1).copied().unwrap_or(0) & 0x40) != 0;
        let adaptation_field_control = (packet.get(3).copied().unwrap_or(0) >> 4) & 0x03;

        // Calculate payload offset
        let mut offset: usize = 4;
        if adaptation_field_control == 0x02 || adaptation_field_control == 0x03 {
            let adaptation_length = packet.get(4).copied().unwrap_or(0) as usize;
            offset = offset.saturating_add(1).saturating_add(adaptation_length);
        }

        if adaptation_field_control == 0x00 || adaptation_field_control == 0x02 {
            return; // No payload
        }

        if offset >= TS_PACKET_SIZE {
            return;
        }

        let payload = packet.get(offset..).unwrap_or(&[]);

        // Handle PAT (PID 0)
        if pid == 0 {
            self.parse_pat(payload, payload_unit_start);
            return;
        }

        // Handle PMT
        if Some(pid) == self.pmt_pid {
            self.parse_pmt(payload, payload_unit_start);
            return;
        }

        // Handle media PIDs
        if self.tracks.contains_key(&pid) {
            self.handle_pes(pid, payload, payload_unit_start);
        }
    }

    /// Section payload after the optional pointer field. A corrupt pointer
    /// (from a peer's TS stream) yields None instead of panicking.
    fn section_data(payload: &[u8], unit_start: bool) -> Option<&[u8]> {
        if !unit_start {
            return Some(payload);
        }
        let pointer = usize::from(*payload.first()?);
        payload.get(pointer.checked_add(1)?..)
    }

    fn parse_pat(&mut self, payload: &[u8], unit_start: bool) {
        let Some(data) = Self::section_data(payload, unit_start) else {
            return;
        };

        if data.len() < 12 {
            return;
        }

        // PAT structure: table_id(8) | section_length(12) | transport_stream_id(16) | ...
        // Program entries start at offset 8, each 4 bytes: program_number(16) | PID(13)
        let section_length = (((data.get(1).copied().unwrap_or(0) & 0x0F) as usize) << 8)
            | (data.get(2).copied().unwrap_or(0) as usize);
        // -4 for CRC; a section shorter than its CRC is malformed.
        let entries_end = section_length
            .checked_sub(4)
            .map_or(0, |rest| 3usize.saturating_add(rest).min(data.len()));

        let mut pos: usize = 8;
        while pos.saturating_add(4) <= entries_end {
            let program_number = (data.get(pos).copied().unwrap_or(0) as u16).wrapping_shl(8)
                | (data.get(pos.saturating_add(1)).copied().unwrap_or(0) as u16);
            let pmt_pid = ((data.get(pos.saturating_add(2)).copied().unwrap_or(0) & 0x1F) as u16)
                .wrapping_shl(8)
                | (data.get(pos.saturating_add(3)).copied().unwrap_or(0) as u16);

            if program_number != 0 {
                // Not network PID
                self.pmt_pid = Some(pmt_pid);
                break;
            }
            pos = pos.saturating_add(4);
        }
    }

    fn parse_pmt(&mut self, payload: &[u8], unit_start: bool) {
        let Some(data) = Self::section_data(payload, unit_start) else {
            return;
        };

        if data.len() < 12 {
            return;
        }

        let section_length = (((data.get(1).copied().unwrap_or(0) & 0x0F) as usize) << 8)
            | (data.get(2).copied().unwrap_or(0) as usize);
        let program_info_length = (((data.get(10).copied().unwrap_or(0) & 0x0F) as usize) << 8)
            | (data.get(11).copied().unwrap_or(0) as usize);

        let mut pos = 12usize.saturating_add(program_info_length);
        let entries_end = section_length
            .checked_sub(4)
            .map_or(0, |rest| 3usize.saturating_add(rest).min(data.len()));

        while pos.saturating_add(5) <= entries_end {
            let stream_type = data.get(pos).copied().unwrap_or(0);
            let elementary_pid = ((data.get(pos.saturating_add(1)).copied().unwrap_or(0) & 0x1F)
                as u16)
                .wrapping_shl(8)
                | (data.get(pos.saturating_add(2)).copied().unwrap_or(0) as u16);
            let es_info_length = ((data.get(pos.saturating_add(3)).copied().unwrap_or(0) & 0x0F)
                as usize)
                .wrapping_shl(8)
                | (data.get(pos.saturating_add(4)).copied().unwrap_or(0) as usize);

            let codec = match stream_type {
                0x1B => Some(Codec::H264),
                0x24 => Some(Codec::H265),
                0x86 => Some(Codec::Scte35),
                0x0F | 0x11 => Some(Codec::Aac),
                0x06 => {
                    // Private stream: teletext descriptor (0x56) means
                    // EN 300 472 teletext subtitles.
                    let desc_start = pos.saturating_add(5);
                    let desc_end = desc_start.saturating_add(es_info_length).min(data.len());
                    let mut found: Option<Codec> = None;
                    let mut dpos = desc_start;
                    while dpos.saturating_add(2) <= desc_end {
                        let tag = data.get(dpos).copied().unwrap_or(0);
                        let dlen =
                            usize::from(data.get(dpos.saturating_add(1)).copied().unwrap_or(0));
                        if tag == 0x56 {
                            found = Some(Codec::Text);
                            break;
                        }
                        dpos = dpos.saturating_add(2).saturating_add(dlen);
                    }
                    found
                }
                _ => None,
            };

            if let Some(codec) = codec
                && !self.tracks.contains_key(&elementary_pid)
            {
                let track_id = self.next_track_id;
                self.next_track_id = self.next_track_id.saturating_add(1);

                let (clock_rate, channels) = match codec {
                    Codec::H264 | Codec::H265 | Codec::Scte35 => (90000, None),
                    Codec::Text => (1000, None),
                    Codec::Aac => (44100, Some(2)),
                    _ => (90000, None),
                };

                self.tracks.insert(
                    elementary_pid,
                    TrackInfo {
                        track_id,
                        codec,
                        clock_rate,
                        channels,
                        last_pts: None,
                        last_dts: None,
                        configured: !matches!(codec, Codec::Aac),
                    },
                );
            }

            pos = pos.saturating_add(5).saturating_add(es_info_length);
        }
    }

    fn handle_pes(&mut self, pid: u16, payload: &[u8], unit_start: bool) {
        if unit_start {
            // Flush previous PES buffer
            if let Some(pes_data) = self.pes_buffers.remove(&pid) {
                self.process_pes_packet(pid, pes_data);
            }
            // One copy into the accumulating buffer; the final AccessUnit
            // is split out zero-copy in process_pes_packet.
            self.pes_buffers.insert(pid, BytesMut::from(payload));
        } else if let Some(buffer) = self.pes_buffers.get_mut(&pid) {
            // Bound the per-PID accumulation: a broken or malicious TS
            // sender that never sets payload_unit_start must not be able
            // to grow this buffer without limit (1 MB cap).
            if buffer.len().saturating_add(payload.len()) > MAX_PES_BUFFER_BYTES {
                tracing::warn!(pid, bytes = buffer.len(), "dropping oversized PES buffer");
                self.pes_buffers.remove(&pid);
                return;
            }
            buffer.extend_from_slice(payload);
        }
    }

    /// Run the CEA-608 decoder for one video frame and append caption
    /// cues to the output. The first emitted cue registers a synthetic
    /// subtitle track (all video PIDs share it in this v1: decoders stay
    /// per-PID, cues merge into one track in emission order).
    fn extract_captions(&mut self, pid: u16, hevc: bool, pts: Duration, data: &[u8]) {
        // CEA-708 takes precedence once it has produced text on this
        // PID: streams carrying both carry the same captions twice.
        let mut captures = self
            .caption708_decoders
            .entry(pid)
            .or_default()
            .push_frame(data, hevc);
        for text in &captures {
            if !text.is_empty() {
                self.caption708_seen.insert(pid);
            }
        }
        if !self.caption708_seen.contains(&pid) {
            let decoder = self.caption_decoders.entry(pid).or_default();
            captures.extend(decoder.push_frame(data, hevc));
        }
        for text in captures {
            if self.caption_last_text.as_deref() == Some(text.as_str()) {
                continue;
            }
            if text.is_empty() && self.caption_last_text.is_none() {
                continue;
            }
            // First cue worth emitting: register the subtitle track.
            // (A mount claimed before this point keeps the old
            // description and will drop these units; that is the
            // streaming-discovery limitation of this demuxer.)
            let track_id = match self.caption_track_id {
                Some(id) => id,
                None => {
                    if self.next_track_id > 31 {
                        return;
                    }
                    let id = self.next_track_id;
                    self.next_track_id = self.next_track_id.saturating_add(1);
                    self.tracks.insert(
                        pid | 0x8000,
                        TrackInfo {
                            track_id: id,
                            codec: Codec::Text,
                            clock_rate: 1_000,
                            channels: None,
                            last_pts: None,
                            last_dts: None,
                            configured: true,
                        },
                    );
                    self.caption_track_id = Some(id);
                    id
                }
            };
            self.caption_last_text = Some(text.clone());
            self.output.push(AccessUnit {
                nal_offsets: None,
                track_id,
                codec: Codec::Text,
                pts,
                dts: Some(pts),
                rtp_timestamp: rtflow_media::clock::duration_to_ticks(pts, 1_000) as u32,
                is_keyframe: true,
                data: bytes::Bytes::from(text.into_bytes()),
            });
        }
    }

    /// Run the teletext decoder for one PES and append completed
    /// subtitle-page cues to the output (held until the next cue).
    fn extract_teletext(&mut self, pid: u16, track_id: u8, pts: Duration, data: &[u8]) {
        let captures = self
            .teletext_decoders
            .entry(pid)
            .or_default()
            .push_pes(data);
        for text in captures {
            if self
                .teletext_pending
                .get(&pid)
                .is_some_and(|(_, _, pending_text)| *pending_text == text)
            {
                continue;
            }
            if let Some((prev_track, prev_pts, prev_text)) = self.teletext_pending.remove(&pid) {
                self.teletext_last.insert(pid, prev_text.clone());
                self.output.push(AccessUnit {
                    nal_offsets: None,
                    track_id: prev_track,
                    codec: Codec::Text,
                    pts: prev_pts,
                    dts: Some(prev_pts),
                    rtp_timestamp: rtflow_media::clock::duration_to_ticks(prev_pts, 1_000) as u32,
                    is_keyframe: true,
                    data: bytes::Bytes::from(prev_text.into_bytes()),
                });
            }
            if self.teletext_last.get(&pid) == Some(&text) {
                continue;
            }
            self.teletext_pending.insert(pid, (track_id, pts, text));
        }
    }
    fn process_pes_packet(&mut self, pid: u16, mut data: BytesMut) {
        if data.len() < 9 {
            return;
        }

        // PES header: 0x000001 | stream_id(8) | PES_length(16) | ...
        if data.first() != Some(&0) || data.get(1) != Some(&0) || data.get(2) != Some(&1) {
            return;
        }

        let pts_dts_flags = (data.get(7).copied().unwrap_or(0) >> 6) & 0x03;
        let pes_header_length = data.get(8).copied().unwrap_or(0) as usize;

        let mut pts: Option<u64> = None;
        let mut dts: Option<u64> = None;

        if pts_dts_flags >= 2 && data.len() >= 14 {
            pts = Some(parse_timestamp(data.get(9..14).unwrap_or(&[])));
        }
        if pts_dts_flags == 3 && data.len() >= 19 {
            dts = Some(parse_timestamp(data.get(14..19).unwrap_or(&[])));
        }

        let payload_start = 9 + pes_header_length;
        if payload_start >= data.len() {
            return;
        }

        let payload = data.get(payload_start..).unwrap_or(&[]);
        let Some(track) = self.tracks.get_mut(&pid) else {
            return;
        };

        // Normalize timestamps
        let pts_ticks = pts.unwrap_or(0);
        let dts_ticks = dts.unwrap_or(pts_ticks);

        let origin = *self.origin_pts.get_or_insert(dts_ticks);

        // Relative to the first PES timestamp, but interpret the 33-bit
        // difference as signed: the first audio PES can legitimately precede
        // the first video PES (audio is interleaved slightly ahead). A plain
        // modular subtraction turns that into a timestamp near 2^33
        // (≈95443 s), which wrecks downstream segmenters; clamp "before the
        // origin" to zero instead.
        let normalized_dts = relative_ticks(dts_ticks, origin);
        let normalized_pts = relative_ticks(pts_ticks, origin);

        let dts_duration = rtflow_media::clock::ticks_to_duration(normalized_dts, 90_000);
        let pts_duration = rtflow_media::clock::ticks_to_duration(normalized_pts, 90_000);

        // AAC PES packets usually carry several ADTS frames; HLS/fMP4 and the
        // recording writer expect one raw AAC frame per AccessUnit. Emitting
        // the whole PES as one sample compresses ~9 frames into one 1024-tick
        // sample and breaks the audio timeline (non-monotonic DTS at segment
        // boundaries, audible gaps).
        if track.codec == Codec::Aac
            && let Some(frames) = split_adts(payload)
        {
            let (sample_rate, channels) = (frames.0, frames.1);
            if track.clock_rate != sample_rate {
                track.clock_rate = sample_rate;
                track.channels = Some(channels as u8);
            }
            track.configured = true;
            let mut last_pts = normalized_pts;
            // Convert the 90 kHz PES PTS once, then advance by exactly 1024
            // samples per frame (microsecond rounding must not drift RTP).
            let base_rtp = (u128::from(normalized_pts)
                .checked_mul(u128::from(track.clock_rate))
                .and_then(|v| v.checked_div(90_000))
                .unwrap_or(0)) as u32;
            for (index, raw) in frames.2.into_iter().enumerate() {
                let offset =
                    Duration::from_secs_f64(1024.0 * index as f64 / f64::from(sample_rate));
                let frame_pts = pts_duration.checked_add(offset).unwrap_or(pts_duration);
                let frame_dts = dts_duration.checked_add(offset).unwrap_or(dts_duration);
                let rtp_timestamp = base_rtp.wrapping_add(index.saturating_mul(1024) as u32);
                last_pts = last_pts.saturating_add(1024);
                self.output.push(AccessUnit {
                    nal_offsets: None,
                    track_id: track.track_id,
                    codec: track.codec,
                    pts: frame_pts,
                    dts: Some(frame_dts),
                    rtp_timestamp,
                    is_keyframe: true,
                    data: bytes::Bytes::copy_from_slice(raw),
                });
            }
            track.last_pts = Some(last_pts);
            track.last_dts = Some(last_pts);
            return;
        }

        if track.codec == Codec::Text {
            let text_track_id = track.track_id;
            self.extract_teletext(pid, text_track_id, pts_duration, payload);
            return;
        }
        track.configured = true;
        track.last_pts = Some(normalized_pts);
        track.last_dts = Some(normalized_dts);

        // Determine if keyframe (for video)
        let is_keyframe = match track.codec {
            Codec::H264 => is_h264_keyframe(payload),
            Codec::H265 => is_h265_keyframe(payload),
            _ => true, // Audio is always "keyframe"
        };

        let video = matches!(
            track.codec,
            Codec::H264 | Codec::H265 | Codec::Vp8 | Codec::Vp9
        );
        let rtp_timestamp = if video {
            normalized_dts.checked_rem(u32::MAX as u64).unwrap_or(0) as u32
        } else {
            (u128::from(normalized_pts)
                .checked_mul(u128::from(track.clock_rate))
                .and_then(|v| v.checked_div(90_000))
                .unwrap_or(0)) as u32
        };
        let unit = AccessUnit {
            nal_offsets: None,
            track_id: track.track_id,
            codec: track.codec,
            pts: pts_duration,
            dts: Some(dts_duration),
            rtp_timestamp,
            is_keyframe,
            // Zero-copy: split the payload region out of the PES buffer
            // (the PES header prefix is discarded).
            data: data.split_off(payload_start).freeze(),
        };

        let caption_payload = if matches!(track.codec, Codec::H264 | Codec::H265) {
            Some((pid, track.codec == Codec::H265, unit.data.clone()))
        } else {
            None
        };
        self.output.push(unit);
        if let Some((pid, hevc, data)) = caption_payload {
            self.extract_captions(pid, hevc, pts_duration, &data);
        }
    }
}

impl Default for TsStreamDemuxer {
    fn default() -> Self {
        Self::new()
    }
}

/// Parse ADTS AAC frames from a PES payload.
///
/// Returns `(sample_rate, channels, raw_frames)` where each frame has its
/// ADTS header removed. `None` when no valid ADTS sync word is present.
fn split_adts(payload: &[u8]) -> Option<(u32, u16, Vec<&[u8]>)> {
    const SAMPLE_RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    let mut frames = Vec::new();
    let mut offset: usize = 0;
    let mut sample_rate = 0;
    let mut channels = 0;
    while offset.saturating_add(7) <= payload.len() {
        if payload.get(offset) != Some(&0xFF)
            || payload
                .get(offset.saturating_add(1))
                .is_none_or(|byte| byte & 0xF0 != 0xF0)
        {
            break;
        }
        let protection_absent = payload.get(offset.saturating_add(1)).copied().unwrap_or(0) & 0x01;
        let header_len = if protection_absent == 1 { 7 } else { 9 };
        if offset.saturating_add(header_len) > payload.len() {
            break;
        }
        let profile = (payload
            .get(offset.saturating_add(2))
            .copied()
            .unwrap_or(0)
            .wrapping_shr(6))
            & 0x03;
        let rate_index = ((payload
            .get(offset.saturating_add(2))
            .copied()
            .unwrap_or(0)
            .wrapping_shr(2))
            & 0x0F) as usize;
        let channel_config = ((payload.get(offset.saturating_add(2)).copied().unwrap_or(0) & 0x01)
            .wrapping_shl(2))
            | (payload
                .get(offset.saturating_add(3))
                .copied()
                .unwrap_or(0)
                .wrapping_shr(6));
        let frame_len =
            (usize::from(payload.get(offset.saturating_add(3)).copied().unwrap_or(0) & 0x03)
                .wrapping_shl(11))
                | (usize::from(payload.get(offset.saturating_add(4)).copied().unwrap_or(0))
                    .wrapping_shl(3))
                | (usize::from(payload.get(offset.saturating_add(5)).copied().unwrap_or(0))
                    .wrapping_shr(5));
        if rate_index >= SAMPLE_RATES.len()
            || frame_len < header_len
            || offset.saturating_add(frame_len) > payload.len()
        {
            break;
        }
        if sample_rate == 0 {
            sample_rate = SAMPLE_RATES.get(rate_index).copied().unwrap_or(0);
            channels = u32::from(channel_config);
        }
        // Only AAC-LC (profile 1 in ADTS's 2-bit field) is supported by the
        // downstream fMP4/TS muxers here, matching the HLS pipeline.
        if profile == 1 {
            frames.push(
                payload
                    .get(offset.saturating_add(header_len)..offset.saturating_add(frame_len))
                    .unwrap_or(&[]),
            );
        }
        offset = offset.saturating_add(frame_len);
    }
    if frames.is_empty() || sample_rate == 0 {
        return None;
    }
    Some((sample_rate, channels.max(1) as u16, frames))
}

fn relative_ticks(ticks: u64, origin: u64) -> u64 {
    const HALF: u64 = PTS_MODULUS / 2;
    let delta = ticks
        .saturating_add(PTS_MODULUS)
        .saturating_sub(origin)
        .checked_rem(PTS_MODULUS)
        .unwrap_or(0);
    // A delta in the upper half is a (small) negative offset: the PES
    // precedes the origin. Clamp it to zero; the alternative is a timestamp
    // almost one full 33-bit wrap in the future.
    if delta > HALF { 0 } else { delta }
}

fn parse_timestamp(data: &[u8]) -> u64 {
    // PTS/DTS encoding: 4 bits marker | 3 bits TS[32..30] | 1 marker |
    //                   15 bits TS[29..15] | 1 marker | 15 bits TS[14..0] | 1 marker
    let b0 = data.first().copied().unwrap_or(0) as u64;
    let b1 = data.get(1).copied().unwrap_or(0) as u64;
    let b2 = data.get(2).copied().unwrap_or(0) as u64;
    let b3 = data.get(3).copied().unwrap_or(0) as u64;
    let b4 = data.get(4).copied().unwrap_or(0) as u64;

    ((b0 >> 1) & 0x07) << 30 | (b1 << 22) | ((b2 >> 1) << 15) | (b3 << 7) | (b4 >> 1)
}

fn is_h264_keyframe(data: &[u8]) -> bool {
    // Look for IDR NAL unit (type 5) or SPS (type 7). Scanning the whole
    // frame is wasteful: the start code and first NAL headers sit at the
    // front, so cap the scan window.
    let limit = data.len().min(2048).saturating_sub(4);
    for i in 0..limit {
        if data.get(i) == Some(&0) && data.get(i.wrapping_add(1)) == Some(&0) {
            let start = if data.get(i.wrapping_add(2)) == Some(&1) {
                i.wrapping_add(3)
            } else if data.get(i.wrapping_add(2)) == Some(&0)
                && i.wrapping_add(3) < data.len()
                && data.get(i.wrapping_add(3)) == Some(&1)
            {
                i.wrapping_add(4)
            } else {
                continue;
            };
            if start < data.len() {
                let nal_type = data.get(start).copied().unwrap_or(0) & 0x1F;
                // IDR slice (5), or an SPS (7) that precedes it.
                if nal_type == 5 || nal_type == 7 {
                    return true;
                }
            }
        }
    }
    false
}

fn is_h265_keyframe(data: &[u8]) -> bool {
    // Look for IDR/CRA/BLA NAL units (types 16-23). The first NALUs
    // (VPS/SPS/IDR) carry the answer, so only scan the frame head.
    let limit = data.len().min(2048).saturating_sub(4);
    for i in 0..limit {
        if data.get(i) == Some(&0) && data.get(i.wrapping_add(1)) == Some(&0) {
            let start = if data.get(i.wrapping_add(2)) == Some(&1) {
                i.wrapping_add(3)
            } else if data.get(i.wrapping_add(2)) == Some(&0)
                && i.wrapping_add(3) < data.len()
                && data.get(i.wrapping_add(3)) == Some(&1)
            {
                i.wrapping_add(4)
            } else {
                continue;
            };
            if start < data.len() {
                // Random access point: IDR/CRA/BLA (16–21); reserved
                // types 22/23 are not keyframes.
                if rtflow_media::bitstream::is_h265_random_access(data.get(start..).unwrap_or(&[]))
                {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_parsing() {
        // PTS = 90000 (1 second at 90kHz)
        // Encoding: 0010 PTS[32..30] 1 PTS[29..15] 1 PTS[14..0] 1
        // 90000 = 0x15F90
        // PTS[32..30] = 0, PTS[29..15] = 2, PTS[14..0] = 0x5F90 = 24464
        // Byte 0: 0010 000 1 = 0x21
        // Byte 1-2: 0000 0000 0000 010 1 = 0x00 0x05 (PTS[29..15]=2, shifted)
        // Byte 3-4: 0111 1111 0010 000 1 = 0xBF 0x21 (PTS[14..0]=24464)
        // Actually let's compute properly:
        // PTS = 90000
        // byte0 = 0x20 | ((PTS >> 29) & 0x0E) | 0x01 = 0x21
        // byte1 = (PTS >> 22) & 0xFF = 0x00
        // byte2 = ((PTS >> 14) & 0xFE) | 0x01 = 0x05
        // byte3 = (PTS >> 7) & 0xFF = 0xBF
        // byte4 = ((PTS << 1) & 0xFE) | 0x01 = 0x21
        let data = [0x21, 0x00, 0x05, 0xBF, 0x21];
        let ts = parse_timestamp(&data);
        assert_eq!(ts, 90000);
    }

    #[test]
    fn aac_pes_is_split_into_raw_frames() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/h264-aac.ts");
        let data = std::fs::read(path).expect("fixture");
        let mut demuxer = TsStreamDemuxer::new();
        for chunk in data.chunks(188) {
            demuxer.push(chunk);
        }
        let units = demuxer.take_units();
        let audio: Vec<_> = units
            .iter()
            .filter(|unit| unit.codec == Codec::Aac)
            .collect();
        assert!(
            audio.len() >= 8,
            "expected split AAC frames, got {}",
            audio.len()
        );
        for unit in &audio {
            assert_ne!(unit.data[0], 0xFF, "ADTS header must be stripped");
        }
        for pair in audio.windows(2) {
            assert!(pair[1].pts > pair[0].pts, "AAC timestamps must advance");
            assert_eq!(
                pair[1].rtp_timestamp.wrapping_sub(pair[0].rtp_timestamp),
                1024,
                "AAC RTP timestamps must advance by one 1024-sample frame"
            );
        }
        let description = demuxer.description().expect("description");
        let track = description
            .tracks
            .iter()
            .find(|track| track.codec == Codec::Aac)
            .expect("audio track");
        assert_eq!(track.clock_rate, 48_000);
    }

    #[test]
    fn timestamps_before_origin_are_clamped() {
        assert_eq!(relative_ticks(126_000, 127_920), 0);
        assert_eq!(relative_ticks(127_920, 127_920), 0);
        assert_eq!(relative_ticks(129_840, 127_920), 1_920);
    }

    #[test]
    fn demuxes_external_gst_ts_sample_when_env_set() {
        let Ok(path) = std::env::var("GST_TS_SAMPLE") else {
            return;
        };
        let data = std::fs::read(&path).expect("sample file");
        let mut demuxer = TsStreamDemuxer::new();
        for chunk in data.chunks(188 * 7) {
            demuxer.push(chunk);
        }
        let units = demuxer.take_units();
        let mut counts: std::collections::HashMap<u8, usize> = std::collections::HashMap::new();
        for unit in &units {
            *counts.entry(unit.track_id).or_default() += 1;
        }
        eprintln!("units total={} per_track={:?}", units.len(), counts);
        for unit in units.iter().take(6) {
            eprintln!(
                "unit track={} codec={:?} pts={:?} dts={:?} rtp={} key={} len={}",
                unit.track_id,
                unit.codec,
                unit.pts,
                unit.dts,
                unit.rtp_timestamp,
                unit.is_keyframe,
                unit.data.len()
            );
        }
        eprintln!("description={:?}", demuxer.description());
        assert!(
            units.iter().any(|u| u.codec == Codec::H264),
            "no H264 units"
        );
        assert!(units.iter().any(|u| u.codec == Codec::Aac), "no AAC units");
    }
    #[test]
    fn demuxer_creation() {
        let mut demuxer = TsStreamDemuxer::new();
        assert!(demuxer.description().is_none());
        assert!(demuxer.take_units().is_empty());
    }
    #[test]
    fn section_pointer_out_of_bounds_is_ignored() {
        let mut demuxer = TsStreamDemuxer::new();
        // pointer=183 but only a few bytes follow: must not panic.
        demuxer.parse_pat(&[183, 0x00, 0xB0], true);
        demuxer.parse_pmt(&[183, 0x02, 0xB0], true);
        demuxer.parse_pat(&[], true);
        demuxer.parse_pmt(&[], true);
        // section_length smaller than the CRC size must not underflow.
        let mut pat = vec![0u8; 12];
        pat[1] = 0xB0;
        pat[2] = 0x02;
        demuxer.parse_pat(&pat, false);
        let mut pmt = vec![0u8; 12];
        pmt[1] = 0xB0;
        pmt[2] = 0x02;
        demuxer.parse_pmt(&pmt, false);
    }

    #[test]
    fn truncations_and_mutations_never_panic() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/h264-aac.ts");
        let data = std::fs::read(path).expect("fixture");
        let sample = &data[..188 * 4];
        for len in 0..=sample.len() {
            let mut demuxer = TsStreamDemuxer::new();
            demuxer.push(&sample[..len]);
            let _ = demuxer.take_units();
            let _ = demuxer.description();
        }
        for pos in 0..sample.len() {
            for xor in [0xFFu8, 0x80, 0x01] {
                let mut mutated = sample.to_vec();
                mutated[pos] ^= xor;
                let mut demuxer = TsStreamDemuxer::new();
                demuxer.push(&mutated);
                let _ = demuxer.take_units();
                let _ = demuxer.description();
            }
        }
    }
}
