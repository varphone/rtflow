use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::{BufMut, Bytes, BytesMut};
use rtflow_media::Codec;
use std::time::Duration;

pub(super) fn duration_to_ticks(duration: Duration, timescale: u32) -> u64 {
    // Round to nearest tick instead of truncating: repeated truncation of
    // µs-resolution durations drifts the fMP4 timeline (tfdt) relative to
    // the RTP timeline over long streams.
    rtflow_media::clock::duration_to_ticks_rounded(duration, timescale)
}

pub(super) fn composition_offset_ticks(pts: Duration, dts: Duration, timescale: u32) -> i32 {
    let ticks = if pts >= dts {
        duration_to_ticks(pts.saturating_sub(dts), timescale) as i64
    } else {
        (duration_to_ticks(dts.saturating_sub(pts), timescale) as i64).saturating_neg()
    };
    ticks.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}
/// True when the whole buffer is a chain of 4-byte big-endian length-prefixed
/// NAL units (AVCC/HVCC), with at least one NAL. Checking the entire chain
/// avoids misreading a multi-NAL AVCC buffer whose first length happens to
/// contain an Annex-B start-code byte pattern (e.g. length 256 = 00 00 01 00).
fn is_length_prefixed_nals(data: &[u8]) -> bool {
    let mut offset = 0usize;
    let mut count = 0usize;
    while offset < data.len() {
        if data.len().saturating_sub(offset) < 4 {
            return false;
        }
        let length = u32::from_be_bytes([
            data.get(offset).copied().unwrap_or(0),
            data.get(offset.saturating_add(1)).copied().unwrap_or(0),
            data.get(offset.saturating_add(2)).copied().unwrap_or(0),
            data.get(offset.saturating_add(3)).copied().unwrap_or(0),
        ]) as usize;
        if length == 0 || length > data.len().saturating_sub(offset).saturating_sub(4) {
            return false;
        }
        offset = offset.saturating_add(4).saturating_add(length);
        count = count.saturating_add(1);
    }
    count > 0
}

pub(super) fn annex_b_to_length_prefixed(codec: Codec, data: &Bytes) -> Bytes {
    // Fast path: already length-prefixed (RTMP ingest delivers AVCC/HVCC, and
    // captured/file sources can hand us the same wire form). Reference-count
    // clone only; no full-frame scan or rebuild. Validate the whole chain so
    // multi-NAL AVCC is not mistaken for Annex-B when a length prefix contains
    // 00 00 01 bytes.
    if is_length_prefixed_nals(data) {
        return data.clone();
    }
    let nals = rtflow_media::bitstream::annex_b_nals(data);
    if nals.is_empty() {
        return data.clone();
    }
    let mut output = BytesMut::with_capacity(data.len());
    for nal in nals {
        if nal.is_empty() {
            // Consecutive Annex-B start codes from a publisher can yield an
            // empty NAL. Writing a zero length prefix makes every decoder
            // reject the following samples ("Invalid NAL unit size 0").
            continue;
        }
        let parameter_set = match codec {
            Codec::H264 => nal.first().is_some_and(|byte| matches!(byte & 0x1f, 7 | 8)),
            Codec::H265 => nal
                .first()
                .is_some_and(|byte| matches!((byte >> 1) & 0x3f, 32..=34)),
            _ => false,
        };
        if parameter_set {
            continue;
        }
        output.put_u32(nal.len() as u32);
        output.put_slice(nal);
    }
    output.freeze()
}
pub(super) fn codec_config_from_annex_b(codec: Codec, data: &Bytes) -> Option<Bytes> {
    let nals = rtflow_media::bitstream::annex_b_nals(data);
    match codec {
        Codec::H264 => {
            let sps = nals
                .iter()
                .find(|nal| nal.first().is_some_and(|byte| byte & 0x1f == 7))?;
            let pps = nals
                .iter()
                .find(|nal| nal.first().is_some_and(|byte| byte & 0x1f == 8))?;
            build_avcc(sps, pps)
        }
        Codec::H265 => {
            let find = |kind| {
                nals.iter()
                    .find(|nal| nal.first().is_some_and(|byte| (byte >> 1) & 0x3f == kind))
            };
            build_hvcc(find(32)?, find(33)?, find(34)?)
        }
        Codec::AV1 => build_av1_config(data),
        Codec::AC3 => rtflow_media::bitstream::ac3_dac3_from_frame(data).map(Bytes::from),
        Codec::EAC3 => rtflow_media::bitstream::eac3_dec3_from_frame(data).map(Bytes::from),
        Codec::VP9 => build_vp9_config(data),
        _ => None,
    }
}
/// Minimal AV1 sequence-header parser producing the descriptive bytes of
/// an AV1CodecConfigurationRecord (profile/level/tier/bit-depth/monochrome/
/// chroma subsampling). Only the fields up to `color_config()` are read;
/// the actual sequence header OBU travels along as `configOBUs`, so
/// decoders stay authoritative even if a descriptive field is off.
struct Av1BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Av1BitReader<'a> {
    fn f(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = *self.data.get(self.pos.checked_div(8).unwrap_or(0))?;
            let bit = (byte
                .wrapping_shr(7u32.saturating_sub(self.pos.checked_rem(8).unwrap_or(0) as u32)))
                & 1;
            value = value.wrapping_shl(1) | u32::from(bit);
            self.pos = self.pos.wrapping_add(1);
        }
        Some(value)
    }

    fn uvw(&mut self) -> Option<u32> {
        let mut leading_zeros = 0u32;
        loop {
            if self.f(1)? == 1 {
                break;
            }
            leading_zeros = leading_zeros.saturating_add(1);
            if leading_zeros > 30 {
                return None;
            }
        }
        let suffix = self.f(leading_zeros)?;
        Some(
            (1u32.wrapping_shl(leading_zeros))
                .saturating_sub(1)
                .saturating_add(suffix),
        )
    }
}

struct Av1SeqHeaderInfo {
    profile: u32,
    level: u32,
    tier: u32,
    high_bitdepth: u32,
    twelve_bit: u32,
    monochrome: u32,
    subsampling_x: u32,
    subsampling_y: u32,
    sample_position: u32,
    max_frame_width: u32,
    max_frame_height: u32,
}

fn parse_av1_sequence_header(payload: &[u8]) -> Option<Av1SeqHeaderInfo> {
    let mut r = Av1BitReader {
        data: payload,
        pos: 0,
    };
    let profile = r.f(3)?;
    let _still_picture = r.f(1)?;
    let reduced = r.f(1)? == 1;
    let mut decoder_model_present = false;
    let mut initial_delay_present = false;
    if !reduced {
        let timing_present = r.f(1)? == 1;
        if timing_present {
            let _num_units_in_display_tick = r.f(32)?;
            let _time_scale = r.f(32)?;
            let equal_picture_count = r.f(1)? == 1;
            if equal_picture_count {
                let _num_ticks_per_picture_minus_1 = r.uvw()?;
            }
            decoder_model_present = r.f(1)? == 1;
            if decoder_model_present {
                let _buffer_delay_length_minus_1 = r.f(5)?;
                let _num_units_in_decoding_tick = r.f(32)?;
                let _buffer_removal_time_length_minus_1 = r.f(5)?;
                let _frame_presentation_time_length_minus_1 = r.f(5)?;
            }
        }
        initial_delay_present = r.f(1)? == 1;
    }
    let op_count = r.f(5)?.saturating_add(1);
    let mut info = Av1SeqHeaderInfo {
        profile,
        level: 0,
        tier: 0,
        high_bitdepth: 0,
        twelve_bit: 0,
        monochrome: 0,
        subsampling_x: 1,
        subsampling_y: 1,
        sample_position: 0,
        max_frame_width: 0,
        max_frame_height: 0,
    };
    for index in 0..op_count {
        let _operating_point_idc = r.f(12)?;
        let level = r.f(5)?;
        let tier = if level > 7 { r.f(1)? } else { 0 };
        if index == 0 {
            info.level = level;
            info.tier = tier;
        }
        if decoder_model_present {
            let _decoder_model_present_for_op = r.f(1)?;
        }
        if initial_delay_present {
            let delay_present_for_op = r.f(1)? == 1;
            if delay_present_for_op {
                let _initial_display_delay_minus_one = r.f(4)?;
            }
        }
    }
    let (width_bits_minus_1, height_bits_minus_1) =
        if reduced { (0, 0) } else { (r.f(4)?, r.f(4)?) };
    info.max_frame_width = r.f(width_bits_minus_1.saturating_add(1))?.saturating_add(1);
    info.max_frame_height = r
        .f(height_bits_minus_1.saturating_add(1))?
        .saturating_add(1);
    let frame_id_present = if reduced { false } else { r.f(1)? == 1 };
    if frame_id_present {
        let _delta_frame_id_length_minus_2 = r.f(4)?;
        let _additional_frame_id_length_minus_1 = r.f(3)?;
    }
    let _use_128x128_superblock = r.f(1)?;
    let _enable_filter_intra = r.f(1)?;
    let _enable_intra_edge_filter = r.f(1)?;
    if !reduced {
        let _enable_interintra_comp = r.f(1)?;
        let _enable_masked_comp = r.f(1)?;
        let _enable_warped_motion = r.f(1)?;
        let _enable_dual_filter = r.f(1)?;
        let enable_order_hint = r.f(1)? == 1;
        if enable_order_hint {
            let _enable_jnt_comp = r.f(1)?;
            let _enable_ref_frame_mvs = r.f(1)?;
        }
        let choose_screen = r.f(1)? == 1;
        let force_screen = if choose_screen { 2 } else { r.f(1)? };
        if force_screen > 0 {
            let choose_integer_mv = r.f(1)? == 1;
            if !choose_integer_mv {
                let _force_integer_mv = r.f(1)?;
            }
        }
        if enable_order_hint {
            let _order_hint_bits_minus_1 = r.f(3)?;
        }
    }
    let _enable_superres = r.f(1)?;
    let _enable_cdef = r.f(1)?;
    let _enable_restoration = r.f(1)?;
    // color_config()
    info.high_bitdepth = r.f(1)?;
    if profile == 2 && info.high_bitdepth == 1 {
        info.twelve_bit = r.f(1)?;
    }
    if profile <= 2 {
        info.monochrome = r.f(1)?;
    }
    let color_description_present = r.f(1)? == 1;
    let (primaries, transfer, matrix) = if color_description_present {
        (r.f(8)?, r.f(8)?, r.f(8)?)
    } else {
        (2, 2, 2)
    };
    if info.monochrome == 1 {
        info.subsampling_x = 1;
        info.subsampling_y = 1;
        info.sample_position = 0;
    } else if (color_description_present && primaries == 1 && transfer == 13 && matrix == 0)
        || profile == 1
    {
        info.subsampling_x = 0;
        info.subsampling_y = 0;
        info.sample_position = 0;
    } else if profile == 2 && info.high_bitdepth == 1 && info.twelve_bit == 1 {
        info.subsampling_x = r.f(1)?;
        info.subsampling_y = r.f(1)?;
        if info.subsampling_x == 1 && info.subsampling_y == 1 {
            info.sample_position = r.f(2)?;
        }
    } else {
        info.subsampling_x = 1;
        info.subsampling_y = 1;
        info.sample_position = r.f(2)?;
    }
    Some(info)
}

/// Find the sequence-header OBU in a low-overhead OBU stream and build an
/// AV1CodecConfigurationRecord around it (configOBUs carries the OBU).
fn build_av1_config(data: &[u8]) -> Option<Bytes> {
    let mut offset = 0usize;
    while offset < data.len() {
        let start = offset;
        let header = *data.get(offset)?;
        offset = offset.saturating_add(1);
        let obu_type = (header >> 3) & 0x0f;
        if header & 0x04 != 0 {
            offset = offset.saturating_add(1); // extension byte
        }
        let (payload_len, payload_start) = if header & 0x02 != 0 {
            let mut size: u64 = 0;
            let mut shift = 0u32;
            loop {
                let byte = *data.get(offset)?;
                offset = offset.saturating_add(1);
                size |= u64::from(byte & 0x7f).wrapping_shl(shift);
                shift = shift.saturating_add(7);
                if byte & 0x80 == 0 || shift > 56 {
                    break;
                }
            }
            (usize::try_from(size).ok()?, offset)
        } else {
            (data.len().saturating_sub(offset), offset)
        };
        let payload = data.get(payload_start..payload_start.saturating_add(payload_len))?;
        if obu_type == 1 {
            let info = parse_av1_sequence_header(payload)?;
            let mut out = BytesMut::with_capacity(
                4usize.saturating_add(
                    payload_start
                        .saturating_add(payload_len)
                        .saturating_sub(start),
                ),
            );
            out.put_u8(0x81);
            out.put_u8((((info.profile & 0x07) << 5) | (info.level & 0x1f)) as u8);
            out.put_u8(
                (((info.tier & 1) << 7)
                    | ((info.high_bitdepth & 1) << 6)
                    | ((info.twelve_bit & 1) << 5)
                    | ((info.monochrome & 1) << 4)
                    | ((info.subsampling_x & 1) << 3)
                    | ((info.subsampling_y & 1) << 2)
                    | (info.sample_position & 0x03)) as u8,
            );
            out.put_u8(0x00);
            out.put_slice(
                data.get(start..payload_start.saturating_add(payload_len))
                    .unwrap_or(&[]),
            );
            return Some(out.freeze());
        }
        offset = payload_start.saturating_add(payload_len);
    }
    None
}
/// Locate one AV1 OBU payload by type in a low-overhead OBU stream.
fn av1_obu_payload(data: &[u8], want_type: u8) -> Option<&[u8]> {
    let mut offset = 0usize;
    while offset < data.len() {
        let header = *data.get(offset)?;
        offset = offset.saturating_add(1);
        let obu_type = (header >> 3) & 0x0f;
        if header & 0x04 != 0 {
            offset = offset.saturating_add(1);
        }
        let (payload_len, payload_start) = if header & 0x02 != 0 {
            let mut size: u64 = 0;
            let mut shift = 0u32;
            loop {
                let byte = *data.get(offset)?;
                offset = offset.saturating_add(1);
                size |= u64::from(byte & 0x7f).wrapping_shl(shift);
                shift = shift.saturating_add(7);
                if byte & 0x80 == 0 || shift > 56 {
                    break;
                }
            }
            (usize::try_from(size).ok()?, offset)
        } else {
            (data.len().saturating_sub(offset), offset)
        };
        let payload = data.get(payload_start..payload_start.saturating_add(payload_len))?;
        if obu_type == want_type {
            return Some(payload);
        }
        offset = payload_start.saturating_add(payload_len);
    }
    None
}

/// MSB-first bit reader for the VP9 uncompressed header.
struct Vp9BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Vp9BitReader<'a> {
    fn f(&mut self, count: u32) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = *self.data.get(self.pos.checked_div(8).unwrap_or(0))?;
            let bit = (byte
                .wrapping_shr(7u32.saturating_sub(self.pos.checked_rem(8).unwrap_or(0) as u32)))
                & 1;
            value = value.wrapping_shl(1) | u32::from(bit);
            self.pos = self.pos.wrapping_add(1);
        }
        Some(value)
    }
}

fn vp9_dimensions(data: &[u8]) -> Option<(u16, u16)> {
    let mut r = Vp9BitReader { data, pos: 0 };
    if r.f(2)? != 2 {
        return None;
    }
    let profile_low = r.f(1)?;
    let profile_high = r.f(1)?;
    if r.f(1)? == 1 {
        return None; // show_existing_frame: no size in this header
    }
    if r.f(1)? != 0 {
        return None; // interframe
    }
    let _show_frame = r.f(1)?;
    let _error_resilient = r.f(1)?;
    // Between error_resilient_mode and frame_size() the keyframe header
    // carries fixed-length syntax whose length depends on the profile
    // (measured against libvpx/aomenc-family encoders: profile 0 ->
    // frame_size at bit 36, profile 1 -> 39, profile 2 -> 37,
    // profile 3 -> 41). frame_size() then stores width-1/height-1 as
    // MSB-first 16-bit fields.
    let profile = profile_low | (profile_high << 1);
    r.pos = 36usize.saturating_add(match profile {
        0 => 0,
        1 => 3,
        2 => 1,
        _ => 5,
    });
    let width = r.f(16)?.saturating_add(1);
    let height = r.f(16)?.saturating_add(1);
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return None;
    }
    Some((u16::try_from(width).ok()?, u16::try_from(height).ok()?))
}

fn vp8_dimensions(data: &[u8]) -> Option<(u16, u16)> {
    // Keyframe: 3-byte frame tag, start code, then 14-bit little-endian
    // width/height each followed by 2 scale bits.
    if data.first().is_some_and(|byte| byte & 0x01 == 1) {
        return None; // interframe
    }
    if data.get(3..6) != Some(&[0x9d, 0x01, 0x2a][..]) {
        return None;
    }
    let width = u16::from_le_bytes([*data.get(6)?, *data.get(7)?]) & 0x3fff;
    let height = u16::from_le_bytes([*data.get(8)?, *data.get(9)?]) & 0x3fff;
    (width > 0 && height > 0).then_some((width, height))
}

/// Picture dimensions from a keyframe payload, for sources whose SDP
/// carries no framesize (ffmpeg AV1/VP9 SDP omits it, which otherwise
/// leaves tkhd/stsd at 0x0 and MSE players reject the init segment).
pub(super) fn dimensions_from_keyframe(codec: Codec, data: &[u8]) -> Option<(u16, u16)> {
    match codec {
        Codec::AV1 => {
            let payload = av1_obu_payload(data, 1)?;
            let info = parse_av1_sequence_header(payload)?;
            Some((
                u16::try_from(info.max_frame_width).ok()?,
                u16::try_from(info.max_frame_height).ok()?,
            ))
        }
        Codec::VP9 => vp9_dimensions(data),
        Codec::VP8 => vp8_dimensions(data),
        _ => None,
    }
}
/// Build a VPCodecConfigurationRecord payload from a VP9 keyframe header.
/// Layout mirrors ffmpeg movenc output (profile at byte 4, level at byte
/// 5, bit depth in the high nibble of byte 6), which is what hls.js parses
/// to derive the MSE codec string. The level byte stays 0 here; the
/// caller patches it from the learned dimensions and frame rate.
fn build_vp9_config(data: &[u8]) -> Option<Bytes> {
    let mut r = Vp9BitReader { data, pos: 0 };
    if r.f(2)? != 2 {
        return None;
    }
    let profile_low = r.f(1)?;
    let profile_high = r.f(1)?;
    if r.f(1)? == 1 {
        return None; // show_existing_frame
    }
    if r.f(1)? != 0 {
        return None; // interframe
    }
    let profile = (profile_low | (profile_high << 1)) as u8;
    let bit_depth: u8 = if profile >= 2 { 10 } else { 8 };
    Some(Bytes::from(vec![
        1,
        0,
        0,
        0,
        profile,
        0, // level patched by the caller
        (bit_depth << 4) | 0x02,
        0x02,
        0x02,
        0x02,
        0x00,
        0x00,
    ]))
}

/// Minimal VP9 level (idc) whose maximum display rate covers the
/// stream: level 0 is rejected by MSE codec-string checks, so the
/// vpcC level byte must name a real level.
pub(super) fn vp9_level(width: u32, height: u32, fps: u32) -> u8 {
    let rate = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(u64::from(fps.max(1)));
    const LEVELS: [(u8, u64); 13] = [
        (10, 1_474_560),
        (11, 3_538_944),
        (20, 7_372_800),
        (21, 14_745_600),
        (30, 29_491_200),
        (31, 55_705_600),
        (40, 83_558_400),
        (41, 167_116_800),
        (50, 251_658_240),
        (51, 503_316_480),
        (52, 1_006_632_960),
        (60, 2_013_265_920),
        (61, 4_026_531_840),
    ];
    for (level, max_rate) in LEVELS {
        if rate <= max_rate {
            return level;
        }
    }
    62
}
pub(super) fn codec_config_from_fmtp(track: &rtflow_media::TrackDescription) -> Option<Bytes> {
    if matches!(track.codec, Codec::H264 | Codec::H265) && !track.extradata.is_empty() {
        return Some(track.extradata.clone());
    }
    let fmtp = track.fmtp.as_deref()?;
    match track.codec {
        Codec::H264 => {
            let values = fmtp
                .split(';')
                .find(|value| value.trim().starts_with("sprop-parameter-sets"))?
                .split_once('=')?
                .1;
            let mut nals = values
                .split(',')
                .filter_map(|value| STANDARD.decode(value.trim()).ok());
            build_avcc(&nals.next()?, &nals.next()?)
        }
        Codec::H265 => {
            let value = |key: &str| {
                fmtp.split(';')
                    .find(|part| part.trim().starts_with(key))
                    .and_then(|part| {
                        part.split_once('=')
                            .map(|(_, value)| STANDARD.decode(value.trim()).ok())
                    })
                    .flatten()
            };
            build_hvcc(
                &value("sprop-vps")?,
                &value("sprop-sps")?,
                &value("sprop-pps")?,
            )
        }
        Codec::VP9 | Codec::AV1 => {
            let value = fmtp
                .split(';')
                .find(|part| part.trim().starts_with("config="))?
                .split_once('=')?
                .1
                .trim();
            let bytes: Option<Vec<u8>> = (0..value.len())
                .step_by(2)
                .map(|index| {
                    let pair = value.as_bytes().get(index..index.saturating_add(2))?;
                    u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()
                })
                .collect();
            bytes.filter(|bytes| !bytes.is_empty()).map(Bytes::from)
        }
        _ => None,
    }
}
pub(super) fn build_avcc(sps: &[u8], pps: &[u8]) -> Option<Bytes> {
    rtflow_media::bitstream::build_avc_config_record(sps, pps)
}

pub(super) fn build_hvcc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Bytes> {
    rtflow_media::bitstream::build_hevc_config_record(vps, sps, pps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segmenter::Codec;
    use bytes::Bytes;

    #[test]
    fn skips_empty_annex_b_nal_units() {
        let data = Bytes::from_static(&[0, 0, 0, 1, 0, 0, 0, 1, 0x65, 0x88, 0x84]);
        let output = annex_b_to_length_prefixed(Codec::H264, &data);
        assert_eq!(&output[..4], &[0, 0, 0, 3]);
        assert_eq!(&output[4..], &[0x65, 0x88, 0x84]);
    }

    #[test]
    fn strips_parameter_sets_from_annex_b_video() {
        let data = Bytes::from_static(&[
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, // SPS
            0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00, // IDR
        ]);
        let output = annex_b_to_length_prefixed(Codec::H264, &data);
        // Only the IDR slice remains, length-prefixed.
        assert_eq!(&output[..4], &[0, 0, 0, 4]);
        assert_eq!(&output[4..], &[0x65, 0x88, 0x84, 0x00]);
    }

    #[test]
    fn keeps_multi_nal_avcc_with_start_code_bytes_in_length_prefix() {
        // First NAL length 256 encodes as 00 00 01 00, which contains a
        // 3-byte Annex-B start code. The full AVCC chain must still be
        // recognized as already length-prefixed and passed through untouched.
        let mut data = Vec::new();
        data.extend_from_slice(&256u32.to_be_bytes());
        data.push(0x65);
        data.extend(std::iter::repeat_n(0xAA, 255));
        data.extend_from_slice(&4u32.to_be_bytes());
        data.extend_from_slice(&[0x41, 0x01, 0x02, 0x03]);
        let data = Bytes::from(data);
        let output = annex_b_to_length_prefixed(Codec::H264, &data);
        assert_eq!(output, data);
    }

    #[test]
    fn vp9_config_from_keyframe_header() {
        let data: &[u8] = &[0x82, 0x49, 0x83, 0x42, 0x00, 0x27, 0xf0, 0x16, 0x76];
        let config =
            codec_config_from_annex_b(Codec::VP9, &Bytes::copy_from_slice(data)).expect("vpcC");
        assert_eq!(&config[..], &[1, 0, 0, 0, 0, 0, 0x82, 2, 2, 2, 0, 0]);
        assert_eq!(vp9_level(640, 360, 25), 20);
        assert_eq!(vp9_level(320, 240, 30), 11);
        assert_eq!(vp9_level(1920, 1080, 30), 40);
    }
    #[test]
    fn dimensions_from_av1_sequence_header() {
        let mut data = Vec::new();
        data.extend_from_slice(&[0x12, 0x00]);
        data.extend_from_slice(&[
            0x0a, 0x0c, 0x02, 0x00, 0x00, 0x0d, 0x26, 0x27, 0xfb, 0x38, 0x95, 0xf2, 0x00, 0x80,
        ]);
        assert_eq!(
            dimensions_from_keyframe(Codec::AV1, &data),
            Some((640, 360))
        );
    }

    #[test]
    fn dimensions_from_vp9_keyframe_header() {
        // libvpx VP9 keyframe header (640x360): marker/profile/show_existing/
        // frame_type=KEY, then frame_size at the fixed keyframe offset.
        let data: &[u8] = &[0x82, 0x49, 0x83, 0x42, 0x00, 0x27, 0xf0, 0x16, 0x76];
        assert_eq!(dimensions_from_keyframe(Codec::VP9, data), Some((640, 360)));
        // Profile 1 (yuv444p) and profile 2 (10-bit) keyframe headers:
        // frame_size sits at a profile-dependent offset.
        let p1: &[u8] = &[0xa2, 0x49, 0x83, 0x42, 0x00, 0x04, 0xfe, 0x02, 0xce];
        assert_eq!(dimensions_from_keyframe(Codec::VP9, p1), Some((640, 360)));
        let p2: &[u8] = &[0x92, 0x49, 0x83, 0x42, 0x00, 0x27, 0xf8, 0x16, 0x7b];
        assert_eq!(dimensions_from_keyframe(Codec::VP9, p2), Some((1280, 720)));
        // Interframe header yields no dimensions.
        let inter: &[u8] = &[0x86, 0x49, 0x83, 0x42, 0x00, 0x27, 0xf0, 0x16, 0x76];
        assert_eq!(dimensions_from_keyframe(Codec::VP9, inter), None);
    }

    #[test]
    fn dimensions_from_vp8_keyframe() {
        // Frame tag (keyframe), start code, 14-bit LE width/height.
        let data: &[u8] = &[0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0x68, 0x01];
        assert_eq!(dimensions_from_keyframe(Codec::VP8, data), Some((640, 360)));
        let inter: &[u8] = &[0x11, 0x00, 0x00, 0x9d, 0x01, 0x2a, 0x80, 0x02, 0x68, 0x01];
        assert_eq!(dimensions_from_keyframe(Codec::VP8, inter), None);
    }
    #[test]
    fn av1_config_carries_sequence_header_obu() {
        // Real SVT-AV1 sequence header OBU (profile 0, level 2.1, 4:2:0):
        // header 0x0a, leb128 size 12, payload as captured from the wire.
        let seq_obu: &[u8] = &[
            0x0a, 0x0c, 0x02, 0x00, 0x00, 0x0d, 0x26, 0x27, 0xfb, 0x38, 0x95, 0xf2, 0x00, 0x80,
        ];
        let mut data = Vec::new();
        data.extend_from_slice(&[0x12, 0x00]); // temporal delimiter OBU
        data.extend_from_slice(seq_obu);
        data.extend_from_slice(&[0x32, 0x02, 0x10, 0x50]); // frame OBU
        let config = codec_config_from_annex_b(Codec::AV1, &Bytes::from(data)).expect("av1C");
        assert_eq!(&config[0..4], &[0x81, 0x01, 0x0c, 0x00]);
        assert_eq!(&config[4..], seq_obu);
    }

    #[test]
    fn av1_config_missing_without_sequence_header() {
        let data = Bytes::from_static(&[0x32, 0x02, 0x10, 0x50]);
        assert!(codec_config_from_annex_b(Codec::AV1, &data).is_none());
    }
    #[test]
    fn keeps_single_nal_avcc_unchanged() {
        let data = Bytes::from_static(&[0, 0, 0, 0, 0, 0, 0, 5, 0x65, 1, 2, 3, 4]);
        assert_eq!(annex_b_to_length_prefixed(Codec::H264, &data), data);
    }
}
