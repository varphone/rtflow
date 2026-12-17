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
        duration_to_ticks(pts - dts, timescale) as i64
    } else {
        -(duration_to_ticks(dts - pts, timescale) as i64)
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
        if data.len() - offset < 4 {
            return false;
        }
        let length = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]) as usize;
        if length == 0 || length > data.len() - offset - 4 {
            return false;
        }
        offset += 4 + length;
        count += 1;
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
        _ => None,
    }
}
pub(super) fn codec_config_from_fmtp(track: &rtflow_media::TrackDescription) -> Option<Bytes> {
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
        Codec::Vp9 | Codec::Av1 => {
            let value = fmtp
                .split(';')
                .find(|part| part.trim().starts_with("config="))?
                .split_once('=')?
                .1
                .trim();
            let bytes: Option<Vec<u8>> = (0..value.len())
                .step_by(2)
                .map(|index| {
                    let pair = value.as_bytes().get(index..index + 2)?;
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
    fn keeps_single_nal_avcc_unchanged() {
        let data = Bytes::from_static(&[0, 0, 0, 0, 0, 0, 0, 5, 0x65, 1, 2, 3, 4]);
        assert_eq!(annex_b_to_length_prefixed(Codec::H264, &data), data);
    }
}
