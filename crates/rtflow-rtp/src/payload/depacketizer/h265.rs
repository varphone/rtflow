use super::Depacketizer;
use bytes::Bytes;
use rtflow_core::error::{Error, Result};

impl Depacketizer {
    /// Handle one H.265 RTP payload (see the H.264 handler for the model).
    pub(super) fn h265(&mut self, p: Bytes) -> Result<Option<bool>> {
        if p.len() < 2 {
            return Err(Error::Media("short H265 RTP payload".into()));
        }
        let first_byte = p.first().copied().unwrap_or(0);
        let second_byte = p.get(1).copied().unwrap_or(0);
        let typ = (first_byte >> 1) & 0x3f;
        if typ == 48 {
            let mut offset: usize = 2;
            let mut keyframe = false;
            let mut nals = 0usize;
            while offset.saturating_add(2) <= p.len() {
                let size = u16::from_be_bytes([
                    p.get(offset).copied().unwrap_or(0),
                    p.get(offset.saturating_add(1)).copied().unwrap_or(0),
                ]) as usize;
                offset = offset.saturating_add(2);
                if size < 2 || offset.saturating_add(size) > p.len() {
                    return Err(Error::Media("invalid H265 AP".into()));
                }
                self.reserve_au(size + 4)?;
                self.append_nal_start();
                let Some(segment) = p.get(offset..offset.saturating_add(size)) else {
                    return Err(Error::Media("invalid H265 AP".into()));
                };
                self.au.extend_from_slice(segment);
                keyframe |= rtflow_media::bitstream::is_h265_random_access(segment);
                nals = nals.saturating_add(1);
                offset = offset.saturating_add(size);
            }
            if offset != p.len() || nals == 0 {
                return Err(Error::Media("trailing H265 AP bytes".into()));
            }
            return Ok(Some(keyframe));
        }
        if typ != 49 {
            self.reserve_au(p.len().saturating_add(4))?;
            self.append_nal_start();
            self.au.extend_from_slice(&p);
            return Ok(Some(rtflow_media::bitstream::is_h265_random_access(
                p.get(..2.min(p.len())).unwrap_or(&[]),
            )));
        }
        // FU fragmentation unit.
        if p.len() < 3 {
            return Err(Error::Media("short H265 FU".into()));
        }
        let third_byte = p.get(2).copied().unwrap_or(0);
        let start = third_byte & 0x80 != 0;
        let end = third_byte & 0x40 != 0;
        if start {
            self.reserve_au(p.len().saturating_add(4))?;
            self.append_nal_start();
            self.au.extend_from_slice(&[
                (first_byte & 0x81) | ((third_byte & 0x3f) << 1),
                second_byte,
            ]);
            self.au.extend_from_slice(p.get(3..).unwrap_or(&[]));
            // Latch the keyframe flag (see the H.264 FU-A handling).
            self.fu_is_keyframe = matches!(third_byte & 0x3f, 16..=21);
            self.fu_in_flight = true;
        } else {
            if !self.fu_in_flight {
                return Err(Error::Media("H265 FU continuation without start".into()));
            }
            self.reserve_au(p.len().saturating_sub(3))?;
            self.au.extend_from_slice(p.get(3..).unwrap_or(&[]));
        }
        if end {
            self.fu_in_flight = false;
            return Ok(Some(std::mem::take(&mut self.fu_is_keyframe)));
        }
        Ok(None)
    }
}
