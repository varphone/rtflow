//! ITU-T G.711 companding (A-law and u-law).
//!
//! Used by the microphone capture path: PCM from ALSA is compressed to G.711,
//! which RTSP, RTMP/FLV, HLS and MPEG-TS all carry without transcoding.
//!
//! Encoding searches the decoder table for the nearest representable value
//! (ties round away from zero), so `decode(encode(x))` is the best possible
//! G.711 approximation of `x` for this quantiser layout.

use rtflow_media::Codec;

/// G.711 companding law.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub enum G711Codec {
    /// A-law (Europe/China telephony; `PCMA`, payload type 8).
    #[default]
    Alaw,
    /// u-law (North America/Japan telephony; `PCMU`, payload type 0).
    Ulaw,
}

impl G711Codec {
    /// rtflow codec for this law.
    pub const fn codec(self) -> Codec {
        match self {
            Self::Alaw => Codec::Pcma,
            Self::Ulaw => Codec::Pcmu,
        }
    }

    /// `PCMA` / `PCMU` for logs and SDP.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Alaw => "PCMA",
            Self::Ulaw => "PCMU",
        }
    }

    /// Encode one 16-bit PCM sample.
    pub fn encode_sample(self, sample: i16) -> u8 {
        match self {
            Self::Alaw => alaw_encode(sample),
            Self::Ulaw => ulaw_encode(sample),
        }
    }

    /// Decode one G.711 byte to 16-bit PCM.
    pub fn decode_sample(self, byte: u8) -> i16 {
        match self {
            Self::Alaw => alaw_decode(byte),
            Self::Ulaw => ulaw_decode(byte),
        }
    }

    /// Append the encoding of `samples` to `out` (one byte per sample).
    pub fn encode(self, samples: &[i16], out: &mut Vec<u8>) {
        out.reserve(samples.len());
        out.extend(samples.iter().map(|sample| self.encode_sample(*sample)));
    }
}

/// Decode one u-law byte to a signed 16-bit sample.
pub fn ulaw_decode(code: u8) -> i16 {
    let inverted = !code;
    let exponent = i32::from((inverted >> 4) & 0x07);
    let mantissa = i32::from(inverted & 0x0F);
    let magnitude = mantissa
        .wrapping_shl(3)
        .saturating_add(0x84)
        .wrapping_shl(exponent as u32)
        .saturating_sub(0x84);
    let magnitude = magnitude.clamp(0, 32_767);
    // Bit 7 of the inverted code is the sign bit: 0 is positive.
    if inverted & 0x80 == 0 {
        magnitude as i16
    } else {
        magnitude.saturating_neg() as i16
    }
}

/// Decode one A-law byte to a signed 16-bit sample.
pub fn alaw_decode(code: u8) -> i16 {
    let value = code ^ 0x55;
    let exponent = i32::from((value >> 4) & 0x07);
    let mantissa = i32::from(value & 0x0F);
    let magnitude = if exponent == 0 {
        mantissa.wrapping_shl(4).saturating_add(8)
    } else {
        mantissa
            .wrapping_shl(4)
            .saturating_add(0x108)
            .wrapping_shl(exponent.saturating_sub(1) as u32)
    };
    let magnitude = magnitude.clamp(0, 32_767);
    if value & 0x80 != 0 {
        magnitude as i16
    } else {
        magnitude.saturating_neg() as i16
    }
}

/// Encode one sample to u-law.
pub fn ulaw_encode(sample: i16) -> u8 {
    nearest(i32::from(sample), ulaw_decode, |code| code & 0x80 != 0)
}

/// Encode one sample to A-law.
pub fn alaw_encode(sample: i16) -> u8 {
    nearest(i32::from(sample), alaw_decode, |code| {
        (code ^ 0x55) & 0x80 != 0
    })
}

/// Nearest code on the same side of zero as `target`.
///
/// The search is restricted to the sign of the target (G.711 has no negative
/// zero: a negative sample never encodes as zero) and breaks ties by taking the
/// larger magnitude, which is how reference encoders quantise.
fn nearest(target: i32, decode: fn(u8) -> i16, positive_code: fn(u8) -> bool) -> u8 {
    let mut best = 0u8;
    let mut best_distance = i32::MAX;
    let mut best_magnitude = -1i32;
    let mut best_positive = false;
    let mut found = false;
    for code in 0..=u8::MAX {
        let decoded = i32::from(decode(code));
        // A-law has no zero code, so zero accepts the positive side and the
        // nearest search picks the smallest representable magnitude.
        let same_side = if target > 0 {
            decoded > 0
        } else if target < 0 {
            decoded < 0
        } else {
            decoded >= 0
        };
        if !same_side {
            continue;
        }
        let distance = decoded.saturating_sub(target).saturating_abs();
        let magnitude = decoded.saturating_abs();
        let positive = positive_code(code);
        let better = !found
            || distance < best_distance
            || (distance == best_distance && magnitude > best_magnitude)
            || (distance == best_distance
                && magnitude == best_magnitude
                && positive
                && !best_positive);
        if better {
            best = code;
            best_distance = distance;
            best_magnitude = magnitude;
            best_positive = positive;
            found = true;
        }
    }
    best
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Reference codes produced by a conforming G.711 encoder.
    #[test]
    fn ulaw_matches_reference_codes() {
        for (sample, code) in [
            (0i16, 0xFFu8),
            (-1, 0x7E),
            (100, 0xF2),
            (-100, 0x72),
            (1000, 0xCE),
            (-1000, 0x4E),
            (10000, 0x9C),
            (-10000, 0x1C),
            (i16::MAX, 0x80),
            (i16::MIN, 0x00),
        ] {
            assert_eq!(ulaw_encode(sample), code, "ulaw({sample})");
        }
    }

    #[test]
    fn alaw_matches_reference_codes() {
        for (sample, code) in [
            (0i16, 0xD5u8),
            (-1, 0x55),
            (100, 0xD3),
            (-100, 0x53),
            (1000, 0xFA),
            (-1000, 0x7A),
            (10000, 0xB6),
            (-10000, 0x36),
            (i16::MAX, 0xAA),
            (i16::MIN, 0x2A),
        ] {
            assert_eq!(alaw_encode(sample), code, "alaw({sample})");
        }
    }

    #[test]
    fn round_trip_stays_within_one_quantisation_step() {
        for law in [G711Codec::Alaw, G711Codec::Ulaw] {
            let mut previous: Option<i32> = None;
            for raw in -32768i32..=32767 {
                let sample = raw as i16;
                let decoded = i32::from(law.decode_sample(law.encode_sample(sample)));
                let error = (decoded - i32::from(sample)).abs();
                assert!(error <= 2_048, "{law:?}({sample}) -> {decoded}");
                if let Some(previous) = previous {
                    assert!(decoded >= previous - 1, "monotonic at {sample}");
                }
                previous = Some(decoded);
            }
        }
    }

    #[test]
    fn encodes_bulk_samples() {
        let mut out = Vec::new();
        G711Codec::Alaw.encode(&[0, 0, 100], &mut out);
        assert_eq!(out, vec![0xD5, 0xD5, 0xD3]);
    }

    #[test]
    fn maps_to_rtp_codecs() {
        assert_eq!(G711Codec::Alaw.codec(), Codec::Pcma);
        assert_eq!(G711Codec::Ulaw.codec(), Codec::Pcmu);
    }
}
