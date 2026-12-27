//! Read-only bitstream helpers for hardware-encoder integration (HiSilicon
//! HiMPP VENC, V4L2, etc.): Annex-B NAL splitting, NAL classification and
//! H.264/H.265 parameter-set extraction for SDP fmtp generation.
//!
//! All functions are pure and allocation-light; they never parse beyond
//! what is needed for RTP packaging and SDP signaling.

use bytes::{BufMut, Bytes, BytesMut};
use std::sync::Arc;

/// Annex-B start codes, in descending length order.
pub const START_CODES: [&[u8]; 2] = [&[0, 0, 0, 1], &[0, 0, 1]];

/// Split Annex-B data into NAL units (without start codes).
///
/// If `data` contains no start code at all, an empty iterator is returned —
/// callers typically then treat the whole buffer as a single NAL (raw
/// length-prefixed or single-NAL payloads).
pub fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i: usize = 0;
    while i.saturating_add(3) <= data.len() {
        let code = if data
            .get(i..)
            .is_some_and(|rest| rest.starts_with(&[0, 0, 0, 1]))
        {
            4
        } else if data
            .get(i..)
            .is_some_and(|rest| rest.starts_with(&[0, 0, 1]))
        {
            3
        } else {
            i = i.saturating_add(1);
            continue;
        };
        let start = i.saturating_add(code);
        let mut j = start;
        while j < data.len()
            && !data
                .get(j..)
                .is_some_and(|rest| rest.starts_with(&[0, 0, 1]))
        {
            j = j.saturating_add(1);
        }
        // A 4-byte code is also matched by the 3-byte probe above: the
        // probe lands on the third zero of 00 00 00 01, so back up one
        // byte when the code is actually four bytes long.
        if j >= 1
            && data
                .get(j.saturating_sub(1)..)
                .is_some_and(|rest| rest.starts_with(&[0, 0, 0, 1]))
        {
            j = j.saturating_sub(1);
        }
        if let Some(nal) = data.get(start..j) {
            nals.push(nal);
        }
        i = j;
    }
    nals
}

/// H.264 NAL unit type (5 bits of the first byte).
pub fn nal_type_h264(nal: &[u8]) -> Option<u8> {
    nal.first().map(|byte| byte & 0x1f)
}

/// H.265 NAL unit type (6 bits spanning the first two bytes).
pub fn nal_type_h265(nal: &[u8]) -> Option<u8> {
    if nal.len() < 2 {
        return None;
    }
    Some((nal.first().copied().unwrap_or(0) >> 1) & 0x3f)
}

/// Convert an Annex-B byte stream to AVCC (length-prefixed) NALs.
///
/// Trailing zero bytes of each NAL (Annex-B `trailing_zero_8bits`
/// alignment padding) are trimmed so the length prefix matches exactly
/// what decoders expect from FLV/MP4.
pub fn annexb_to_avcc(data: &[u8]) -> Bytes {
    let mut out = BytesMut::with_capacity(data.len());
    for nalu in annex_b_nals(data) {
        // Trim trailing zero bytes (Annex-B `trailing_zero_8bits` padding)
        // and skip NALs that collapse to nothing (e.g. a stream ending in
        // a bare start code).
        let end = nalu
            .iter()
            .rposition(|&b| b != 0)
            .map_or(0, |i| i.saturating_add(1));
        if end == 0 {
            continue;
        }
        out.put_u32(end as u32);
        out.put_slice(nalu.get(..end).unwrap_or(&[]));
    }
    out.freeze()
}

/// True when the Annex-B access unit contains an H.264 IDR slice
/// (NAL type 5) or an H.265 IDR_W_RADL/IDR_N_LP (types 19/20). Parameter
/// sets may precede the IDR slice, so every NAL is scanned.
pub fn is_idr(codec: super::Codec, data: &[u8]) -> bool {
    for nal in annex_b_nals(data) {
        let idr = match codec {
            super::Codec::H264 => nal_type_h264(nal) == Some(5),
            super::Codec::H265 => matches!(nal_type_h265(nal), Some(19 | 20)),
            _ => false,
        };
        if idr {
            return true;
        }
    }
    false
}

/// Whether a NAL unit is an H.264 IDR slice (type 5).
pub fn is_h264_idr(nal: &[u8]) -> bool {
    nal_type_h264(nal) == Some(5)
}

/// Whether a NAL unit is an H.265 random access point: IDR (19/20),
/// CRA (21) or BLA (16–18). These are the slices a decoder can start
/// decoding from without prior pictures.
pub fn is_h265_random_access(nal: &[u8]) -> bool {
    matches!(nal_type_h265(nal), Some(16..=21))
}

/// Whether the Annex-B access unit contains a random access point:
/// H.264 IDR (type 5) or H.265 IDR/CRA/BLA (types 16–21). Audio and VP8/VP9
/// frames are always independently decodable.
pub fn is_random_access_point(codec: super::Codec, data: &[u8]) -> bool {
    match codec {
        super::Codec::H264 => annex_b_nals(data).iter().any(|nal| is_h264_idr(nal)),
        super::Codec::H265 => annex_b_nals(data)
            .iter()
            .any(|nal| is_h265_random_access(nal)),
        _ => true,
    }
}

/// Parameter sets found in an Annex-B buffer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParameterSets {
    /// H.264 SPS / H.265 VPS (H.265 NAL 32).
    pub vps: Option<Bytes>,
    /// H.264/H.265 SPS (NAL 33).
    pub sps: Option<Bytes>,
    /// H.264/H.265 PPS (NAL 34).
    pub pps: Option<Bytes>,
}

impl ParameterSets {
    /// Whether any parameter set was found.
    pub fn is_empty(&self) -> bool {
        self.vps.is_none() && self.sps.is_none() && self.pps.is_none()
    }
}

/// Extract H.264 SPS/PPS from an Annex-B buffer (NAL types 7 and 8).
pub fn h264_parameter_sets(data: &[u8]) -> ParameterSets {
    let mut sets = ParameterSets::default();
    for nal in annex_b_nals(data) {
        match nal_type_h264(nal) {
            Some(7) if sets.sps.is_none() => sets.sps = Some(Bytes::copy_from_slice(nal)),
            Some(8) if sets.pps.is_none() => sets.pps = Some(Bytes::copy_from_slice(nal)),
            _ => {}
        }
        if sets.sps.is_some() && sets.pps.is_some() {
            break;
        }
    }
    sets
}

/// Extract H.265 VPS/SPS/PPS from an Annex-B buffer (NAL types 32/33/34).
pub fn h265_parameter_sets(data: &[u8]) -> ParameterSets {
    let mut sets = ParameterSets::default();
    for nal in annex_b_nals(data) {
        match nal_type_h265(nal) {
            Some(32) if sets.vps.is_none() => sets.vps = Some(Bytes::copy_from_slice(nal)),
            Some(33) if sets.sps.is_none() => sets.sps = Some(Bytes::copy_from_slice(nal)),
            Some(34) if sets.pps.is_none() => sets.pps = Some(Bytes::copy_from_slice(nal)),
            _ => {}
        }
        if sets.vps.is_some() && sets.sps.is_some() && sets.pps.is_some() {
            break;
        }
    }
    sets
}

/// Base64-encode a NAL body (no start code) for `sprop-parameter-sets`.
pub fn base64_nal(nal: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(nal)
}

/// H.264 `profile-level-id` (6 hex chars) from an SPS NAL: bytes 1..4 of
/// an NAL-header-carrying SPS (or 0..3 of a headerless SPS) are
/// profile_idc, constraint flags and level_idc.
pub fn h264_profile_level_id(sps: &[u8]) -> Option<String> {
    let offset = if sps.first().is_some_and(|byte| byte & 0x1f == 7) {
        1 // NAL header present
    } else {
        0 // headerless body
    };
    let profile = sps.get(offset)?;
    let constraint = sps.get(offset.saturating_add(1))?;
    let level = sps.get(offset.saturating_add(2))?;
    Some(format!("{profile:02x}{constraint:02x}{level:02x}"))
}

/// Build a full H.264 SDP fmtp value:
/// `profile-level-id=..;sprop-parameter-sets=..;packetization-mode=1`.
pub fn h264_fmtp(sps: &[u8], pps: &[u8]) -> String {
    let profile = h264_profile_level_id(sps).unwrap_or_else(|| "42001f".into());
    format!(
        "profile-level-id={profile};sprop-parameter-sets={},{};packetization-mode=1",
        base64_nal(sps),
        base64_nal(pps)
    )
}

/// Build a full H.265 SDP fmtp value from VPS/SPS/PPS
/// (`sprop-vps=..;sprop-sps=..;sprop-pps=..`).
pub fn h265_fmtp(vps: &[u8], sps: &[u8], pps: &[u8]) -> String {
    format!(
        "sprop-vps={};sprop-sps={};sprop-pps={}",
        base64_nal(vps),
        base64_nal(sps),
        base64_nal(pps)
    )
}

/// Build an AVCDecoderConfigurationRecord from SPS + PPS NALs.
///
/// `None` when the SPS is too short to carry profile/compatibility/level
/// (the first three bytes beyond the NAL header).
pub fn build_avc_config_record(sps: &[u8], pps: &[u8]) -> Option<Bytes> {
    if sps.len() < 4 || pps.is_empty() {
        return None;
    }
    let mut buf = BytesMut::with_capacity(sps.len().saturating_add(pps.len()).saturating_add(16));
    buf.put_u8(1); // configurationVersion
    buf.put_u8(sps.get(1).copied().unwrap_or(0)); // AVCProfileIndication
    buf.put_u8(sps.get(2).copied().unwrap_or(0)); // profile_compatibility
    buf.put_u8(sps.get(3).copied().unwrap_or(0)); // AVCLevelIndication
    buf.put_u8(0xff); // lengthSizeMinusOne = 3 (4-byte lengths)
    buf.put_u8(0xe1); // numOfSequenceParameterSets = 1
    buf.put_u16(sps.len() as u16);
    buf.put_slice(sps);
    buf.put_u8(1); // numOfPictureParameterSets = 1
    buf.put_u16(pps.len() as u16);
    buf.put_slice(pps);
    Some(buf.freeze())
}

/// Build a HEVCDecoderConfigurationRecord from VPS + SPS + PPS NALs.
///
/// `None` when any parameter set is too short (SPS must be > 14 bytes to
/// carry the profile/tier/level fields).
pub fn build_hevc_config_record(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Bytes> {
    if vps.len() < 2 || sps.len() <= 14 || pps.len() < 2 {
        return None;
    }
    let profile = sps.get(2..)?;
    let mut buf = BytesMut::with_capacity(128);
    buf.put_u8(1);
    buf.put_u8(profile.get(1).copied().unwrap_or(0));
    buf.put_slice(profile.get(2..6).unwrap_or(&[]));
    buf.put_slice(profile.get(6..12).unwrap_or(&[]));
    buf.put_u8(profile.get(12).copied().unwrap_or(0));
    buf.put_u16(0xf000);
    buf.put_u8(0xfc);
    buf.put_u8(0xfd);
    buf.put_u8(0xf8);
    buf.put_u8(0xf8);
    buf.put_u16(0);
    buf.put_u8(0x0f);
    buf.put_u8(3);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        buf.put_u8(0x80 | kind);
        buf.put_u16(1);
        buf.put_u16(nal.len() as u16);
        buf.put_slice(nal);
    }
    Some(buf.freeze())
}

/// AAC sampling-frequency table (AudioSpecificConfig 4-bit index),
/// index → Hz. Index 13–15 are reserved.
const AAC_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// Sample rate (Hz) for an AAC sampling-frequency index (0–12).
/// Unknown/reserved indexes → `None` (callers choose a fallback).
pub fn aac_sample_rate_for_index(index: u8) -> Option<u32> {
    AAC_SAMPLE_RATES.get(index as usize).copied()
}

/// AAC sampling-frequency index for a sample rate (Hz). Unknown rates
/// default to index 4 (44 100 Hz) — the FLV/TS convention.
pub fn aac_sample_rate_index(sample_rate: u32) -> u8 {
    AAC_SAMPLE_RATES
        .iter()
        .position(|rate| *rate == sample_rate)
        .unwrap_or(4) as u8
}

/// 2-byte AudioSpecificConfig (AAC-LC, MPEG-4 Audio Object Type 2) for
/// FLV/MP4/TS sequence headers: 5 bits objectType + 4 bits frequency
/// index + 4 bits channel configuration.
pub fn aac_audio_specific_config_bytes(sample_rate: u32, channels: u8) -> Bytes {
    let freq_index = aac_sample_rate_index(sample_rate);
    let channel_config = channels.min(7);
    let byte0 = (2u8 << 3) | ((freq_index >> 1) & 0x07);
    let byte1 = ((freq_index & 0x01) << 7) | ((channel_config & 0x0F) << 3);
    Bytes::from(vec![byte0, byte1])
}

/// AudioSpecificConfig for AAC-LC (MPEG-4 Audio Object Type 2) with the
/// given sample rate and channel count, hex-encoded for SDP `config=`.
pub fn aac_audio_specific_config(sample_rate: u32, channels: u8) -> Option<String> {
    let sampling_frequency_index = match sample_rate {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        _ => return None,
    };
    let channel_configuration = channels.clamp(1, 7);
    let mut asc = 0u16;
    asc |= 2 << 11; // audioObjectType = 2 (AAC-LC)
    asc |= sampling_frequency_index << 7;
    asc |= u16::from(channel_configuration) << 3;
    Some(format!("{asc:04x}"))
}

/// Build an AAC SDP fmtp value (RFC 3640) from an AudioSpecificConfig hex
/// string (see [`aac_audio_specific_config`]).
pub fn aac_fmtp(config: &str) -> String {
    format!(
        "profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config={config}"
    )
}

/// Runtime-extracted fmtp payload (already formatted) — used by the mount
/// auto-injection path.
pub type FmtpValue = Arc<str>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_splitting_handles_3_and_4_byte_codes() {
        let data: &[u8] = &[
            0, 0, 0, 1, 0x65, 1, 2, 0, 0, 1, 0x41, 3, 0, 0, 0, 1, 0x67, 4,
        ];
        let nals = annex_b_nals(data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0], &[0x65, 1, 2]);
        assert_eq!(nals[1], &[0x41, 3]);
        assert_eq!(nals[2], &[0x67, 4]);
    }

    #[test]
    fn empty_or_raw_data_yields_no_nals() {
        assert!(annex_b_nals(&[]).is_empty());
        assert!(annex_b_nals(&[0x65, 0x88, 0x84]).is_empty());
    }

    #[test]
    fn h264_sets_extraction_and_fmtp() {
        let idr = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f, 0x8c, 0x8d, 0x40, //
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, //
            0, 0, 0, 1, 0x65, 0x88, 0x84, //
        ];
        let sets = h264_parameter_sets(&idr);
        assert_eq!(
            sets.sps.as_deref(),
            Some(&[0x67, 0x42, 0x00, 0x1f, 0x8c, 0x8d, 0x40][..])
        );
        assert_eq!(sets.pps.as_deref(), Some(&[0x68, 0xce, 0x3c, 0x80][..]));
        let fmtp = h264_fmtp(sets.sps.as_deref().unwrap(), sets.pps.as_deref().unwrap());
        assert!(
            fmtp.starts_with("profile-level-id=42001f;sprop-parameter-sets="),
            "{fmtp}"
        );
        assert!(fmtp.ends_with(";packetization-mode=1"));
        assert!(is_idr(crate::Codec::H264, &idr));
    }

    #[test]
    fn h265_sets_extraction() {
        let idr = [
            0, 0, 0, 1, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00,
            0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x3c, 0x95, 0xc0, 0x90, 0xa1, //
            0, 0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00,
            0x03, 0x00, 0x00, 0x03, 0x00, 0x3c, 0xa0, //
            0, 0, 0, 1, 0x44, 0x01, 0xc1, 0x72, 0xb4, 0x62, 0x40, //
            0, 0, 0, 1, 0x26, 0x01, 0xaf, 0x0a, //
        ];
        let sets = h265_parameter_sets(&idr);
        assert!(sets.vps.is_some() && sets.sps.is_some() && sets.pps.is_some());
        assert!(is_idr(crate::Codec::H265, &idr));
        let fmtp = h265_fmtp(
            sets.vps.as_deref().unwrap(),
            sets.sps.as_deref().unwrap(),
            sets.pps.as_deref().unwrap(),
        );
        assert!(fmtp.starts_with("sprop-vps="), "{fmtp}");
    }

    #[test]
    fn aac_config_generation() {
        // audioObjectType=2 << 11 | SFI << 7 | channelConfig << 3
        assert_eq!(
            aac_audio_specific_config(48_000, 2).as_deref(),
            Some("1190")
        );
        assert_eq!(
            aac_audio_specific_config(44_100, 2).as_deref(),
            Some("1210")
        );
        assert_eq!(aac_audio_specific_config(8_000, 1).as_deref(), Some("1588"));
        assert_eq!(
            aac_audio_specific_config(11_025, 2).as_deref(),
            Some("1510")
        );
        assert!(aac_audio_specific_config(12_345, 2).is_none());
    }
}

/// Parsed AC-3 / E-AC-3 syncframe header (first frame info).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ac3FrameInfo {
    pub eac3: bool,
    pub frame_length: usize,
    pub sample_rate: u32,
    pub channels: u8,
    pub bitrate_bps: u32,
    pub samples_per_frame: u32,
    pub acmod: u8,
    pub lfe_on: bool,
    pub bsid: u8,
    pub bsmod: u8,
    pub fscod: u8,
    pub frmsize_code: u8,
}

pub fn ac3_channel_count(acmod: u8, lfe_on: bool) -> u8 {
    // ETSI TS 102 366 Table 4.3 full-bandwidth channel count per acmod
    // (0=1+1 dual mono, 1=1/0, 2=2/0, 3=3/0, 4=2/1, 5=3/1, 6=2/2, 7=3/2),
    // plus one for the LFE channel when present.
    let base: u8 = match acmod {
        0 => 2,
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 3,
        5 => 4,
        6 => 4,
        _ => 5,
    };
    base.saturating_add(u8::from(lfe_on)).min(8)
}

/// Bit reader over the first 16 bytes of a syncframe (MSB-first fields).
struct SyncBits(u128);

impl SyncBits {
    fn new(data: &[u8]) -> Self {
        let mut buf = [0u8; 16];
        let take = data.len().min(16);
        if let Some(dst) = buf.get_mut(..take)
            && let Some(src) = data.get(..take)
        {
            dst.copy_from_slice(src);
        }
        Self(u128::from_be_bytes(buf))
    }
    fn field(&self, offset: u32, width: u32) -> u32 {
        let shift = 128u32.saturating_sub(offset.saturating_add(width));
        ((self.0 >> shift) & ((1u128 << width).saturating_sub(1))) as u32
    }
}

/// Parse an AC-3 or E-AC-3 syncframe header. The caller states which
/// codec the frame carries (from the track or container), because the
/// two formats overlay different fields on bits 16..32 (AC-3 crc1 vs
/// E-AC-3 strmtyp/substreamid/frmsize) and cannot be told apart
/// reliably from the frame alone. Only independent E-AC-3 substreams
/// (strmtyp == 0) parse; dependent or converted frames return None.
pub fn ac3_frame_info(data: &[u8], eac3: bool) -> Option<Ac3FrameInfo> {
    if data.len() < 8 || data.first() != Some(&0x0b) || data.get(1) != Some(&0x77) {
        return None;
    }
    let bits = SyncBits::new(data);
    if eac3 {
        // ETSI Annex E bsi(): strmtyp(2) substreamid(3) frmsize(11)
        // fscod(2) numblkscod(2) acmod(3) lfeon(1) bsid(5).
        if bits.field(16, 2) != 0 {
            return None;
        }
        let frmsize = bits.field(21, 11);
        let frame_length = usize::try_from((frmsize.saturating_add(1)).saturating_mul(2)).ok()?;
        let fscod = bits.field(32, 2) as u8;
        let sample_rate = match fscod {
            0 => 48_000,
            1 => 44_100,
            2 => 32_000,
            _ => return None,
        };
        let blocks: u32 = match bits.field(34, 2) {
            0 => 1,
            1 => 2,
            2 => 3,
            _ => 6,
        };
        let samples_per_frame = blocks.saturating_mul(256);
        let acmod = bits.field(36, 3) as u8;
        let lfe_on = bits.field(39, 1) != 0;
        let bitrate_bps = u64::from(frame_length as u32)
            .saturating_mul(8)
            .saturating_mul(u64::from(sample_rate))
            .checked_div(u64::from(samples_per_frame))
            .and_then(|value| u32::try_from(value).ok())?;
        Some(Ac3FrameInfo {
            eac3: true,
            frame_length,
            sample_rate,
            channels: ac3_channel_count(acmod, lfe_on),
            bitrate_bps,
            samples_per_frame,
            acmod,
            lfe_on,
            bsid: bits.field(40, 5) as u8,
            // E-AC-3 bsmod only appears inside the informational-
            // metadata block deep in bsi(); when absent it defaults
            // to 0 (ETSI F.6.2.8), which dec3 synthesis writes.
            bsmod: 0,
            fscod,
            frmsize_code: 0,
        })
    } else {
        // AC-3 syncinfo + BSI: crc(16) sr_code(2) frmsize_code(6), then
        // bsid(5) bsmod(3) acmod(3), the conditional cmixlev,
        // surmixlev and dsurmod fields (2 bits each), then lfeon. The
        // bitrate comes from frmsize_code (the BSI carries no
        // bit_rate_code; verified against ffmpeg-generated streams).
        let sr_code = bits.field(32, 2);
        let frmsize_code = bits.field(34, 6);
        let sample_rate = match sr_code {
            0 => 48_000,
            1 => 44_100,
            2 => 32_000,
            _ => return None,
        };
        let bitrates_kbps: [u64; 19] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
        ];
        let bitrate_index = (frmsize_code >> 1) as usize;
        let bitrate_kbps = *bitrates_kbps.get(bitrate_index)?;
        let mut words = bitrate_kbps
            .saturating_mul(96_000)
            .checked_div(u64::from(sample_rate))
            .unwrap_or(0);
        if sample_rate == 44_100 && frmsize_code % 2 == 1 {
            words = words.saturating_add(1);
        }
        let acmod = bits.field(48, 3) as u8;
        let mut lfe_pos = 51u32;
        if (acmod & 0x01) != 0 && acmod != 1 {
            lfe_pos = lfe_pos.saturating_add(2);
        }
        if (acmod & 0x04) != 0 {
            lfe_pos = lfe_pos.saturating_add(2);
        }
        if acmod == 2 {
            lfe_pos = lfe_pos.saturating_add(2);
        }
        let lfe_on = bits.field(lfe_pos, 1) != 0;
        Some(Ac3FrameInfo {
            eac3: false,
            frame_length: usize::try_from(words.saturating_mul(2)).ok()?,
            sample_rate,
            channels: ac3_channel_count(acmod, lfe_on),
            bitrate_bps: (bitrate_kbps.saturating_mul(1000)) as u32,
            samples_per_frame: 1536,
            acmod,
            lfe_on,
            bsid: bits.field(40, 5) as u8,
            bsmod: bits.field(45, 3) as u8,
            fscod: sr_code as u8,
            frmsize_code: frmsize_code as u8,
        })
    }
}

/// Synthesize the 3-byte `dac3` AC3SpecificBox payload from a syncframe:
/// fscod(2) bsid(5) bsmod(3) acmod(3) lfeon(1) bit_rate_code(5) reserved(5),
/// where bit_rate_code is frmsize_code >> 1 (ETSI F.4).
pub fn ac3_dac3_from_frame(data: &[u8]) -> Option<Vec<u8>> {
    let info = ac3_frame_info(data, false)?;
    let bit_rate_code = u32::from(info.frmsize_code >> 1);
    Some(vec![
        ((u32::from(info.fscod) << 6)
            | (u32::from(info.bsid) << 1)
            | (u32::from(info.bsmod >> 2) & 1)) as u8,
        (((u32::from(info.bsmod) & 0x03) << 6)
            | (u32::from(info.acmod) << 3)
            | (u32::from(info.lfe_on) << 2)
            | ((bit_rate_code >> 3) & 0x03)) as u8,
        ((bit_rate_code & 0x07) << 5) as u8,
    ])
}

/// Synthesize an `dec3` EnhancedAC3SpecificBox payload (single
/// independent substream, no dependent substreams) from an E-AC-3
/// syncframe, per ETSI F.6: data_rate(13) num_ind_sub(3), then
/// fscod(2) bsid(5) reserved(1) asvc(1) bsmod(3) acmod(3) lfeon(1)
/// reserved(3) num_dep_sub(4) reserved(1).
pub fn eac3_dec3_from_frame(data: &[u8]) -> Option<Vec<u8>> {
    let info = ac3_frame_info(data, true)?;
    let data_rate_kbps = (info.bitrate_bps / 1000) & 0x1fff;
    let word0 = (data_rate_kbps << 3) as u16;
    let substream: u32 = (u32::from(info.fscod) << 22)
        | (u32::from(info.bsid) << 17)
        | (u32::from(info.bsmod) << 12)
        | (u32::from(info.acmod) << 9)
        | (u32::from(info.lfe_on) << 8);
    Some(vec![
        (word0 >> 8) as u8,
        word0 as u8,
        (substream >> 16) as u8,
        (substream >> 8) as u8,
        substream as u8,
    ])
}

#[cfg(test)]
mod ac3_tests {
    use super::*;

    #[test]
    fn parses_ac3_syncframe() {
        // ffmpeg-generated AC-3 frame head: 96 kbps, 48 kHz, dual mono (acmod=1).
        let frame: [u8; 16] = [
            0x0b, 0x77, 0x48, 0x0d, 0x0c, 0x40, 0x2f, 0x84, 0x2b, 0xc1, 0xc7, 0x7a, 0xaf, 0x5e,
            0x1b, 0xe7,
        ];
        let info = ac3_frame_info(&frame, false).expect("syncframe");
        assert!(!info.eac3);
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.bitrate_bps, 96_000);
        assert_eq!(info.frame_length, 384);
        assert_eq!(info.bsid, 8);
        assert_eq!(info.acmod, 1);
        assert_eq!(
            ac3_dac3_from_frame(&frame).expect("dac3"),
            vec![0x10, 0x08, 0xc0]
        );
    }

    #[test]
    fn parses_ac3_51_syncframe_with_lfe() {
        // ffmpeg-generated AC-3 5.1 frame head (448 kbps, 48 kHz): the
        // lfeon bit sits behind cmixlev and surmixlev at bit 55.
        let frame: [u8; 16] = [
            0x0b, 0x77, 0xb5, 0x0b, 0x1e, 0x40, 0xeb, 0xf8, 0x40, 0x3e, 0xff, 0x99, 0xff, 0x08,
            0x41, 0xfc,
        ];
        let info = ac3_frame_info(&frame, false).expect("syncframe");
        assert!(!info.eac3);
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.bitrate_bps, 448_000);
        assert_eq!(info.frame_length, 1792);
        assert_eq!(info.acmod, 7);
        assert!(info.lfe_on);
        assert_eq!(info.channels, 6);
        assert_eq!(
            ac3_dac3_from_frame(&frame).expect("dac3"),
            vec![0x10, 0x3d, 0xe0]
        );
    }

    #[test]
    fn parses_eac3_mono_syncframe() {
        // ffmpeg-generated E-AC-3 mono frame head (96 kbps, 48 kHz,
        // acmod=1); dec3 must byte-match the ffmpeg-written box.
        let frame: [u8; 16] = [
            0x0b, 0x77, 0x00, 0xbf, 0x32, 0x87, 0xc0, 0x00, 0x21, 0x06, 0x40, 0x60, 0xe3, 0xbd,
            0x57, 0xaf,
        ];
        let info = ac3_frame_info(&frame, true).expect("syncframe");
        assert!(info.eac3);
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.bitrate_bps, 96_000);
        assert_eq!(info.frame_length, 384);
        assert_eq!(info.channels, 1);
        assert_eq!(info.samples_per_frame, 1536);
        assert_eq!(
            eac3_dec3_from_frame(&frame).expect("dec3"),
            vec![0x03, 0x00, 0x20, 0x02, 0x00]
        );
    }

    #[test]
    fn parses_eac3_51_syncframe() {
        // ffmpeg-generated E-AC-3 5.1 frame head (448 kbps, 48 kHz).
        let frame: [u8; 16] = [
            0x0b, 0x77, 0x03, 0x7f, 0x3f, 0x87, 0xc0, 0x00, 0x20, 0xf8, 0x20, 0x00, 0x02, 0x00,
            0x40, 0x00,
        ];
        let info = ac3_frame_info(&frame, true).expect("syncframe");
        assert!(info.eac3);
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.frame_length, 1792);
        assert_eq!(info.channels, 6);
        assert_eq!(
            eac3_dec3_from_frame(&frame).expect("dec3"),
            vec![0x0e, 0x00, 0x20, 0x0f, 0x00]
        );
    }
}
