//! SRTCP encryption and authentication (RFC 3711 §3.4).
//!
//! SRTCP uses the same AES-128-CM cipher and HMAC-SHA1-80 authentication as SRTP,
//! but with separate keys and a different packet format:
//! - A 32-bit SRTCP index with an E (encryption) flag in the MSB.
//! - The authentication tag covers the entire SRTCP packet including the index.

use bytes::{BufMut, Bytes, BytesMut};
use rtflow_core::error::{Error, Result};

use super::auth::HmacSha1_80;
use super::cipher::Aes128Cm;
use super::replay::ReplayWindow;

/// Minimum SRTCP packet size: 8 bytes RTCP header.
const MIN_SRTCP_SIZE: usize = 8;

/// SRTCP encryptor/decryptor.
pub struct SrtcpContext {
    cipher: Aes128Cm,
    auth: HmacSha1_80,
    send_index: u32,
    replay: ReplayWindow,
    replay_initialized: bool,
}

impl SrtcpContext {
    /// Create a new SRTCP context with derived session keys.
    pub fn new(cipher_key: &[u8; 16], auth_key: &[u8; 20], salt: &[u8; 14]) -> Self {
        Self {
            cipher: Aes128Cm::new(cipher_key, salt),
            auth: HmacSha1_80::new(auth_key),
            send_index: 0,
            replay: ReplayWindow::new(),
            replay_initialized: false,
        }
    }

    /// Protect an RTCP compound packet: encrypt payload and append SRTCP index + auth tag.
    ///
    /// Input: raw RTCP compound packet (header + payload).
    /// Output: header + encrypted payload || SRTCP index (4 bytes) || auth tag (10 bytes).
    pub fn protect(&mut self, packet: &[u8]) -> Result<Bytes> {
        if packet.len() < MIN_SRTCP_SIZE {
            return Err(Error::Media("SRTCP packet too short".into()));
        }

        // RTCP header: first 8 bytes are not encrypted per RFC 3711 §3.4.
        let header_len = 8;
        let ssrc_start = 4;
        let ssrc = u32::from_be_bytes([
            packet.get(ssrc_start).copied().unwrap_or(0),
            packet.get(ssrc_start + 1).copied().unwrap_or(0),
            packet.get(ssrc_start + 2).copied().unwrap_or(0),
            packet.get(ssrc_start + 3).copied().unwrap_or(0),
        ]);

        // RFC 3711 SRTCP index is 31 bits; mask before using it both in the
        // wire field and as the cipher IV (must match unprotect, which masks).
        let index = self.send_index & 0x7FFF_FFFF;
        self.send_index = index.wrapping_add(1) & 0x7FFF_FFFF;

        // E flag (encryption) = 1, combined with 31-bit index.
        let srtcp_index = 0x8000_0000 | index;

        // Build output: header + encrypted payload + SRTCP index. The payload
        // is encrypted in place inside `output` (one allocation per packet,
        // previously one for the plaintext copy too).
        let mut output = BytesMut::with_capacity(packet.len().saturating_add(4).saturating_add(10));
        output.extend_from_slice(packet.get(..header_len).unwrap_or(&[]));

        let encrypted_start = output.len();
        output.extend_from_slice(packet.get(header_len..).unwrap_or(&[]));
        if encrypted_start < output.len()
            && let Some(ciphertext) = output.get_mut(encrypted_start..)
        {
            self.cipher.apply(ssrc, u64::from(index), ciphertext);
        }

        // Append SRTCP index.
        output.put_u32(srtcp_index);

        // Compute auth tag over: header + encrypted payload + SRTCP index.
        let tag = self.auth.tag(&output);
        output.extend_from_slice(&tag);

        Ok(output.freeze())
    }

    /// Unprotect an SRTCP packet: verify auth tag, decrypt payload.
    ///
    /// Input: SRTCP packet (header + encrypted payload + SRTCP index + auth tag).
    /// Output: original RTCP packet (header + payload).
    pub fn unprotect(&mut self, packet: &[u8]) -> Result<Bytes> {
        if packet.len() < MIN_SRTCP_SIZE + 4 + 10 {
            return Err(Error::Media("SRTCP packet too short".into()));
        }

        // Split off auth tag (last 10 bytes).
        let (body, tag_bytes) = packet.split_at(packet.len().saturating_sub(10));
        let mut tag = [0u8; 10];
        tag.copy_from_slice(tag_bytes);

        // Verify auth tag.
        if !self.auth.verify(body, &tag) {
            return Err(Error::Media("SRTCP authentication failed".into()));
        }

        // Split off SRTCP index (4 bytes before the tag).
        let (payload_with_index, _) = body.split_at(body.len().saturating_sub(4));
        let srtcp_index_bytes = body.get(body.len().saturating_sub(4)..).unwrap_or(&[]);
        let srtcp_index = u32::from_be_bytes([
            srtcp_index_bytes.first().copied().unwrap_or(0),
            srtcp_index_bytes.get(1).copied().unwrap_or(0),
            srtcp_index_bytes.get(2).copied().unwrap_or(0),
            srtcp_index_bytes.get(3).copied().unwrap_or(0),
        ]);

        let encrypted = (srtcp_index & 0x8000_0000) != 0;
        let index = srtcp_index & 0x7FFF_FFFF;
        if !self.replay_initialized {
            self.replay_initialized = true;
        }
        if !self.replay.check(u64::from(index)) {
            return Err(Error::Media("SRTCP replay detected".into()));
        }

        // RTCP header (first 8 bytes) + payload (rest minus index).
        let header_len = 8;
        let ssrc = u32::from_be_bytes([
            payload_with_index.get(4).copied().unwrap_or(0),
            payload_with_index.get(5).copied().unwrap_or(0),
            payload_with_index.get(6).copied().unwrap_or(0),
            payload_with_index.get(7).copied().unwrap_or(0),
        ]);

        let mut output = BytesMut::with_capacity(payload_with_index.len());
        output.extend_from_slice(payload_with_index.get(..header_len).unwrap_or(&[]));

        let payload_start = output.len();
        output.extend_from_slice(payload_with_index.get(header_len..).unwrap_or(&[]));
        if encrypted
            && payload_start < output.len()
            && let Some(plaintext) = output.get_mut(payload_start..)
        {
            self.cipher.apply(ssrc, index as u64, plaintext);
        }

        Ok(output.freeze())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protect_unprotect_roundtrip() {
        let cipher_key = [0x01u8; 16];
        let auth_key = [0x02u8; 20];
        let salt = [0x03u8; 14];

        // Minimal RTCP SR: 8 bytes header + 20 bytes body = 28 bytes.
        let rtcp = vec![
            0x80u8, 0xC8, 0x00, 0x06, // V=2, P=0, RC=0, PT=200, length=6
            0x00, 0x00, 0x00, 0x01, // SSRC = 1
            0xD4, 0x35, 0x12, 0x84, 0x6A, 0x86, 0x98, 0x5E, // NTP timestamp
            0x00, 0x00, 0x00, 0x00, // RTP timestamp
            0x00, 0x00, 0x00, 0x00, // Sender packet count
            0x00, 0x00, 0x00, 0x00, // Sender octet count
        ];

        let mut sender = SrtcpContext::new(&cipher_key, &auth_key, &salt);
        let mut receiver = SrtcpContext::new(&cipher_key, &auth_key, &salt);

        let protected = sender.protect(&rtcp).unwrap();
        // Protected = 28 (original) + 4 (index) + 10 (tag) = 42 bytes.
        assert_eq!(protected.len(), 42);

        let unprotected = receiver.unprotect(&protected).unwrap();
        assert_eq!(&unprotected[..], &rtcp[..]);
    }

    #[test]
    fn rejects_tampered_packet() {
        let cipher_key = [0x01u8; 16];
        let auth_key = [0x02u8; 20];
        let salt = [0x03u8; 14];

        let rtcp = vec![
            0x80u8, 0xC8, 0x00, 0x06, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];

        let mut sender = SrtcpContext::new(&cipher_key, &auth_key, &salt);
        let mut receiver = SrtcpContext::new(&cipher_key, &auth_key, &salt);

        let mut protected = sender.protect(&rtcp).unwrap().to_vec();
        // Tamper with a byte in the encrypted payload.
        protected[10] ^= 0xFF;

        assert!(receiver.unprotect(&protected).is_err());
    }

    #[test]
    fn rejects_truncated_packet() {
        let cipher_key = [0x01u8; 16];
        let auth_key = [0x02u8; 20];
        let salt = [0x03u8; 14];
        let mut receiver = SrtcpContext::new(&cipher_key, &auth_key, &salt);
        assert!(receiver.unprotect(&[0u8; 20]).is_err());
    }
    #[test]
    fn send_index_masks_to_31_bits_for_cipher_and_field() {
        let cipher_key = [0x01u8; 16];
        let auth_key = [0x02u8; 20];
        let salt = [0x03u8; 14];
        let rtcp = vec![
            0x80u8, 0xC8, 0x00, 0x06, 0x00, 0x00, 0x00, 0x01, 0xD4, 0x35, 0x12, 0x84, 0x6A, 0x86,
            0x98, 0x5E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let mut sender = SrtcpContext::new(&cipher_key, &auth_key, &salt);
        sender.send_index = 0x8000_0000;
        let protected = sender.protect(&rtcp).unwrap();
        let index_offset = protected.len() - 14;
        let index = u32::from_be_bytes([
            protected[index_offset],
            protected[index_offset + 1],
            protected[index_offset + 2],
            protected[index_offset + 3],
        ]);
        assert_eq!(index, 0x8000_0000, "E flag plus 31-bit index 0");
        let mut receiver = SrtcpContext::new(&cipher_key, &auth_key, &salt);
        assert_eq!(receiver.unprotect(&protected).unwrap(), rtcp);
        assert_eq!(sender.send_index, 1);
    }

    #[test]
    fn rejects_replayed_srtcp_packet() {
        let cipher_key = [0x01u8; 16];
        let auth_key = [0x02u8; 20];
        let salt = [0x03u8; 14];
        let rtcp = vec![
            0x80u8, 0xC8, 0x00, 0x06, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0,
        ];
        let mut sender = SrtcpContext::new(&cipher_key, &auth_key, &salt);
        let mut receiver = SrtcpContext::new(&cipher_key, &auth_key, &salt);
        let first = sender.protect(&rtcp).unwrap();
        let second = sender.protect(&rtcp).unwrap();
        receiver.unprotect(&first).unwrap();
        receiver.unprotect(&second).unwrap();
        assert!(receiver.unprotect(&first).is_err());
    }
}
