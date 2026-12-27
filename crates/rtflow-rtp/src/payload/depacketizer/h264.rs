use super::Depacketizer;
use bytes::Bytes;
use rtflow_core::error::{Error, Result};

impl Depacketizer {
    /// Append one Annex-B NAL: record its offset, write the start code, then
    /// the payload. The AU buffer therefore already has the final framing, so
    /// the completed access unit is handed out without a second copy.
    pub(super) fn append_nal_start(&mut self) {
        if self.au.capacity() == 0 && self.au_capacity > 0 {
            self.au = bytes::BytesMut::with_capacity(self.au_capacity);
        }
        self.nal_offsets.push(self.au.len() as u32);
        self.au.extend_from_slice(&[0, 0, 0, 1]);
    }

    /// Handle one H.264 RTP payload.
    ///
    /// Returns `Some(is_keyframe)` when a NAL completed (the bytes are already
    /// in `au`), `None` while a FU-A NAL is still being appended.
    pub(super) fn h264(&mut self, p: Bytes) -> Result<Option<bool>> {
        if p.is_empty() {
            return Err(Error::Media("empty H264 RTP payload".into()));
        }
        let first_byte = p.first().copied().unwrap_or(0);
        let typ = first_byte & 0x1f;
        if typ == 24 {
            let mut offset: usize = 1;
            let mut keyframe = false;
            let mut nals = 0usize;
            while offset.saturating_add(2) <= p.len() {
                let size = u16::from_be_bytes([
                    p.get(offset).copied().unwrap_or(0),
                    p.get(offset.saturating_add(1)).copied().unwrap_or(0),
                ]) as usize;
                offset = offset.saturating_add(2);
                if size == 0 || offset.saturating_add(size) > p.len() {
                    return Err(Error::Media("invalid H264 STAP-A".into()));
                }
                self.reserve_au(size + 4)?;
                self.append_nal_start();
                let Some(segment) = p.get(offset..offset.saturating_add(size)) else {
                    return Err(Error::Media("invalid H264 STAP-A".into()));
                };
                self.au.extend_from_slice(segment);
                keyframe |= (segment.first().copied().unwrap_or(0) & 0x1F) == 5;
                nals = nals.saturating_add(1);
                offset = offset.saturating_add(size);
            }
            if offset != p.len() || nals == 0 {
                return Err(Error::Media("trailing H264 STAP-A bytes".into()));
            }
            return Ok(Some(keyframe));
        }
        if typ != 28 {
            // Single NAL: one copy into the AU buffer, start code included.
            self.reserve_au(p.len().saturating_add(4))?;
            self.append_nal_start();
            self.au.extend_from_slice(&p);
            return Ok(Some((first_byte & 0x1F) == 5));
        }
        // FU-A fragmentation unit.
        if p.len() < 2 {
            return Err(Error::Media("short H264 FU-A".into()));
        }
        let second_byte = p.get(1).copied().unwrap_or(0);
        let start = second_byte & 0x80 != 0;
        let end = second_byte & 0x40 != 0;
        if start {
            self.reserve_au(p.len().saturating_add(4))?;
            self.append_nal_start();
            self.au
                .extend_from_slice(&[(first_byte & 0xe0) | (second_byte & 0x1f)]);
            self.au.extend_from_slice(p.get(2..).unwrap_or(&[]));
            // Latch the keyframe flag: continuation packets do not carry the
            // NAL type, so it must survive until the FU end packet.
            self.fu_is_keyframe = (second_byte & 0x1f) == 5;
            self.fu_in_flight = true;
        } else {
            if !self.fu_in_flight {
                return Err(Error::Media("H264 FU continuation without start".into()));
            }
            self.reserve_au(p.len().saturating_sub(2))?;
            self.au.extend_from_slice(p.get(2..).unwrap_or(&[]));
        }
        if end {
            self.fu_in_flight = false;
            return Ok(Some(std::mem::take(&mut self.fu_is_keyframe)));
        }
        Ok(None)
    }
}
