//! RTP fixed-header parsing with zero-copy payload slicing.
use bytes::Bytes;
use rtflow_core::error::{Error, Result};

#[derive(Clone, Debug)]
pub struct RtpHeader {
    pub marker: bool,
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
}
#[derive(Clone, Debug)]
pub struct RtpPacket {
    pub header: RtpHeader,
    pub payload: Bytes,
}
impl RtpPacket {
    pub fn parse(data: Bytes) -> Result<Self> {
        if data.len() < 12 {
            return Err(Error::Media("short RTP packet".into()));
        }
        let b0 = data.first().copied().unwrap_or(0);
        if b0 >> 6 != 2 {
            return Err(Error::Media("unsupported RTP version".into()));
        }
        let cc = (b0 & 15) as usize;
        let mut offset = 12usize.saturating_add(cc.saturating_mul(4));
        if data.len() < offset {
            return Err(Error::Media("truncated CSRC list".into()));
        }
        if b0 & 0x10 != 0 {
            if data.len() < offset.saturating_add(4) {
                return Err(Error::Media("truncated RTP extension".into()));
            }
            let n = u16::from_be_bytes([
                data.get(offset.saturating_add(2)).copied().unwrap_or(0),
                data.get(offset.saturating_add(3)).copied().unwrap_or(0),
            ]) as usize;
            offset = offset.saturating_add(4).saturating_add(n.saturating_mul(4));
            if data.len() < offset {
                return Err(Error::Media("truncated RTP extension data".into()));
            }
        }
        let end = if b0 & 0x20 != 0 {
            let n = match data.last() {
                Some(last) => *last as usize,
                None => return Err(Error::Media("invalid RTP padding".into())),
            };
            if n == 0 || n > data.len().saturating_sub(offset) {
                return Err(Error::Media("invalid RTP padding".into()));
            }
            data.len().saturating_sub(n)
        } else {
            data.len()
        };
        let byte1 = data.get(1).copied().unwrap_or(0);
        Ok(Self {
            header: RtpHeader {
                marker: byte1 & 0x80 != 0,
                payload_type: byte1 & 0x7f,
                sequence: u16::from_be_bytes([
                    data.get(2).copied().unwrap_or(0),
                    data.get(3).copied().unwrap_or(0),
                ]),
                timestamp: u32::from_be_bytes([
                    data.get(4).copied().unwrap_or(0),
                    data.get(5).copied().unwrap_or(0),
                    data.get(6).copied().unwrap_or(0),
                    data.get(7).copied().unwrap_or(0),
                ]),
                ssrc: u32::from_be_bytes([
                    data.get(8).copied().unwrap_or(0),
                    data.get(9).copied().unwrap_or(0),
                    data.get(10).copied().unwrap_or(0),
                    data.get(11).copied().unwrap_or(0),
                ]),
            },
            payload: data.slice(offset..end),
        })
    }
    pub fn encode_header(&self) -> [u8; 12] {
        let mut b = [0u8; 12];
        b[0] = 0x80;
        b[1] = ((self.header.marker as u8) << 7) | self.header.payload_type;
        b[2..4].copy_from_slice(&self.header.sequence.to_be_bytes());
        b[4..8].copy_from_slice(&self.header.timestamp.to_be_bytes());
        b[8..12].copy_from_slice(&self.header.ssrc.to_be_bytes());
        b
    }
    /// Encode header+payload into an existing buffer, reusing its capacity.
    pub fn encode_into(&self, out: &mut bytes::BytesMut) {
        out.clear();
        out.reserve(12usize.saturating_add(self.payload.len()));
        self.append_into(out);
    }

    /// Append header+payload to an existing buffer without clearing it.
    ///
    /// Used by [`crate::WireFrame`] to pack every packet of an access unit
    /// into one allocation instead of one buffer per packet.
    pub fn append_into(&self, out: &mut bytes::BytesMut) {
        out.extend_from_slice(&self.encode_header());
        out.extend_from_slice(&self.payload);
    }

    pub fn encode(&self) -> Bytes {
        let mut b = Vec::with_capacity(12usize.saturating_add(self.payload.len()));
        b.extend_from_slice(&self.encode_header());
        b.extend_from_slice(&self.payload);
        Bytes::from(b)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn wire() -> Vec<u8> {
        // V=2, P=1, X=1, CC=2; PT=96; seq=1; ts=2; ssrc=3; 2 CSRCs;
        // extension profile 0xBEDE len=1 word; payload; 3 padding bytes.
        let mut w = vec![0xB2u8, 96, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3];
        w.extend_from_slice(&[0u8; 8]); // CSRCs
        w.extend_from_slice(&[0xBE, 0xDE, 0, 1, 1, 2, 3, 4]); // ext hdr + data
        w.extend_from_slice(b"hello");
        w.extend_from_slice(&[9, 8, 3]); // padding, last byte = count
        w
    }

    #[test]
    fn parse_truncations_and_mutations_never_panic() {
        let wire = wire();
        // Every truncation prefix must return Ok/Err, never panic.
        for len in 0..=wire.len() {
            let _ = RtpPacket::parse(Bytes::copy_from_slice(&wire[..len]));
        }
        // Deterministic single-byte mutations over header-controlled fields.
        for pos in 0..wire.len() {
            for xor in [0xFFu8, 0x0F, 0x80, 0x01] {
                let mut mutated = wire.clone();
                mutated[pos] ^= xor;
                let _ = RtpPacket::parse(Bytes::from(mutated));
            }
        }
    }
}
