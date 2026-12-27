use super::Depacketizer;
use crate::RtpPacket;
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec};

impl Depacketizer {
    pub(super) fn audio(&mut self, p: RtpPacket, out: &mut Vec<AccessUnit>) -> Result<()> {
        let timestamp = p.header.timestamp;
        match self.codec {
            Codec::Aac => {
                if p.payload.len() < 4 {
                    return Err(Error::Media("short AAC AU header".into()));
                }
                let header_bits = u16::from_be_bytes([
                    p.payload.first().copied().unwrap_or(0),
                    p.payload.get(1).copied().unwrap_or(0),
                ]) as usize;
                if !header_bits.is_multiple_of(16) || header_bits == 0 {
                    return Err(Error::Media("invalid AAC AU-headers-length".into()));
                }
                let au_count = header_bits / 16;
                let header_end = 2usize.saturating_add(au_count.saturating_mul(2));
                if p.payload.len() < header_end {
                    return Err(Error::Media("AAC AU headers exceed payload".into()));
                }
                let mut data_offset = header_end;
                for i in 0..au_count {
                    let Some(ah_slice) = p.payload.get(
                        2usize.saturating_add(i.saturating_mul(2))
                            ..2usize.saturating_add(i.saturating_mul(2)).saturating_add(2),
                    ) else {
                        return Err(Error::Media("AAC AU headers exceed payload".into()));
                    };
                    let ah = u16::from_be_bytes(ah_slice.try_into().unwrap_or_default());
                    let size = (ah >> 3) as usize;
                    if data_offset.saturating_add(size) > p.payload.len() {
                        return Err(Error::Media("AAC AU-size exceeds payload".into()));
                    }
                    // Senders may aggregate several AUs into one packet
                    // sharing the packet timestamp (e.g. ffmpeg RTSP
                    // batches ~7 AAC frames). Expand per-AU timestamps by
                    // the 1024-sample AAC frame step (MPEG4-GENERIC clock
                    // rate equals the sample rate) so downstream egress
                    // does not bunch distinct frames onto one tick.
                    let au_ts = timestamp.wrapping_add((i as u32).saturating_mul(1024));
                    let pts = self.pts_from_timestamp(au_ts);
                    out.push(AccessUnit {
                        nal_offsets: None,
                        track_id: self.track_id,
                        codec: self.codec,
                        pts,
                        dts: None,
                        rtp_timestamp: au_ts,
                        is_keyframe: true,
                        data: p
                            .payload
                            .slice(data_offset..data_offset.saturating_add(size)),
                    });
                    data_offset = data_offset.saturating_add(size);
                }
                Ok(())
            }
            Codec::G726_16 | Codec::G726_24 | Codec::G726_32 | Codec::G726_40 => {
                let frame_bytes = match self.codec {
                    Codec::G726_16 => 40,
                    Codec::G726_24 => 60,
                    Codec::G726_32 => 80,
                    Codec::G726_40 => 100,
                    _ => return Err(Error::Media("unsupported G.726 codec".into())),
                };
                if p.payload.is_empty() || !p.payload.len().is_multiple_of(frame_bytes) {
                    return Err(Error::Media("invalid G.726 payload length".into()));
                }
                let pts = self.pts_from_timestamp(timestamp);
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.track_id,
                    codec: self.codec,
                    pts,
                    dts: None,
                    rtp_timestamp: timestamp,
                    is_keyframe: true,
                    data: p.payload,
                });
                Ok(())
            }
            Codec::Mp3 => {
                // RFC 2250: 16 bits MBZ followed by a 16-bit fragment offset.
                // Reassemble fragments until the RTP marker completes the
                // frame; offset 0 starts a new frame. Some senders (live555's
                // MPEG audio sink) never set the marker bit, so a frame with
                // no marker is flushed when the next frame's offset-0 packet
                // arrives instead of being discarded.
                if p.payload.len() < 4 {
                    return Err(Error::Media("short MPEG audio payload".into()));
                }
                let offset = usize::from(u16::from_be_bytes([
                    p.payload.get(2).copied().unwrap_or(0),
                    p.payload.get(3).copied().unwrap_or(0),
                ]));
                let data = p.payload.get(4..).unwrap_or(&[]);
                if offset == 0 {
                    if !self.au.is_empty() {
                        let first_ts = self.current_timestamp.unwrap_or(timestamp);
                        let pts = self.pts_from_timestamp(first_ts);
                        out.push(AccessUnit {
                            nal_offsets: None,
                            track_id: self.track_id,
                            codec: self.codec,
                            pts,
                            dts: None,
                            rtp_timestamp: first_ts,
                            is_keyframe: true,
                            data: std::mem::take(&mut self.au).freeze(),
                        });
                    }
                    self.current_timestamp = Some(timestamp);
                } else if self.au.len() != offset {
                    // Out-of-order or a lost fragment: drop the partial frame
                    // and wait for the next offset 0.
                    self.au.clear();
                    self.current_timestamp = None;
                    return Ok(());
                }
                self.reserve_au(data.len())?;
                self.au.extend_from_slice(data);
                if !p.header.marker {
                    return Ok(());
                }
                let first_ts = self.current_timestamp.unwrap_or(timestamp);
                let pts = self.pts_from_timestamp(first_ts);
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.track_id,
                    codec: self.codec,
                    pts,
                    dts: None,
                    rtp_timestamp: first_ts,
                    is_keyframe: true,
                    data: std::mem::take(&mut self.au).freeze(),
                });
                self.current_timestamp = None;
                Ok(())
            }
            Codec::Ac3 | Codec::Eac3 => {
                // RFC 4184 / RFC 4598: 2-byte payload header. FT/F=0 carries
                // NF complete frames (split via syncframe lengths);
                // fragments reassemble until the RTP marker.
                if p.payload.len() < 2 {
                    return Err(Error::Media("short AC-3 payload".into()));
                }
                let word = u16::from_be_bytes([
                    p.payload.first().copied().unwrap_or(0),
                    p.payload.get(1).copied().unwrap_or(0),
                ]);
                let nf = usize::from(word & 0xff);
                let complete = if self.codec == Codec::Eac3 {
                    (word >> 8) & 1 == 0
                } else {
                    (word >> 8) & 3 == 0
                };
                let data = p.payload.get(2..).unwrap_or(&[]);
                if complete {
                    self.au.clear();
                    self.current_timestamp = None;
                    let mut offset = 0usize;
                    for index in 0..nf.max(1) {
                        let slice = data.get(offset..).unwrap_or(&[]);
                        let info = rtflow_media::bitstream::ac3_frame_info(
                            slice,
                            self.codec == Codec::Eac3,
                        )
                        .ok_or_else(|| Error::Media("invalid AC-3 frame header".into()))?;
                        if slice.len() < info.frame_length {
                            return Err(Error::Media("truncated AC-3 frame".into()));
                        }
                        let ts = timestamp
                            .wrapping_add((index as u32).saturating_mul(info.samples_per_frame));
                        let pts = self.pts_from_timestamp(ts);
                        out.push(AccessUnit {
                            nal_offsets: None,
                            track_id: self.track_id,
                            codec: self.codec,
                            pts,
                            dts: None,
                            rtp_timestamp: ts,
                            is_keyframe: true,
                            data: p.payload.slice(
                                2usize.saturating_add(offset)
                                    ..2usize
                                        .saturating_add(offset)
                                        .saturating_add(info.frame_length),
                            ),
                        });
                        offset = offset.saturating_add(info.frame_length);
                    }
                    return Ok(());
                }
                let is_initial = data.first() == Some(&0x0b) && data.get(1) == Some(&0x77);
                if is_initial {
                    self.au.clear();
                    self.current_timestamp = Some(timestamp);
                } else if self.au.is_empty() {
                    return Ok(());
                }
                self.reserve_au(data.len())?;
                self.au.extend_from_slice(data);
                if !p.header.marker {
                    return Ok(());
                }
                let first_ts = self.current_timestamp.unwrap_or(timestamp);
                let pts = self.pts_from_timestamp(first_ts);
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.track_id,
                    codec: self.codec,
                    pts,
                    dts: None,
                    rtp_timestamp: first_ts,
                    is_keyframe: true,
                    data: std::mem::take(&mut self.au).freeze(),
                });
                self.current_timestamp = None;
                Ok(())
            }
            Codec::Text => {
                // T.140 text (RFC 4103): live555 sends the raw cue bytes
                // with no redundancy header; strict senders prepend one
                // primary-block header octet (0x01), stripped below on
                // the first fragment of a cue. Fragments of one cue share
                // a timestamp; a cue ends on the marker or when the
                // timestamp changes (live555 sets the marker on the
                // first packet after an idle period instead of the last).
                // Empty unmarked packets are idle keepalives.
                if self
                    .current_timestamp
                    .is_some_and(|current| current != timestamp)
                {
                    let first_ts = self.current_timestamp.unwrap_or(timestamp);
                    let pts = self.pts_from_timestamp(first_ts);
                    out.push(AccessUnit {
                        nal_offsets: None,
                        track_id: self.track_id,
                        codec: self.codec,
                        pts,
                        dts: None,
                        rtp_timestamp: first_ts,
                        is_keyframe: true,
                        data: std::mem::take(&mut self.au).freeze(),
                    });
                    self.current_timestamp = None;
                }
                let mut data: &[u8] = &p.payload;
                if self.au.is_empty()
                    && self.current_timestamp.is_none()
                    && data.first() == Some(&0x01)
                {
                    data = data.get(1..).unwrap_or(&[]);
                }
                if data.is_empty() && self.au.is_empty() && !p.header.marker {
                    return Ok(());
                }
                self.current_timestamp = Some(timestamp);
                self.reserve_au(data.len())?;
                self.au.extend_from_slice(data);
                if !p.header.marker {
                    return Ok(());
                }
                let first_ts = self.current_timestamp.unwrap_or(timestamp);
                let pts = self.pts_from_timestamp(first_ts);
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.track_id,
                    codec: self.codec,
                    pts,
                    dts: None,
                    rtp_timestamp: first_ts,
                    is_keyframe: true,
                    data: std::mem::take(&mut self.au).freeze(),
                });
                self.current_timestamp = None;
                Ok(())
            }
            Codec::Opus | Codec::Pcma | Codec::Pcmu | Codec::G722 => {
                let pts = self.pts_from_timestamp(timestamp);
                out.push(AccessUnit {
                    nal_offsets: None,
                    track_id: self.track_id,
                    codec: self.codec,
                    pts,
                    dts: None,
                    rtp_timestamp: timestamp,
                    is_keyframe: true,
                    data: p.payload,
                });
                Ok(())
            }
            // Never panic on an unhandled codec: a future SDP/feature
            // extension must fail this session cleanly instead of killing
            // the tokio task (and with it the whole stream).
            other => Err(Error::Media(format!(
                "depacketization not implemented for {other:?}"
            ))),
        }
    }
}
