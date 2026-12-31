use super::*;

fn video_payload_for_flv(unit: &AccessUnit, is_sequence_header: bool) -> Bytes {
    if is_sequence_header {
        return unit.data.clone();
    }
    let bytes = unit.data.as_ref();
    let annex_b = bytes.starts_with(&[0, 0, 0, 1]) || bytes.starts_with(&[0, 0, 1]);
    if annex_b {
        rtflow_media::bitstream::annexb_to_avcc(bytes)
    } else {
        unit.data.clone()
    }
}

/// AVCC/HVCC payload of a video access unit, converted at most once per frame
/// per mount.
///
/// Annex-B → AVCC is codec-level and time-independent, so every RTMP player of
/// one mount would otherwise convert the same frame bytes independently.
pub fn video_payload_cached(
    unit: &std::sync::Arc<AccessUnit>,
    cache: &rtflow_mount::derived::DerivedPayloadCache,
) -> Option<std::sync::Arc<Bytes>> {
    if !matches!(unit.codec, Codec::H264 | Codec::H265) {
        return None;
    }
    cache.get_or_insert(unit, |frame| Some(video_payload_for_flv(frame, false)))
}

/// Build a video tag, reusing the mount's shared AVCC payload when present.
pub fn build_video_tag_cached(
    unit: &std::sync::Arc<AccessUnit>,
    is_sequence_header: bool,
    cache: &rtflow_mount::derived::DerivedPayloadCache,
) -> Bytes {
    if is_sequence_header {
        return build_video_tag(unit, true);
    }
    match video_payload_cached(unit, cache) {
        Some(payload) => build_video_tag_with_payload(unit, false, &payload),
        None => build_video_tag(unit, false),
    }
}

/// Build a video tag, reusing both the shared AVCC payload and a per-mount
/// cache of complete FLV video tags (so N RTMP players do not each copy the
/// same header+payload into a fresh buffer).
pub fn build_video_tag_shared(
    unit: &std::sync::Arc<AccessUnit>,
    is_sequence_header: bool,
    payload_cache: &rtflow_mount::derived::DerivedPayloadCache,
    tag_cache: &rtflow_mount::derived::DerivedPayloadCache,
) -> Bytes {
    if is_sequence_header {
        return build_video_tag(unit, true);
    }
    if !matches!(unit.codec, Codec::H264 | Codec::H265) {
        return build_video_tag(unit, false);
    }
    let Some(payload) = video_payload_cached(unit, payload_cache) else {
        return build_video_tag(unit, false);
    };
    match tag_cache.get_or_insert(unit, |frame| {
        Some(build_video_tag_with_payload(frame, false, &payload))
    }) {
        Some(tag) => tag.as_ref().clone(),
        None => build_video_tag(unit, false),
    }
}

pub fn build_video_tag(unit: &AccessUnit, is_sequence_header: bool) -> Bytes {
    let payload = video_payload_for_flv(unit, is_sequence_header);
    build_video_tag_with_payload(unit, is_sequence_header, &payload)
}

fn build_video_tag_with_payload(
    unit: &AccessUnit,
    is_sequence_header: bool,
    payload: &[u8],
) -> Bytes {
    let mut buf = BytesMut::with_capacity(payload.len().saturating_add(16));

    let frame_type = if unit.is_keyframe {
        FLV_KEYFRAME
    } else {
        FLV_INTERFRAME
    };

    match unit.codec {
        Codec::H264 => {
            buf.put_u8((frame_type << 4) | FLV_VIDEO_H264);
            if is_sequence_header {
                buf.put_u8(AVC_SEQUENCE_HEADER);
            } else {
                buf.put_u8(AVC_NALU);
            }
            rtflow_media::flv::write_composition_time(
                &mut buf,
                rtflow_media::flv::composition_time_ms(unit.pts, unit.dts),
            );
            buf.put_slice(payload);
        }
        // Enhanced RTMP video tags (bit 7 set + FourCC) for HEVC/VP9/AV1.
        // Legacy codec id 12 only carries old HEVC players and cannot express
        // VP9/AV1 at all; modern FFmpeg/GStreamer/OBS accept this form.
        Codec::H265 | Codec::VP9 | Codec::AV1 => {
            let fourcc = match unit.codec {
                Codec::H265 => FOURCC_HEVC,
                Codec::VP9 => FOURCC_VP9,
                Codec::AV1 => FOURCC_AV1,
                _ => FOURCC_HEVC,
            };
            let packet_type = if is_sequence_header {
                ENHANCED_PACKET_SEQUENCE_START
            } else {
                ENHANCED_PACKET_CODED_FRAMES
            };
            buf.put_u8(ENHANCED_RTMP_FLAG | ((frame_type & 0x07) << 4) | packet_type);
            buf.put_slice(&fourcc);
            if !is_sequence_header {
                // Same composition-time (PTS-DTS) computation as H.264:
                // enhanced-RTMP players expect B-frame offset here too.
                rtflow_media::flv::write_composition_time(
                    &mut buf,
                    rtflow_media::flv::composition_time_ms(unit.pts, unit.dts),
                );
            }
            buf.put_slice(payload);
        }
        _ => {}
    }

    buf.freeze()
}

/// Build an FLV audio tag body from an AccessUnit (for play output).
pub fn build_audio_tag(unit: &AccessUnit, is_sequence_header: bool) -> Bytes {
    let mut buf = BytesMut::with_capacity(unit.data.len().saturating_add(8));

    match unit.codec {
        Codec::AAC => {
            // Sound format AAC (10), rate 44kHz (3), 16-bit (1), stereo (1)
            buf.put_u8((FLV_AUDIO_AAC << 4) | 0x0F);
            if is_sequence_header {
                buf.put_u8(AAC_SEQUENCE_HEADER);
            } else {
                buf.put_u8(AAC_RAW);
            }
            buf.put_slice(&unit.data);
        }
        // FLV sound formats 7 (A-law) and 8 (μ-law), one byte of payload
        // header: rate bits 0x0F keep ffmpeg's demuxer happy (it rejects a
        // zero rate, same convention as the HTTP-FLV muxer).
        Codec::MP3 => buf.put_u8((FLV_AUDIO_MP3 << 4) | 0x0F),
        Codec::PCMA => buf.put_u8((FLV_AUDIO_ALAW << 4) | 0x0F),
        Codec::PCMU => buf.put_u8((FLV_AUDIO_ULAW << 4) | 0x0F),
        Codec::AC3 | Codec::EAC3 => {
            // Enhanced RTMP audio: sequence start carries the dac3/dec3
            // config record in `unit.data`; coded frames are the bare
            // syncframe (audio has no composition offset in this layout).
            let packet_type = if is_sequence_header { 0u8 } else { 1u8 };
            buf.put_u8((FLV_AUDIO_EX_HEADER << 4) | packet_type);
            buf.put_slice(&if unit.codec == Codec::AC3 {
                FOURCC_AC3
            } else {
                FOURCC_EAC3
            });
            buf.put_slice(&unit.data);
        }
        Codec::OPUS => {
            // Enhanced RTMP audio: packet type in the low nibble, FourCC
            // then the OpusHead (sequence start) or raw Opus packet.
            let packet_type = if is_sequence_header { 0u8 } else { 1u8 };
            buf.put_u8((FLV_AUDIO_EX_HEADER << 4) | packet_type);
            buf.put_slice(&FOURCC_OPUS);
            buf.put_slice(&unit.data);
        }
        Codec::VP8
        | Codec::VP9
        | Codec::H264
        | Codec::H265
        | Codec::G726_16
        | Codec::G726_24
        | Codec::G726_32
        | Codec::G726_40
        | Codec::AV1
        | Codec::JPEG
        | Codec::H263
        | Codec::MPEG4 => {
            // FLV does not carry these in the RTMP play path today.
            return Bytes::new();
        }
        // `Codec` is `#[non_exhaustive]`.
        _ => return Bytes::new(),
    }
    // G.711 has no sequence-header concept; the payload follows the
    // one-byte audio header directly (AAC already appended its payload).
    if !matches!(
        unit.codec,
        Codec::AAC | Codec::OPUS | Codec::AC3 | Codec::EAC3
    ) {
        buf.put_slice(&unit.data);
    }

    buf.freeze()
}

/// Build an AVCC decoder configuration record from SPS/PPS.
pub fn build_avc_sequence_header(sps: &[u8], pps: &[u8]) -> Bytes {
    rtflow_media::bitstream::build_avc_config_record(sps, pps).unwrap_or_else(|| {
        // Degenerate SPS: fall back to baseline profile / level 3.0 so the
        // RTMP pipeline still produces a parseable record.
        let mut buf =
            BytesMut::with_capacity(sps.len().saturating_add(pps.len()).saturating_add(16));
        buf.put_u8(1); // configurationVersion
        buf.put_u8(0x42); // AVCProfileIndication (baseline)
        buf.put_u8(0x00); // profile_compatibility
        buf.put_u8(0x1E); // AVCLevelIndication (3.0)
        buf.put_u8(0xFF); // lengthSizeMinusOne = 3 (4 bytes)
        buf.put_u8(0xE1); // numOfSPS = 1
        buf.put_u16(sps.len() as u16);
        buf.put_slice(sps);
        buf.put_u8(1); // numOfPPS
        buf.put_u16(pps.len() as u16);
        buf.put_slice(pps);
        buf.freeze()
    })
}

/// Build an AAC AudioSpecificConfig for the given sample rate and channels.
pub fn build_aac_sequence_header(sample_rate: u32, channels: u8) -> Bytes {
    rtflow_media::bitstream::aac_audio_specific_config_bytes(sample_rate, channels)
}
