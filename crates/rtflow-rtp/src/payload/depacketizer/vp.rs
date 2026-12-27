use super::Depacketizer;
use super::MAX_ASSEMBLY_BYTES;
use crate::RtpPacket;
use bytes::BytesMut;
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec};

impl Depacketizer {
    /// VP8/VP9 depacketization: strips the payload descriptor and
    /// reassembles fragments (same timestamp, B/S bit starts a frame,
    /// E bit or marker ends it). Returns the frame directly — VP8/VP9
    /// frames are single access units, they never aggregate.
    ///
    /// - VP8 (RFC 7741): 1-byte descriptor `X R N S PID`; keyframe when
    ///   the VP8 frame-header P bit (byte 0 of the frame) is 0.
    /// - VP9 (draft-ietf-payload-vp9): octet 0 `I P L F B E V Z`, with
    ///   I=1 followed by a 16-bit picture ID; keyframe when the VP9
    ///   uncompressed-header show_existing_frame and frame_type bits
    ///   (byte 0, bits 3..2) are both 0.
    pub(super) fn vp9_depacketize(
        &mut self,
        p: &RtpPacket,
        out: &mut Vec<AccessUnit>,
    ) -> Result<()> {
        let payload = &p.payload;
        if payload.is_empty() {
            return Err(Error::Media("empty VP8/VP9 packet".into()));
        }
        struct VpFragment<'a> {
            start_bit: bool,
            end_bit: bool,
            data: &'a [u8],
            keyframe: fn(&[u8]) -> bool,
        }
        let VpFragment {
            start_bit,
            end_bit,
            data,
            keyframe: keyframe_fn,
        } = if self.codec == Codec::Vp8 {
            let first = payload.first().copied().unwrap_or(0);
            let start_bit = first & 0x10 != 0;
            let mut offset = 1usize;
            // RFC 7741 extended control bits: X I L T K RSV. Skip the
            // optional PictureID (1 or 2 bytes), TL0PICIDX and the
            // TID/Y/KEYIDX octet instead of letting them leak into the frame.
            if first & 0x80 != 0 {
                if payload.len() <= offset {
                    return Err(Error::Media("short VP8 payload descriptor".into()));
                }
                let ext = payload.get(offset).copied().unwrap_or(0);
                offset = offset.saturating_add(1);
                if ext & 0x80 != 0 {
                    if payload.len() <= offset {
                        return Err(Error::Media("short VP8 payload descriptor".into()));
                    }
                    let long = payload.get(offset).is_some_and(|byte| byte & 0x80 != 0);
                    offset = offset.saturating_add(1);
                    if long {
                        if payload.len() <= offset {
                            return Err(Error::Media("short VP8 payload descriptor".into()));
                        }
                        offset = offset.saturating_add(1);
                    }
                }
                if ext & 0x40 != 0 {
                    if payload.len() <= offset {
                        return Err(Error::Media("short VP8 payload descriptor".into()));
                    }
                    offset = offset.saturating_add(1);
                }
                if ext & 0x30 != 0 {
                    if payload.len() <= offset {
                        return Err(Error::Media("short VP8 payload descriptor".into()));
                    }
                    offset = offset.saturating_add(1);
                }
            }
            if payload.len() < offset {
                return Err(Error::Media("short VP8 payload descriptor".into()));
            }
            VpFragment {
                start_bit,
                end_bit: false,
                data: payload.get(offset..).unwrap_or(&[]),
                keyframe: |data| data.first().is_some_and(|byte| byte & 0x01 == 0),
            }
        } else {
            let first = payload.first().copied().unwrap_or(0);
            let mut offset = 1usize;
            // I=1: PictureID follows; the M bit of its first octet selects 7
            // or 15 bits (1 or 2 bytes).
            if first & 0x80 != 0 {
                if payload.len() <= offset {
                    return Err(Error::Media("short VP9 payload descriptor".into()));
                }
                let long = payload.get(offset).is_some_and(|byte| byte & 0x80 != 0);
                offset = offset.saturating_add(1);
                if long {
                    if payload.len() <= offset {
                        return Err(Error::Media("short VP9 payload descriptor".into()));
                    }
                    offset = offset.saturating_add(1);
                }
            }
            // L=1: one octet (flexible mode) or two octets (non-flexible mode,
            // the second is TL0PICIDX) of layer indices.
            if first & 0x20 != 0 {
                let layer_bytes = if first & 0x10 != 0 { 1 } else { 2 };
                if payload.len() < offset.saturating_add(layer_bytes) {
                    return Err(Error::Media("short VP9 payload descriptor".into()));
                }
                offset = offset.saturating_add(layer_bytes);
            }
            if first & 0x02 != 0 {
                return Err(Error::Media(
                    "VP9 scalability structure is unsupported".into(),
                ));
            }
            if first & 0x10 != 0 && first & 0x40 != 0 {
                return Err(Error::Media(
                    "VP9 flexible reference indices are unsupported".into(),
                ));
            }
            if payload.len() < offset {
                return Err(Error::Media("short VP9 payload descriptor".into()));
            }
            VpFragment {
                start_bit: first & 0x08 != 0,
                end_bit: first & 0x04 != 0,
                data: payload.get(offset..).unwrap_or(&[]),
                // VP9 uncompressed header (MSB-first): frame_marker(2),
                // profile_low(1), profile_high(1), show_existing_frame(1),
                // frame_type(1). Keyframe iff show_existing == 0 and
                // frame_type == KEY_FRAME(0): bits 3..2 of byte 0 both 0.
                keyframe: |data| data.first().is_some_and(|byte| byte & 0x0c == 0),
            }
        };
        if start_bit {
            // A new frame begins: drop any truncated previous frame.
            if let Some(prev) = self.vp_assembling.take() {
                tracing::debug!(bytes = prev.len(), "VP frame dropped (truncated)");
            }
            if data.len() > MAX_ASSEMBLY_BYTES {
                return Err(Error::Media(format!(
                    "VP frame exceeds {MAX_ASSEMBLY_BYTES} bytes"
                )));
            }
            self.vp_is_keyframe = keyframe_fn(data);
            self.vp_assembling = Some(BytesMut::from(data));
        } else if let Some(buffer) = &mut self.vp_assembling {
            if buffer.len().saturating_add(data.len()) > MAX_ASSEMBLY_BYTES {
                self.vp_assembling = None;
                self.vp_is_keyframe = false;
                return Err(Error::Media(format!(
                    "VP frame exceeds {MAX_ASSEMBLY_BYTES} bytes"
                )));
            }
            buffer.extend_from_slice(data);
        } else {
            // Continuation without a start (first fragment lost): drop
            // until the next start fragment.
            return Ok(());
        }
        let frame_complete = if self.codec == Codec::Vp8 {
            p.header.marker
        } else {
            // VP9: E bit or RTP marker ends the frame.
            p.header.marker || end_bit
        };
        if frame_complete && let Some(frame) = self.vp_assembling.take() {
            let is_keyframe = std::mem::take(&mut self.vp_is_keyframe);
            out.push(AccessUnit {
                nal_offsets: None,
                track_id: self.track_id,
                codec: self.codec,
                pts: self.pts_from_timestamp(p.header.timestamp),
                dts: None,
                rtp_timestamp: p.header.timestamp,
                is_keyframe,
                data: frame.freeze(),
            });
            return Ok(());
        }
        Ok(())
    }
}
