//! AV1 RTP payload (aomediacodec.github.io/av1-rtp-spec, v1.0).
//!
//! The aggregation header is `Z Y W W N - - -`; each OBU element carries the
//! OBU header with the size bit cleared and no LEB size field. The
//! depacketizer restores the size field and emits a complete temporal unit.

use super::depacketizer::MAX_ASSEMBLY_BYTES;
use bytes::Bytes;
use rtflow_core::error::{Error, Result};

fn leb(data: &[u8]) -> Result<(u32, usize)> {
    let mut value = 0u32;
    for (index, byte) in data.iter().take(5).enumerate() {
        value |= u32::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok((value, index + 1));
        }
    }
    Err(Error::Media("invalid AV1 LEB128 size".into()))
}

fn put_leb(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// One OBU wired for RTP: header byte with the size bit cleared, the
/// optional extension byte, and a borrowed payload slice.
pub(crate) struct ObuRange<'a> {
    header: u8,
    extension: Option<u8>,
    payload: &'a [u8],
}

impl ObuRange<'_> {
    fn element_len(&self) -> usize {
        1 + usize::from(self.extension.is_some()) + self.payload.len()
    }
}

/// Split an AV1 temporal unit into OBU ranges; temporal delimiters and
/// padding OBUs are dropped as required by the payload format.
pub(crate) fn split_obus_ranges<'a>(data: &'a [u8]) -> Result<Vec<ObuRange<'a>>> {
    let mut offset = 0usize;
    let mut out = Vec::new();
    while offset < data.len() {
        let Some(header) = data.get(offset).copied() else {
            break;
        };
        offset += 1;
        if header & 0x80 != 0 {
            return Err(Error::Media("AV1 forbidden OBU bit".into()));
        }
        let obu_type = (header >> 3) & 0x0f;
        let extension = header & 0x04 != 0;
        let extension_byte = if extension {
            let byte = *data
                .get(offset)
                .ok_or_else(|| Error::Media("short AV1 OBU extension".into()))?;
            offset += 1;
            Some(byte)
        } else {
            None
        };
        let has_size = header & 0x02 != 0;
        let (size, used) = if has_size {
            let (size, used) = leb(data
                .get(offset..)
                .ok_or_else(|| Error::Media("short AV1 OBU payload".into()))?)?;
            (size as usize, used)
        } else {
            (data.len() - offset, 0)
        };
        offset += used;
        if offset + size > data.len() {
            return Err(Error::Media("short AV1 OBU payload".into()));
        }
        let Some(payload) = offset
            .checked_add(size)
            .and_then(|end| data.get(offset..end))
        else {
            return Err(Error::Media("short AV1 OBU payload".into()));
        };
        offset += size;
        if obu_type == 15 {
            continue;
        }
        out.push(ObuRange {
            header: header & !0x02,
            extension: extension_byte,
            payload,
        });
    }
    Ok(out)
}

/// Packetize one AV1 temporal unit into RTP payloads (without RTP headers).
/// One OBU element per packet, fragmented when it exceeds the MTU. `sequence`
/// is true for the first packet of the coded video sequence.
pub(crate) fn packetize(
    data: &[u8],
    max_payload: usize,
    keyframe: bool,
    sequence_sent: &mut bool,
) -> Result<Vec<(Bytes, bool)>> {
    if max_payload < 3 {
        return Err(Error::Media("MTU too small for AV1".into()));
    }
    let obus = split_obus_ranges(data)?;
    if obus.is_empty() {
        return Err(Error::Media("AV1 access unit has no OBU".into()));
    }
    let elements = obus;
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < elements.len() {
        let mut group_count = 0usize;
        let mut used = 1usize;
        while index + group_count < elements.len() && group_count < 3 {
            let Some(element) = elements.get(index + group_count) else {
                break;
            };
            let prefix = if group_count == 0 {
                0
            } else {
                leb_size(element.element_len())
            };
            if used + prefix + element.element_len() > max_payload {
                break;
            }
            used += prefix + element.element_len();
            group_count += 1;
        }
        if group_count == 0 {
            // Fragment one OBU element across packets, slicing the virtual
            // element (head bytes + payload) without materializing it.
            let Some(element) = elements.get(index) else {
                break;
            };
            let head_len = 1 + usize::from(element.extension.is_some());
            let total_len = head_len + element.payload.len();
            let chunk = max_payload - 1;
            let total = total_len.div_ceil(chunk).max(1);
            for part_index in 0..total {
                let mut header = 0x10u8; // W = 1
                if part_index > 0 {
                    header |= 0x80;
                } // Z
                if part_index + 1 < total {
                    header |= 0x40;
                } // Y
                if out.is_empty() && !*sequence_sent && keyframe {
                    header |= 0x08; // N bit: new coded video sequence
                    *sequence_sent = true;
                }
                let start = part_index * chunk;
                let end = (start + chunk).min(total_len);
                let mut payload = Vec::with_capacity(1 + (end - start));
                payload.push(header);
                let head_end = end.min(head_len);
                if start < head_end {
                    if start == 0 {
                        payload.push(element.header);
                    }
                    if head_len > 1
                        && start <= 1
                        && head_end > 1
                        && let Some(extension) = element.extension
                    {
                        payload.push(extension);
                    }
                }
                let payload_start = start.max(head_len);
                if end > payload_start
                    && let Some(slice) = element
                        .payload
                        .get(payload_start - head_len..end - head_len)
                {
                    payload.extend_from_slice(slice);
                }
                let marker = index + 1 == elements.len() && part_index + 1 == total;
                out.push((Bytes::from(payload), marker));
            }
            index += 1;
            continue;
        }
        let count = group_count as u8;
        let mut header = count << 4;
        if out.is_empty() && !*sequence_sent && keyframe {
            header |= 0x08; // N bit: new coded video sequence
            *sequence_sent = true;
        }
        let mut payload = Vec::with_capacity(used);
        payload.push(header);
        for position in 0..group_count {
            let Some(element) = elements.get(index + position) else {
                break;
            };
            if position + 1 < group_count {
                put_leb(&mut payload, element.element_len());
            }
            payload.push(element.header);
            if let Some(extension) = element.extension {
                payload.push(extension);
            }
            payload.extend_from_slice(element.payload);
        }
        index += group_count;
        let marker = index == elements.len();
        out.push((Bytes::from(payload), marker));
    }
    Ok(out)
}

fn leb_size(mut value: usize) -> usize {
    let mut size = 1;
    while value >= 0x80 {
        value >>= 7;
        size += 1;
    }
    size
}

/// Whether an AV1 frame-header payload starts with a KEY_FRAME:
/// `show_existing_frame` (1 bit, MSB first) must be 0 and the following
/// `frame_type` (2 bits) must be 0 (KEY_FRAME). Malformed/short payloads
/// are simply not keyframes.
fn av1_frame_header_is_keyframe(payload: &[u8]) -> bool {
    let Some(&first) = payload.first() else {
        return false;
    };
    first & 0x80 == 0 && (first >> 5) & 0x03 == 0
}

/// Reassemble AV1 OBU elements from RTP payloads.
#[derive(Debug, Default)]
pub(crate) struct Av1State {
    fragment: Option<Vec<u8>>,
    frame: Vec<u8>,
    keyframe: bool,
}

impl Av1State {
    fn reset(&mut self) {
        self.fragment = None;
        self.frame.clear();
        self.keyframe = false;
    }

    fn add_element(&mut self, element: &[u8]) -> Result<()> {
        let header = *element
            .first()
            .ok_or_else(|| Error::Media("empty AV1 OBU element".into()))?;
        let extension = header & 0x04 != 0;
        let payload_offset = if extension { 2 } else { 1 };
        if element.len() < payload_offset {
            return Err(Error::Media("short AV1 OBU element".into()));
        }
        let payload = element
            .get(payload_offset..)
            .ok_or_else(|| Error::Media("short AV1 OBU element".into()))?;
        let restored_len = payload_offset + leb_size(payload.len()) + payload.len();
        if self.frame.len().saturating_add(restored_len) > MAX_ASSEMBLY_BYTES {
            self.reset();
            return Err(Error::Media("AV1 access unit exceeds size limit".into()));
        }
        let obu_type = (header >> 3) & 0x0f;
        if obu_type == 1 {
            // Sequence header OBU: starts a coded video sequence.
            self.keyframe = true;
        }
        if (obu_type == 3 || obu_type == 6) && av1_frame_header_is_keyframe(payload) {
            // Frame-header / frame OBU whose frame_type is KEY_FRAME.
            // Later GOP keyframes often repeat neither the sequence
            // header nor the N bit, so this is the only reliable signal.
            self.keyframe = true;
        }
        self.frame.push(header | 0x02);
        if extension {
            self.frame.push(element.get(1).copied().unwrap_or(0));
        }
        put_leb(&mut self.frame, payload.len());
        self.frame.extend_from_slice(payload);
        Ok(())
    }

    fn finish_fragment(&mut self) -> Result<()> {
        if let Some(element) = self.fragment.take() {
            self.add_element(&element)?;
        }
        Ok(())
    }

    pub(crate) fn depacketize(
        &mut self,
        payload: &[u8],
        marker: bool,
    ) -> Result<Option<(Bytes, bool)>> {
        if payload.len() < 2 {
            return Err(Error::Media("short AV1 RTP payload".into()));
        }
        let aggregation = payload.first().copied().unwrap_or(0);
        let body = payload.get(1..).unwrap_or(&[]);
        let continuation = aggregation & 0x80 != 0;
        let last_fragment = aggregation & 0x40 != 0;
        let count = (aggregation >> 4) & 0x03;
        if aggregation & 0x08 != 0 {
            // N bit: first packet of a new coded video sequence
            // (ffmpeg sets it on keyframe temporal units, agg 0x68).
            self.keyframe = true;
        }
        if !continuation {
            // A fresh element discards any stale fragment from a
            // previous, incomplete access unit.
            self.fragment = None;
        }
        let elements = count.max(1) as usize;
        let mut offset = 0usize;
        for index in 0..elements {
            let is_first = index == 0;
            let is_last = index + 1 == elements;
            // Length fields are present for every element except a
            // trailing element (whose length runs to the packet end)
            // and except a lone continuation element. A continuation
            // element followed by more elements in the same packet
            // (agg 0xa0-style) does carry a length prefix.
            let has_length = if is_first && continuation {
                elements > 1
            } else {
                !(is_last && count > 0)
            };
            let length = if has_length {
                let (length, used) = leb(body
                    .get(offset..)
                    .ok_or_else(|| Error::Media("short AV1 OBU element".into()))?)?;
                offset += used;
                length as usize
            } else {
                body.len() - offset
            };
            if offset + length > body.len() {
                return Err(Error::Media("short AV1 OBU element".into()));
            }
            let Some(element) = offset
                .checked_add(length)
                .and_then(|end| body.get(offset..end))
            else {
                return Err(Error::Media("short AV1 OBU element".into()));
            };
            offset += length;
            if is_first && continuation {
                let Some(fragment) = self.fragment.as_mut() else {
                    return Ok(None);
                };
                if fragment.len().saturating_add(element.len()) > MAX_ASSEMBLY_BYTES {
                    self.reset();
                    return Err(Error::Media("AV1 access unit exceeds size limit".into()));
                }
                fragment.extend_from_slice(element);
                // The continued OBU ends here unless this element is
                // also the last one and it fragments again (Y=1).
                if !is_last || !last_fragment {
                    self.finish_fragment()?;
                }
            } else if is_last && last_fragment {
                if element.len() > MAX_ASSEMBLY_BYTES {
                    self.reset();
                    return Err(Error::Media("AV1 access unit exceeds size limit".into()));
                }
                self.fragment = Some(element.to_vec());
            } else {
                self.add_element(element)?;
            }
        }
        if !marker {
            return Ok(None);
        }
        if self.frame.is_empty() && self.fragment.is_none() {
            return Ok(None);
        }
        if let Some(fragment) = self.fragment.take() {
            self.add_element(&fragment)?;
        }
        let data = std::mem::take(&mut self.frame);
        let keyframe = std::mem::take(&mut self.keyframe);
        Ok(Some((Bytes::from(data), keyframe)))
    }
}
