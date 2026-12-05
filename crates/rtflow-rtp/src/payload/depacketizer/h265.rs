use super::Depacketizer;
use bytes::Bytes;
use rtflow_core::error::{Error, Result};

impl Depacketizer {
    /// Handle one H.265 RTP payload (see the H.264 handler for the model).
    pub(super) fn h265(&mut self, p: Bytes) -> Result<Option<bool>> {
        if p.len() < 2 {
            return Err(Error::Media("short H265 RTP payload".into()));
        }
        let typ = (p[0] >> 1) & 0x3f;
        if typ == 48 {
            let mut offset = 2;
            let mut keyframe = false;
            let mut nals = 0usize;
            while offset + 2 <= p.len() {
                let size = u16::from_be_bytes([p[offset], p[offset + 1]]) as usize;
                offset += 2;
                if size < 2 || offset + size > p.len() {
                    return Err(Error::Media("invalid H265 AP".into()));
                }
                self.reserve_au(size + 4)?;
                self.append_nal_start();
                self.au.extend_from_slice(&p[offset..offset + size]);
                keyframe |=
                    rtflow_media::bitstream::is_h265_random_access(&p[offset..offset + size]);
                nals += 1;
                offset += size;
            }
            if offset != p.len() || nals == 0 {
                return Err(Error::Media("trailing H265 AP bytes".into()));
            }
            return Ok(Some(keyframe));
        }
        if typ != 49 {
            self.reserve_au(p.len() + 4)?;
            self.append_nal_start();
            self.au.extend_from_slice(&p);
            return Ok(Some(rtflow_media::bitstream::is_h265_random_access(
                &p[..2.min(p.len())],
            )));
        }
        // FU fragmentation unit.
        if p.len() < 3 {
            return Err(Error::Media("short H265 FU".into()));
        }
        let start = p[2] & 0x80 != 0;
        let end = p[2] & 0x40 != 0;
        if start {
            self.reserve_au(p.len() + 4)?;
            self.append_nal_start();
            self.au
                .extend_from_slice(&[(p[0] & 0x81) | ((p[2] & 0x3f) << 1), p[1]]);
            self.au.extend_from_slice(&p[3..]);
            // Latch the keyframe flag (see the H.264 FU-A handling).
            self.fu_is_keyframe = matches!(p[2] & 0x3f, 16..=21);
            self.fu_in_flight = true;
        } else {
            if !self.fu_in_flight {
                return Err(Error::Media("H265 FU continuation without start".into()));
            }
            self.reserve_au(p.len() - 3)?;
            self.au.extend_from_slice(&p[3..]);
        }
        if end {
            self.fu_in_flight = false;
            return Ok(Some(std::mem::take(&mut self.fu_is_keyframe)));
        }
        Ok(None)
    }
}
