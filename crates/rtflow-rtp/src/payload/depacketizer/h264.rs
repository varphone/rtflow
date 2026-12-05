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
        let typ = p[0] & 0x1f;
        if typ == 24 {
            let mut offset = 1;
            let mut keyframe = false;
            let mut nals = 0usize;
            while offset + 2 <= p.len() {
                let size = u16::from_be_bytes([p[offset], p[offset + 1]]) as usize;
                offset += 2;
                if size == 0 || offset + size > p.len() {
                    return Err(Error::Media("invalid H264 STAP-A".into()));
                }
                self.reserve_au(size + 4)?;
                self.append_nal_start();
                self.au.extend_from_slice(&p[offset..offset + size]);
                keyframe |= (p[offset] & 0x1F) == 5;
                nals += 1;
                offset += size;
            }
            if offset != p.len() || nals == 0 {
                return Err(Error::Media("trailing H264 STAP-A bytes".into()));
            }
            return Ok(Some(keyframe));
        }
        if typ != 28 {
            // Single NAL: one copy into the AU buffer, start code included.
            self.reserve_au(p.len() + 4)?;
            self.append_nal_start();
            self.au.extend_from_slice(&p);
            return Ok(Some((p[0] & 0x1F) == 5));
        }
        // FU-A fragmentation unit.
        if p.len() < 2 {
            return Err(Error::Media("short H264 FU-A".into()));
        }
        let start = p[1] & 0x80 != 0;
        let end = p[1] & 0x40 != 0;
        if start {
            self.reserve_au(p.len() + 4)?;
            self.append_nal_start();
            self.au.extend_from_slice(&[(p[0] & 0xe0) | (p[1] & 0x1f)]);
            self.au.extend_from_slice(&p[2..]);
            // Latch the keyframe flag: continuation packets do not carry the
            // NAL type, so it must survive until the FU end packet.
            self.fu_is_keyframe = (p[1] & 0x1f) == 5;
            self.fu_in_flight = true;
        } else {
            if !self.fu_in_flight {
                return Err(Error::Media("H264 FU continuation without start".into()));
            }
            self.reserve_au(p.len() - 2)?;
            self.au.extend_from_slice(&p[2..]);
        }
        if end {
            self.fu_in_flight = false;
            return Ok(Some(std::mem::take(&mut self.fu_is_keyframe)));
        }
        Ok(None)
    }
}
