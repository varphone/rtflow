//! SRTP secure transport (RFC 3711).
//!
//! Provides encryption and authentication for RTP packets over UDP, protecting
//! against eavesdropping and tampering. The SRTP context holds session keys
//! derived from a master key/salt pair and manages per-SSRC receiver state
//! including replay protection.
//!
//! # Design
//!
//! - SRTP operates as an independent layer: call [`SrtpContext::protect_rtp`] before
//!   sending and [`SrtpContext::unprotect_rtp`] after receiving.
//! - The normal `rtflow_rtp::RtpPacket::parse` path operates on plaintext;
//!   SRTP decryption happens first, producing the plaintext bytes.
//! - Session keys are derived once via `key_derive::derive_session_keys`.
//! - SRTCP is handled separately via [`SrtcpContext`].

#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod auth;
mod cipher;
mod key_derive;
mod replay;
mod srtcp;

use bytes::{Bytes, BytesMut};
use rtflow_core::error::{Error, Result};
use std::collections::HashMap;

pub use key_derive::SessionKeys;

/// Upper bound on per-SSRC SRTP state (send and receive tables separately).
const MAX_SSRC_CONTEXTS: usize = 32;
pub use srtcp::SrtcpContext;

/// SRTP profile identifier.
///
/// Currently only `AES_128_CM_HMAC_SHA1_80` is supported (RFC 3711 default).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SrtpProfile(u8);

impl SrtpProfile {
    /// AES-128-CM cipher with HMAC-SHA1-80 authentication tag.
    pub const AES_128_CM_HMAC_SHA1_80: Self = Self(1);
}

/// SRTP context for protecting and unprotecting RTP packets.
///
/// Holds the send-direction keys and per-SSRC receiver state.
pub struct SrtpContext {
    // Send direction
    send_cipher: cipher::Aes128Cm,
    send_auth: auth::HmacSha1_80,
    send_state: HashMap<u32, SrtpSendState>,
    // Receive direction (one receiver per SSRC)
    receive: HashMap<u32, SrtpReceiver>,
    // Session keys for creating new receivers on demand
    cipher_key: [u8; 16],
    auth_key: [u8; 20],
    salt: [u8; 14],
    // RTCP session keys, for SRTCP contexts derived from the same master keys.
    rtcp_cipher_key: [u8; 16],
    rtcp_auth_key: [u8; 20],
    rtcp_salt: [u8; 14],
}

/// Per-SSRC send index state.
struct SrtpSendState {
    roc: u32,
    last_seq: u16,
    highest_index: u64,
    initialized: bool,
}

/// Per-SSRC receiver state.
struct SrtpReceiver {
    cipher: cipher::Aes128Cm,
    auth: auth::HmacSha1_80,
    replay: replay::ReplayWindow,
    roc: u32,
    last_seq: u16,
    initialized: bool,
}

impl SrtpContext {
    /// Create a new SRTP context from a master key and master salt.
    ///
    /// Derives all six session keys (RTP cipher/auth/salt + RTCP cipher/auth/salt).
    ///
    /// - `profile`: SRTP profile (currently only `AES_128_CM_HMAC_SHA1_80`).
    /// - `master_key`: 16-byte master key.
    /// - `master_salt`: 14-byte master salt.
    /// - `send_ssrc`: SSRC of the send direction (for constructing the IV).
    pub fn new(_profile: SrtpProfile, master_key: &[u8; 16], master_salt: &[u8; 14]) -> Self {
        let keys = key_derive::derive_session_keys(master_key, master_salt);
        Self::from_session_keys(&keys)
    }

    /// Create an SRTP context from already-derived session keys.
    pub fn from_session_keys(keys: &SessionKeys) -> Self {
        Self {
            send_cipher: cipher::Aes128Cm::new(&keys.rtp_cipher_key, &keys.rtp_salt),
            send_auth: auth::HmacSha1_80::new(&keys.rtp_auth_key),
            send_state: HashMap::new(),
            receive: HashMap::new(),
            cipher_key: keys.rtp_cipher_key,
            auth_key: keys.rtp_auth_key,
            salt: keys.rtp_salt,
            rtcp_cipher_key: keys.rtcp_cipher_key,
            rtcp_auth_key: keys.rtcp_auth_key,
            rtcp_salt: keys.rtcp_salt,
        }
    }

    /// Protect an RTP packet: encrypt the payload and append the authentication tag.
    ///
    /// Input: raw RTP packet bytes.
    /// Output: SRTP packet = encrypted RTP + auth tag (10 bytes).
    ///
    /// The RTP fixed header, CSRC list and header extension are authenticated
    /// but not encrypted; only the payload (including RTP padding) is
    /// encrypted, as specified by RFC 3711 §3.1 (header-extension encryption
    /// is a separate RFC 6904 profile and is not enabled here).
    pub fn protect_rtp(&mut self, packet: &[u8]) -> Result<Bytes> {
        if packet.len() < 12 {
            return Err(Error::Media("RTP packet too short for SRTP".into()));
        }

        // Parse minimal header fields to find the encryption boundary.
        let first_byte = packet.first().copied().unwrap_or(0);
        let cc = (first_byte & 0x0F) as usize;
        let header_end = 12usize.saturating_add(cc.saturating_mul(4));

        if packet.len() < header_end {
            return Err(Error::Media("truncated RTP CSRC list".into()));
        }

        // Check for header extension.
        let ext_end = if first_byte & 0x10 != 0 {
            if packet.len() < header_end.saturating_add(4) {
                return Err(Error::Media("truncated RTP extension header".into()));
            }
            let ext_len = u16::from_be_bytes([
                packet
                    .get(header_end.saturating_add(2))
                    .copied()
                    .unwrap_or(0),
                packet
                    .get(header_end.saturating_add(3))
                    .copied()
                    .unwrap_or(0),
            ]) as usize;
            let end = header_end
                .checked_add(4)
                .and_then(|value| value.checked_add(ext_len.checked_mul(4)?))
                .ok_or_else(|| Error::Media("RTP extension length overflow".into()))?;
            if end > packet.len() {
                return Err(Error::Media("truncated RTP extension data".into()));
            }
            end
        } else {
            header_end
        };

        // Handle padding.
        let payload_end = if first_byte & 0x20 != 0 {
            if ext_end >= packet.len() {
                return Err(Error::Media("invalid RTP padding".into()));
            }
            let pad_len = match packet.last() {
                Some(last) => *last as usize,
                None => return Err(Error::Media("invalid RTP padding".into())),
            };
            if pad_len == 0 || pad_len > packet.len().saturating_sub(ext_end) {
                return Err(Error::Media("invalid RTP padding".into()));
            }
            packet.len().saturating_sub(pad_len)
        } else {
            packet.len()
        };
        if payload_end < ext_end {
            return Err(Error::Media("invalid RTP extension/padding".into()));
        }

        let ssrc = u32::from_be_bytes([
            packet.get(8).copied().unwrap_or(0),
            packet.get(9).copied().unwrap_or(0),
            packet.get(10).copied().unwrap_or(0),
            packet.get(11).copied().unwrap_or(0),
        ]);
        let seq = u16::from_be_bytes([
            packet.get(2).copied().unwrap_or(0),
            packet.get(3).copied().unwrap_or(0),
        ]);
        if !self.send_state.contains_key(&ssrc) && self.send_state.len() >= MAX_SSRC_CONTEXTS {
            return Err(Error::Media("too many SRTP send SSRCs".into()));
        }
        let state = self.send_state.entry(ssrc).or_insert(SrtpSendState {
            roc: 0,
            last_seq: seq,
            highest_index: 0,
            initialized: false,
        });
        if state.initialized {
            if seq < state.last_seq && state.last_seq.saturating_sub(seq) > 0x8000 {
                state.roc = state.roc.wrapping_add(1);
            } else if seq > state.last_seq && seq.saturating_sub(state.last_seq) > 0x8000 {
                state.roc = state.roc.saturating_sub(1);
            }
        }
        let index = (u64::from(state.roc) << 16) | u64::from(seq);
        if state.initialized && index <= state.highest_index {
            return Err(Error::Media("SRTP send index reordered or replayed".into()));
        }
        state.last_seq = seq;
        state.highest_index = index;
        state.initialized = true;

        // Build output: header + encrypted extension/payload + padding + tag.
        // Everything is encrypted in place inside `output`, so one allocation
        // covers the packet (the old path allocated the plain copy, the output,
        // the 4-byte-ROC auth copy and a packet-sized keystream).
        let mut output = BytesMut::with_capacity(packet.len().saturating_add(4).saturating_add(10));

        // Authenticated header (through the optional extension) — copied verbatim.
        output.extend_from_slice(packet.get(..ext_end).unwrap_or(&[]));

        // Encrypt the payload in place (RFC 3711 §3.1: extension is not encrypted).
        let encrypted_start = output.len();
        output.extend_from_slice(packet.get(ext_end..payload_end).unwrap_or(&[]));
        if encrypted_start < output.len()
            && let Some(ciphertext) = output.get_mut(encrypted_start..)
        {
            self.send_cipher.apply(ssrc, index, ciphertext);
        }

        // Copy padding if present.
        if payload_end < packet.len() {
            output.extend_from_slice(packet.get(payload_end..).unwrap_or(&[]));
        }

        // Compute and append auth tag over (header + ciphertext + ROC).
        let roc = (index >> 16) as u32;
        let tag = self.send_auth.tag_parts(&[&output, &roc.to_be_bytes()]);
        output.extend_from_slice(&tag);

        Ok(output.freeze())
    }

    /// Unprotect an SRTP packet: verify auth tag and decrypt the payload.
    ///
    /// Input: SRTP packet (encrypted RTP + auth tag).
    /// Output: original RTP packet bytes.
    pub fn unprotect_rtp(&mut self, packet: &[u8]) -> Result<Bytes> {
        if packet.len() < 12 + 10 {
            return Err(Error::Media("SRTP packet too short".into()));
        }

        // Split off the auth tag (last 10 bytes).
        let (body, tag_bytes) = packet.split_at(packet.len().saturating_sub(10));
        let mut tag = [0u8; 10];
        tag.copy_from_slice(tag_bytes);

        // Parse SSRC from the header.
        let ssrc = u32::from_be_bytes([
            body.get(8).copied().unwrap_or(0),
            body.get(9).copied().unwrap_or(0),
            body.get(10).copied().unwrap_or(0),
            body.get(11).copied().unwrap_or(0),
        ]);

        // Authenticate before creating per-SSRC state: otherwise an attacker
        // could slowly exhaust memory with random SSRCs whose tags never
        // verify. The table is also bounded once authenticated.
        let existing = self.receive.contains_key(&ssrc);
        if !existing {
            if self.receive.len() >= MAX_SSRC_CONTEXTS {
                return Err(Error::Media("too many SRTP receive SSRCs".into()));
            }
            let auth = auth::HmacSha1_80::new(&self.auth_key);
            let verified = [0u32, 1u32]
                .into_iter()
                .any(|candidate| auth.verify_parts(&[body, &candidate.to_be_bytes()], &tag));
            if !verified {
                return Err(Error::Media("SRTP authentication failed".into()));
            }
        }

        // Get or create the receiver for this SSRC.
        let cipher_key = self.cipher_key;
        let auth_key = self.auth_key;
        let salt = self.salt;
        let receiver = self.receive.entry(ssrc).or_insert_with(|| SrtpReceiver {
            cipher: cipher::Aes128Cm::new(&cipher_key, &salt),
            auth: auth::HmacSha1_80::new(&auth_key),
            replay: replay::ReplayWindow::new(),
            roc: 0,
            last_seq: 0,
            initialized: false,
        });

        // Infer the rollover counter from the sequence gap, trying the
        // adjacent counters for reordered packets around a wrap boundary.
        let seq = u16::from_be_bytes([
            body.get(2).copied().unwrap_or(0),
            body.get(3).copied().unwrap_or(0),
        ]);
        let mut roc = receiver.roc;
        if receiver.initialized {
            if seq < receiver.last_seq && receiver.last_seq.saturating_sub(seq) > 0x8000 {
                roc = roc.wrapping_add(1);
            } else if seq > receiver.last_seq && seq.saturating_sub(receiver.last_seq) > 0x8000 {
                roc = roc.saturating_sub(1);
            }
        }
        let mut selected = None;
        for candidate in [roc, roc.wrapping_add(1), roc.saturating_sub(1)] {
            let candidate_index = (u64::from(candidate) << 16) | u64::from(seq);
            // Verify over two slices instead of copying the packet per ROC
            // candidate (a reordered packet used to copy it up to three times).
            if receiver
                .auth
                .verify_parts(&[body, &candidate.to_be_bytes()], &tag)
            {
                selected = Some((candidate, candidate_index));
                break;
            }
        }
        let Some((roc, index)) = selected else {
            return Err(Error::Media("SRTP authentication failed".into()));
        };

        // Check replay window.
        if !receiver.replay.check(index) {
            return Err(Error::Media("SRTP replay detected".into()));
        }
        if !receiver.initialized
            || index > ((u64::from(receiver.roc) << 16) | u64::from(receiver.last_seq))
        {
            receiver.roc = roc;
            receiver.last_seq = seq;
            receiver.initialized = true;
        }

        // Parse the encryption boundary (same as protect_rtp).
        let first_byte = body.first().copied().unwrap_or(0);
        let cc = (first_byte & 0x0F) as usize;
        let header_end = 12usize.saturating_add(cc.saturating_mul(4));
        if body.len() < header_end {
            return Err(Error::Media("truncated RTP CSRC list".into()));
        }

        let ext_end = if first_byte & 0x10 != 0 {
            if body.len() < header_end.saturating_add(4) {
                return Err(Error::Media("truncated RTP extension header".into()));
            }
            let ext_len = u16::from_be_bytes([
                body.get(header_end.saturating_add(2)).copied().unwrap_or(0),
                body.get(header_end.saturating_add(3)).copied().unwrap_or(0),
            ]) as usize;
            let end = header_end
                .checked_add(4)
                .and_then(|value| value.checked_add(ext_len.checked_mul(4)?))
                .ok_or_else(|| Error::Media("RTP extension length overflow".into()))?;
            if end > body.len() {
                return Err(Error::Media("truncated RTP extension data".into()));
            }
            end
        } else {
            header_end
        };

        let payload_end = if first_byte & 0x20 != 0 {
            if ext_end >= body.len() {
                return Err(Error::Media("invalid RTP padding".into()));
            }
            let pad_len = match body.last() {
                Some(last) => *last as usize,
                None => return Err(Error::Media("invalid RTP padding".into())),
            };
            if pad_len == 0 || pad_len > body.len().saturating_sub(ext_end) {
                return Err(Error::Media("invalid RTP padding".into()));
            }
            body.len().saturating_sub(pad_len)
        } else {
            body.len()
        };
        if payload_end < ext_end {
            return Err(Error::Media("invalid RTP extension/padding".into()));
        }

        // Decrypt the payload in place inside the output buffer; the header
        // and extension stay in clear text.
        let mut output = BytesMut::with_capacity(body.len());
        output.extend_from_slice(body.get(..ext_end).unwrap_or(&[]));

        let decrypted_start = output.len();
        output.extend_from_slice(body.get(ext_end..payload_end).unwrap_or(&[]));
        if decrypted_start < output.len()
            && let Some(plaintext) = output.get_mut(decrypted_start..)
        {
            receiver.cipher.apply(ssrc, index, plaintext);
        }

        if payload_end < body.len() {
            output.extend_from_slice(body.get(payload_end..).unwrap_or(&[]));
        }

        Ok(output.freeze())
    }

    /// Create an SRTCP context using the derived RTCP session keys.
    ///
    /// Not implemented: the RTCP session keys are not stored on this
    /// context. Use [`SrtcpContext::new`] directly with the derived keys.
    pub fn srtcp_context(&self) -> crate::Result<SrtcpContext> {
        Ok(SrtcpContext::new(
            &self.rtcp_cipher_key,
            &self.rtcp_auth_key,
            &self.rtcp_salt,
        ))
    }
}

/// Build SRTP and SRTCP contexts from an SDP `a=crypto:` attribute.
///
/// Supports the RFC 3711 default suite `AES_128_CM_HMAC_SHA1_80` with an
/// `inline:` master key (16-byte key + 14-byte salt, base64).
pub fn from_sdp_crypto(
    crypto: &rtflow_media::crypto::SdpCrypto,
) -> crate::Result<(SrtpContext, SrtcpContext)> {
    if !crypto
        .crypto_suite
        .eq_ignore_ascii_case("AES_128_CM_HMAC_SHA1_80")
    {
        return Err(rtflow_core::error::Error::Unsupported(format!(
            "unsupported SRTP suite {}",
            crypto.crypto_suite
        )));
    }
    let decoded = crypto.decode_key_material()?;
    if decoded.len() < 30 {
        return Err(rtflow_core::error::Error::Media(
            "SRTP master key is too short".into(),
        ));
    }
    let mut master_key = [0u8; 16];
    if let Some(source) = decoded.get(..16)
        && source.len() == master_key.len()
    {
        master_key.copy_from_slice(source);
    }
    let mut master_salt = [0u8; 14];
    if let Some(source) = decoded.get(16..30)
        && source.len() == master_salt.len()
    {
        master_salt.copy_from_slice(source);
    }
    let keys = key_derive::derive_session_keys(&master_key, &master_salt);
    Ok((
        SrtpContext::from_session_keys(&keys),
        SrtcpContext::new(&keys.rtcp_cipher_key, &keys.rtcp_auth_key, &keys.rtcp_salt),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdp_crypto_builds_contexts() {
        use base64::Engine as _;
        use rtflow_media::crypto::SdpCrypto;
        let crypto = SdpCrypto {
            tag: 1,
            crypto_suite: "AES_128_CM_HMAC_SHA1_80".into(),
            key_params: format!(
                "inline:{}",
                base64::engine::general_purpose::STANDARD.encode([3u8; 30])
            ),
            session_params: None,
        };
        let (mut srtp, _srtcp) = from_sdp_crypto(&crypto).unwrap();
        let raw = Bytes::from_static(&[
            0x80, 0x60, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x11, 0x22, 0x33, 0x44, 0xaa, 0xbb,
        ]);
        let protected = srtp.protect_rtp(&raw).unwrap();
        assert!(protected.len() > raw.len());
        let plain = srtp.unprotect_rtp(&protected).unwrap();
        assert_eq!(plain, raw);
    }

    #[test]
    fn protect_unprotect_roundtrip() {
        let master_key: [u8; 16] = [0xAB; 16];
        let master_salt: [u8; 14] = [0xCD; 14];
        let ssrc: u32 = 0x12345678;

        let mut sender = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &master_key,
            &master_salt,
        );
        let mut receiver = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &master_key,
            &master_salt,
        );

        // Build a minimal RTP packet: V=2, PT=96, seq=1, ts=1000, ssrc.
        let mut rtp = Vec::new();
        rtp.extend_from_slice(&[0x80, 0x60]); // V=2, PT=96
        rtp.extend_from_slice(&1u16.to_be_bytes()); // sequence number
        rtp.extend_from_slice(&1000u32.to_be_bytes()); // timestamp
        rtp.extend_from_slice(&ssrc.to_be_bytes()); // SSRC
        rtp.extend_from_slice(&[0x65, 0x00, 0x01, 0x02, 0x03, 0x04]); // payload

        let protected = sender.protect_rtp(&rtp).unwrap();
        // Protected = 18 (RTP) + 10 (tag) = 28 bytes.
        assert_eq!(protected.len(), 28);

        let unprotected = receiver.unprotect_rtp(&protected).unwrap();
        assert_eq!(&unprotected[..], &rtp[..]);
    }

    #[test]
    fn rejects_tampered_packet() {
        let master_key: [u8; 16] = [0xAB; 16];
        let master_salt: [u8; 14] = [0xCD; 14];
        let ssrc: u32 = 0x12345678;

        let mut sender = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &master_key,
            &master_salt,
        );
        let mut receiver = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &master_key,
            &master_salt,
        );

        let mut rtp = Vec::new();
        rtp.extend_from_slice(&[0x80, 0x60]);
        rtp.extend_from_slice(&1u16.to_be_bytes());
        rtp.extend_from_slice(&1000u32.to_be_bytes());
        rtp.extend_from_slice(&ssrc.to_be_bytes());
        rtp.extend_from_slice(&[0x65, 0x00, 0x01, 0x02]);

        let mut protected = sender.protect_rtp(&rtp).unwrap().to_vec();
        // Tamper with encrypted payload.
        protected[14] ^= 0xFF;

        assert!(receiver.unprotect_rtp(&protected).is_err());
    }

    #[test]
    fn rejects_short_packet() {
        let master_key: [u8; 16] = [0xAB; 16];
        let master_salt: [u8; 14] = [0xCD; 14];
        let mut ctx = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &master_key,
            &master_salt,
        );
        assert!(ctx.protect_rtp(&[0u8; 5]).is_err());
        assert!(ctx.unprotect_rtp(&[0u8; 5]).is_err());
    }
    #[test]
    fn srtp_roc_rollover_keeps_sender_and_receiver_in_sync() {
        let mut sender = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &[0x11; 16],
            &[0x22; 14],
        );
        let mut receiver = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &[0x11; 16],
            &[0x22; 14],
        );
        for sequence in 0..=65_536u32 {
            let seq = sequence as u16;
            let mut packet = vec![0x80, 96, 0, 0, 0, 0, 0, 0, 0x44, 0x33, 0x22, 0x11, 0xAB];
            packet[2..4].copy_from_slice(&seq.to_be_bytes());
            packet[4..8].copy_from_slice(&sequence.to_be_bytes());
            let protected = sender.protect_rtp(&packet).unwrap();
            let plain = receiver.unprotect_rtp(&protected).unwrap();
            assert_eq!(plain.last(), Some(&0xAB), "packet {sequence}");
        }
    }
    #[test]
    fn malformed_extension_and_padding_do_not_panic() {
        let mut context = SrtpContext::new(
            SrtpProfile::AES_128_CM_HMAC_SHA1_80,
            &[0x11; 16],
            &[0x22; 14],
        );
        // Extension header claims 0xffff words beyond the packet.
        let packet = vec![
            0x90, 96, 0, 1, 0, 0, 0, 0, 0x44, 0x33, 0x22, 0x11, 0, 0, 0xff, 0xff,
        ];
        assert!(context.protect_rtp(&packet).is_err());
        // Padding length larger than the packet.
        let packet = vec![0xa0, 96, 0, 1, 0, 0, 0, 0, 0x44, 0x33, 0x22, 0x11, 0x7f];
        assert!(context.protect_rtp(&packet).is_err());
    }
}

#[cfg(test)]
mod rtx_stream_tests {
    use super::*;

    fn rtp(ssrc: u32, sequence: u16, payload: &[u8]) -> Bytes {
        let mut packet = BytesMut::with_capacity(12usize.saturating_add(payload.len()));
        packet.extend_from_slice(&[0x80, 0x60]); // V=2, PT=96
        packet.extend_from_slice(&sequence.to_be_bytes());
        packet.extend_from_slice(&9_000u32.to_be_bytes());
        packet.extend_from_slice(&ssrc.to_be_bytes());
        packet.extend_from_slice(payload);
        packet.freeze()
    }

    #[test]
    fn one_context_protects_media_and_rtx_ssrc() {
        let key = [0x11; 16];
        let salt = [0x22; 14];
        let mut sender = SrtpContext::new(SrtpProfile::AES_128_CM_HMAC_SHA1_80, &key, &salt);
        let mut receiver = SrtpContext::new(SrtpProfile::AES_128_CM_HMAC_SHA1_80, &key, &salt);
        let media = rtp(0x1111_1111, 10, b"media");
        let rtx = rtp(0x2222_2222, 1, b"\x00\x0artx");
        let protected_media = sender.protect_rtp(&media).unwrap();
        let protected_rtx = sender.protect_rtp(&rtx).unwrap();
        assert_eq!(receiver.unprotect_rtp(&protected_media).unwrap(), media);
        assert_eq!(receiver.unprotect_rtp(&protected_rtx).unwrap(), rtx);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    fn rtp(ssrc: u32, sequence: u16, payload: &[u8]) -> Bytes {
        let mut packet = BytesMut::with_capacity(12usize.saturating_add(payload.len()));
        packet.extend_from_slice(&[0x80, 0x60]);
        packet.extend_from_slice(&sequence.to_be_bytes());
        packet.extend_from_slice(&9_000u32.to_be_bytes());
        packet.extend_from_slice(&ssrc.to_be_bytes());
        packet.extend_from_slice(payload);
        packet.freeze()
    }

    #[test]
    fn unauthenticated_ssrcs_do_not_allocate_receiver_state() {
        let key = [0x11; 16];
        let salt = [0x22; 14];
        let mut receiver = SrtpContext::new(SrtpProfile::AES_128_CM_HMAC_SHA1_80, &key, &salt);
        for ssrc in 0..64u32 {
            let mut forged = rtp(ssrc, 1, b"payload").to_vec();
            forged.extend_from_slice(&[0u8; 10]);
            assert!(receiver.unprotect_rtp(&forged).is_err());
        }
        assert!(
            receiver.receive.is_empty(),
            "forged SSRCs must not allocate state"
        );
    }

    #[test]
    fn receiver_ssrc_table_is_bounded() {
        let key = [0x11; 16];
        let salt = [0x22; 14];
        let mut receiver = SrtpContext::new(SrtpProfile::AES_128_CM_HMAC_SHA1_80, &key, &salt);
        for ssrc in 0..=MAX_SSRC_CONTEXTS as u32 {
            let mut sender = SrtpContext::new(SrtpProfile::AES_128_CM_HMAC_SHA1_80, &key, &salt);
            let protected = sender.protect_rtp(&rtp(ssrc, 1, b"x")).unwrap();
            let result = receiver.unprotect_rtp(&protected);
            if ssrc < MAX_SSRC_CONTEXTS as u32 {
                assert!(result.is_ok(), "SSRC {ssrc} should fit");
            } else {
                assert!(result.is_err(), "SSRC table must have an upper bound");
            }
        }
        assert_eq!(receiver.receive.len(), MAX_SSRC_CONTEXTS);
    }

    #[test]
    fn extension_is_authenticated_but_not_encrypted_per_rfc3711() {
        let key = [0x11; 16];
        let salt = [0x22; 14];
        let mut sender = SrtpContext::new(SrtpProfile::AES_128_CM_HMAC_SHA1_80, &key, &salt);
        let mut receiver = SrtpContext::new(SrtpProfile::AES_128_CM_HMAC_SHA1_80, &key, &salt);
        let mut packet = Vec::new();
        packet.extend_from_slice(&[0x90, 0x60]); // V=2, X=1
        packet.extend_from_slice(&1u16.to_be_bytes());
        packet.extend_from_slice(&1000u32.to_be_bytes());
        packet.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        packet.extend_from_slice(&[0xBE, 0xDE, 0x00, 0x01]); // one-word extension
        packet.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
        packet.extend_from_slice(b"secret payload");
        let protected = sender.protect_rtp(&packet).unwrap();
        assert_eq!(
            &protected[..20],
            &packet[..20],
            "extension must stay in clear text"
        );
        assert_ne!(
            &protected[20..34],
            &packet[20..34],
            "payload must be encrypted"
        );
        assert_eq!(
            receiver.unprotect_rtp(&protected).unwrap(),
            Bytes::from(packet)
        );
    }

    #[test]
    fn session_keys_debug_is_redacted() {
        let keys = key_derive::derive_session_keys(&[0x11; 16], &[0x22; 14]);
        let text = format!("{keys:?}");
        assert!(text.contains("redacted"));
        assert!(!text.contains("17, 17"), "{text}");
    }
}
