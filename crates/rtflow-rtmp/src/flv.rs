//! FLV tag muxing and demuxing for RTMP audio/video messages.
//!
//! RTMP carries media as FLV tag bodies (without the 11-byte FLV tag header
//! when sent as RTMP messages). This module handles:
//! - Parsing AVC/AAC sequence headers and media data from FLV tag bodies
//! - Constructing FLV tag bodies from AccessUnits for play output
use bytes::{BufMut, Bytes, BytesMut};
use std::time::Duration;

use rtflow_media::{AccessUnit, Codec, MediaKind, TrackDescription};

/// FLV video codec IDs
const FLV_VIDEO_H264: u8 = 7;
const FLV_VIDEO_H265: u8 = 12; // legacy HEVC codec id (still parsed on input)

/// Enhanced RTMP: bit 7 of first byte set indicates enhanced format
const ENHANCED_RTMP_FLAG: u8 = 0x80;

/// Enhanced RTMP packet types (bits 3-0 when enhanced flag is set)
const ENHANCED_PACKET_SEQUENCE_START: u8 = 0;
const ENHANCED_PACKET_CODED_FRAMES: u8 = 1;
// Sequence-end packet type documented for completeness; not emitted yet.
#[allow(dead_code)]
const ENHANCED_PACKET_SEQUENCE_END: u8 = 2;
const ENHANCED_PACKET_CODED_FRAMES_X: u8 = 3; // no composition time

/// Enhanced RTMP FourCC codes.
const FOURCC_HEVC: [u8; 4] = rtflow_media::Codec::H265.fourcc();
const FOURCC_AV1: [u8; 4] = rtflow_media::Codec::AV1.fourcc();
const FOURCC_VP9: [u8; 4] = rtflow_media::Codec::VP9.fourcc();
const FOURCC_AVC: [u8; 4] = rtflow_media::Codec::H264.fourcc();

/// FLV audio codec IDs
const FLV_AUDIO_AAC: u8 = 10;
const FLV_AUDIO_MP3: u8 = 2;
// FLV sound formats: 7 = A-law, 8 = μ-law.
const FLV_AUDIO_ALAW: u8 = 7;
const FLV_AUDIO_ULAW: u8 = 8;
const FLV_AUDIO_EX_HEADER: u8 = 9;
const FOURCC_OPUS: [u8; 4] = rtflow_media::Codec::OPUS.fourcc();
const FOURCC_AC3: [u8; 4] = rtflow_media::Codec::AC3.fourcc();
const FOURCC_EAC3: [u8; 4] = rtflow_media::Codec::EAC3.fourcc();

/// AVC packet types
const AVC_SEQUENCE_HEADER: u8 = 0;
const AVC_NALU: u8 = 1;

/// AAC packet types
const AAC_SEQUENCE_HEADER: u8 = 0;
const AAC_RAW: u8 = 1;

/// Video frame types
const FLV_KEYFRAME: u8 = 1;
const FLV_INTERFRAME: u8 = 2;

/// Parsed video data from an FLV video tag body.
#[derive(Debug)]
#[non_exhaustive]
pub enum VideoData {
    /// AVC/H.264 sequence header (SPS/PPS in AVCC format)
    AvcSequenceHeader(Bytes),
    /// One or more H.264 NALUs (AVCC length-prefixed)
    AvcNalu {
        composition_time: i32,
        data: Bytes,
        is_keyframe: bool,
    },
    /// H.265 sequence header
    HevcSequenceHeader(Bytes),
    /// H.265 NALUs
    HevcNalu {
        composition_time: i32,
        data: Bytes,
        is_keyframe: bool,
    },
    /// VP9 sequence header (VPCodecConfigurationRecord, enhanced RTMP).
    Vp9SequenceHeader(Bytes),
    /// VP9 coded frame (enhanced RTMP).
    Vp9Nalu {
        composition_time: i32,
        data: Bytes,
        is_keyframe: bool,
    },
    /// AV1 sequence header (AV1CodecConfigurationRecord, enhanced RTMP).
    Av1SequenceHeader(Bytes),
    /// AV1 temporal unit (enhanced RTMP).
    Av1Nalu {
        composition_time: i32,
        data: Bytes,
        is_keyframe: bool,
    },
}

/// Parsed audio data from an FLV audio tag body.
#[derive(Debug)]
#[non_exhaustive]
pub enum AudioData {
    /// AAC sequence header (AudioSpecificConfig)
    AacSequenceHeader(Bytes),
    /// Raw AAC frame
    AacRaw(Bytes),
    /// G.711 A-law frame (FLV sound format 7).
    Pcma(Bytes),
    /// G.711 μ-law frame (FLV sound format 8).
    Pcmu(Bytes),
    /// Enhanced-RTMP Opus sequence header (OpusHead).
    OpusSequenceHeader(Bytes),
    /// Enhanced-RTMP Opus coded frame.
    OpusRaw(Bytes),
    /// Enhanced-RTMP AC-3 sequence header (dac3 config record).
    Ac3SequenceHeader(Bytes),
    /// Enhanced-RTMP AC-3 coded frame (composition time applied).
    Ac3Raw { data: Bytes, composition_time: i32 },
    /// Enhanced-RTMP E-AC-3 sequence header (dec3 config record).
    Eac3SequenceHeader(Bytes),
    /// Enhanced-RTMP E-AC-3 coded frame.
    Eac3Raw { data: Bytes, composition_time: i32 },
    /// MP3 frame (classic FLV sound format 2) with its header-declared
    /// sample rate and channel count.
    Mp3 {
        data: Bytes,
        sample_rate: u32,
        channels: u8,
    },
}

/// Parse an RTMP video message payload (FLV video tag body).
pub fn parse_video_tag(data: &Bytes) -> Option<VideoData> {
    if data.len() < 5 {
        return None;
    }

    // Check for Enhanced RTMP format (bit 7 set)
    let first_byte = data.first().copied().unwrap_or(0);
    if first_byte & ENHANCED_RTMP_FLAG != 0 {
        return parse_enhanced_video_tag(data);
    }

    let frame_type = (first_byte >> 4) & 0x0F;
    let codec_id = first_byte & 0x0F;
    let is_keyframe = frame_type == FLV_KEYFRAME;

    match codec_id {
        FLV_VIDEO_H264 => {
            let avc_packet_type = data.get(1).copied().unwrap_or(0);
            let composition_time = (i32::from(data.get(2).copied().unwrap_or(0)) << 16)
                | (i32::from(data.get(3).copied().unwrap_or(0)) << 8)
                | i32::from(data.get(4).copied().unwrap_or(0));
            // Sign extend 24-bit
            let composition_time = if composition_time & 0x800000 != 0 {
                composition_time | !0xFFFFFF
            } else {
                composition_time
            };
            let body = data.slice(5..);
            match avc_packet_type {
                AVC_SEQUENCE_HEADER => Some(VideoData::AvcSequenceHeader(body)),
                AVC_NALU => Some(VideoData::AvcNalu {
                    composition_time,
                    data: body,
                    is_keyframe,
                }),
                _ => None,
            }
        }
        FLV_VIDEO_H265 => {
            let hevc_packet_type = data.get(1).copied().unwrap_or(0);
            let composition_time = (i32::from(data.get(2).copied().unwrap_or(0)) << 16)
                | (i32::from(data.get(3).copied().unwrap_or(0)) << 8)
                | i32::from(data.get(4).copied().unwrap_or(0));
            let composition_time = if composition_time & 0x800000 != 0 {
                composition_time | !0xFFFFFF
            } else {
                composition_time
            };
            let body = data.slice(5..);
            match hevc_packet_type {
                AVC_SEQUENCE_HEADER => Some(VideoData::HevcSequenceHeader(body)),
                AVC_NALU => Some(VideoData::HevcNalu {
                    composition_time,
                    data: body,
                    is_keyframe,
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Parse Enhanced RTMP video tag (OBS 29+, FFmpeg 6+).
///
/// Format: [enhanced_byte][FourCC(4)][packet_data...]
/// enhanced_byte: bit7=1, bits6-4=frame_type, bits3-0=packet_type
fn parse_enhanced_video_tag(data: &Bytes) -> Option<VideoData> {
    if data.len() < 5 {
        return None;
    }

    let first_byte = data.first().copied().unwrap_or(0);
    let frame_type = (first_byte >> 4) & 0x07;
    let packet_type = first_byte & 0x0F;
    let is_keyframe = frame_type == FLV_KEYFRAME;
    let fourcc = data.get(1..5).unwrap_or(&[]);

    if fourcc == FOURCC_HEVC.as_slice() {
        match packet_type {
            ENHANCED_PACKET_SEQUENCE_START => {
                // HEVC decoder configuration record
                if data.len() > 5 {
                    Some(VideoData::HevcSequenceHeader(data.slice(5..)))
                } else {
                    None
                }
            }
            ENHANCED_PACKET_CODED_FRAMES => {
                // 3 bytes composition time + coded data
                if data.len() < 8 {
                    return None;
                }
                let composition_time = ((i32::from(data.get(5).copied().unwrap_or(0))) << 16)
                    | ((i32::from(data.get(6).copied().unwrap_or(0))) << 8)
                    | i32::from(data.get(7).copied().unwrap_or(0));
                let composition_time = if composition_time & 0x800000 != 0 {
                    composition_time | !0xFFFFFF
                } else {
                    composition_time
                };
                Some(VideoData::HevcNalu {
                    composition_time,
                    data: data.slice(8..),
                    is_keyframe,
                })
            }
            ENHANCED_PACKET_CODED_FRAMES_X => {
                // No composition time (CTS=0)
                Some(VideoData::HevcNalu {
                    composition_time: 0,
                    data: data.slice(5..),
                    is_keyframe,
                })
            }
            _ => None,
        }
    } else if fourcc == FOURCC_AVC.as_slice() {
        match packet_type {
            ENHANCED_PACKET_SEQUENCE_START => Some(VideoData::AvcSequenceHeader(data.slice(5..))),
            ENHANCED_PACKET_CODED_FRAMES => {
                if data.len() < 8 {
                    return None;
                }
                let composition_time = ((i32::from(data.get(5).copied().unwrap_or(0))) << 16)
                    | ((i32::from(data.get(6).copied().unwrap_or(0))) << 8)
                    | i32::from(data.get(7).copied().unwrap_or(0));
                let composition_time = if composition_time & 0x800000 != 0 {
                    composition_time | !0xFFFFFF
                } else {
                    composition_time
                };
                Some(VideoData::AvcNalu {
                    composition_time,
                    data: data.slice(8..),
                    is_keyframe,
                })
            }
            ENHANCED_PACKET_CODED_FRAMES_X => Some(VideoData::AvcNalu {
                composition_time: 0,
                data: data.slice(5..),
                is_keyframe,
            }),
            _ => None,
        }
    } else if fourcc == FOURCC_VP9.as_slice() || fourcc == FOURCC_AV1.as_slice() {
        let sequence = fourcc == FOURCC_AV1.as_slice();
        match packet_type {
            ENHANCED_PACKET_SEQUENCE_START => Some(if sequence {
                VideoData::Av1SequenceHeader(data.slice(5..))
            } else {
                VideoData::Vp9SequenceHeader(data.slice(5..))
            }),
            ENHANCED_PACKET_CODED_FRAMES => {
                if data.len() < 8 {
                    return None;
                }
                let composition_time = ((i32::from(data.get(5).copied().unwrap_or(0))) << 16)
                    | ((i32::from(data.get(6).copied().unwrap_or(0))) << 8)
                    | i32::from(data.get(7).copied().unwrap_or(0));
                let composition_time = if composition_time & 0x800000 != 0 {
                    composition_time | !0xFFFFFF
                } else {
                    composition_time
                };
                Some(if sequence {
                    VideoData::Av1Nalu {
                        composition_time,
                        data: data.slice(8..),
                        is_keyframe,
                    }
                } else {
                    VideoData::Vp9Nalu {
                        composition_time,
                        data: data.slice(8..),
                        is_keyframe,
                    }
                })
            }
            ENHANCED_PACKET_CODED_FRAMES_X => Some(if sequence {
                VideoData::Av1Nalu {
                    composition_time: 0,
                    data: data.slice(5..),
                    is_keyframe,
                }
            } else {
                VideoData::Vp9Nalu {
                    composition_time: 0,
                    data: data.slice(5..),
                    is_keyframe,
                }
            }),
            _ => None,
        }
    } else {
        None
    }
}

/// Parse an RTMP audio message payload (FLV audio tag body).
pub fn parse_audio_tag(data: &Bytes) -> Option<AudioData> {
    if data.is_empty() {
        return None;
    }
    let first_byte = data.first().copied().unwrap_or(0);
    let sound_format = (first_byte >> 4) & 0x0F;
    match sound_format {
        FLV_AUDIO_EX_HEADER => {
            // Enhanced RTMP audio: packet type in the low nibble, then a
            // four-byte codec FourCC. Opus has no extra header bytes;
            // AC-3/E-AC-3 coded frames are bare syncframes: unlike AVC/HEVC
            // coded frames, audio carries no composition offset.
            if data.len() < 5 {
                return None;
            }
            let packet_type = first_byte & 0x0F;
            let body = data.slice(5..);
            let fourcc = data.get(1..5).unwrap_or(&[]);
            if fourcc == FOURCC_OPUS.as_slice() {
                return match packet_type {
                    0 => Some(AudioData::OpusSequenceHeader(body)),
                    1 | 3 => Some(AudioData::OpusRaw(body)),
                    _ => None,
                };
            }
            let eac3 = fourcc == FOURCC_EAC3.as_slice();
            if !eac3 && fourcc != FOURCC_AC3.as_slice() {
                return None;
            }
            match packet_type {
                0 if eac3 => Some(AudioData::Eac3SequenceHeader(body)),
                0 => Some(AudioData::Ac3SequenceHeader(body)),
                1 | 3 => {
                    let frame = body;
                    let composition_time = 0;
                    if eac3 {
                        Some(AudioData::Eac3Raw {
                            data: frame,
                            composition_time,
                        })
                    } else {
                        Some(AudioData::Ac3Raw {
                            data: frame,
                            composition_time,
                        })
                    }
                }
                _ => None,
            }
        }
        FLV_AUDIO_AAC => {
            if data.len() < 2 {
                return None;
            }
            let aac_packet_type = data.get(1).copied().unwrap_or(0);
            let body = data.slice(2..);
            match aac_packet_type {
                AAC_SEQUENCE_HEADER => Some(AudioData::AacSequenceHeader(body)),
                AAC_RAW => Some(AudioData::AacRaw(body)),
                _ => None,
            }
        }
        FLV_AUDIO_MP3 if data.len() > 1 => {
            let sample_rate = match (first_byte >> 2) & 0x03 {
                0 => 5_510,
                1 => 11_025,
                2 => 22_050,
                _ => 44_100,
            };
            Some(AudioData::Mp3 {
                data: data.slice(1..),
                sample_rate,
                channels: if first_byte & 0x01 == 1 { 2 } else { 1 },
            })
        }
        // G.711 has no sequence header or second header byte; the payload
        // starts right after the one-byte FLV audio tag header.
        FLV_AUDIO_ALAW if data.len() > 1 => Some(AudioData::Pcma(data.slice(1..))),
        FLV_AUDIO_ULAW if data.len() > 1 => Some(AudioData::Pcmu(data.slice(1..))),
        _ => None,
    }
}

/// Convert AVCC (length-prefixed) NALUs to Annex B format.
pub fn avcc_to_annexb(data: &[u8], sps_pps: Option<&[u8]>) -> Bytes {
    let mut out = BytesMut::with_capacity(data.len().saturating_add(64));
    let start_code = [0x00, 0x00, 0x00, 0x01];

    // If we have SPS/PPS from sequence header, prepend them for keyframes
    if let Some(config) = sps_pps
        && let Some(params) = extract_sps_pps_from_avcc_config(config)
    {
        for param in &params {
            out.put_slice(&start_code);
            out.put_slice(param);
        }
    }

    let mut pos: usize = 0;
    while pos.saturating_add(4) <= data.len() {
        let nalu_len = u32::from_be_bytes([
            data.get(pos).copied().unwrap_or(0),
            data.get(pos.saturating_add(1)).copied().unwrap_or(0),
            data.get(pos.saturating_add(2)).copied().unwrap_or(0),
            data.get(pos.saturating_add(3)).copied().unwrap_or(0),
        ]) as usize;
        pos = pos.saturating_add(4);
        if pos.saturating_add(nalu_len) > data.len() {
            break;
        }
        out.put_slice(&start_code);
        out.put_slice(data.get(pos..pos.saturating_add(nalu_len)).unwrap_or(&[]));
        pos = pos.saturating_add(nalu_len);
    }
    out.freeze()
}

/// Extract SPS and PPS NALUs from an AVCC decoder configuration record.
pub(crate) fn extract_sps_pps_from_avcc_config(config: &[u8]) -> Option<Vec<Bytes>> {
    if config.len() < 7 {
        return None;
    }
    // AVCDecoderConfigurationRecord:
    // [0] configurationVersion
    // [1] AVCProfileIndication
    // [2] profile_compatibility
    // [3] AVCLevelIndication
    // [4] lengthSizeMinusOne (reserved + 2 bits)
    // [5] numOfSequenceParameterSets (reserved + 5 bits)
    let mut params = Vec::new();
    let num_sps = (config.get(5).copied().unwrap_or(0) & 0x1F) as usize;
    let mut pos: usize = 6;

    for _ in 0..num_sps {
        if pos.saturating_add(2) > config.len() {
            return None;
        }
        let len = u16::from_be_bytes([
            config.get(pos).copied().unwrap_or(0),
            config.get(pos.saturating_add(1)).copied().unwrap_or(0),
        ]) as usize;
        pos = pos.saturating_add(2);
        if pos.saturating_add(len) > config.len() {
            return None;
        }
        params.push(Bytes::copy_from_slice(
            config.get(pos..pos.saturating_add(len)).unwrap_or(&[]),
        ));
        pos = pos.saturating_add(len);
    }

    if pos >= config.len() {
        return Some(params);
    }
    let num_pps = config.get(pos).copied().unwrap_or(0) as usize;
    pos = pos.saturating_add(1);

    for _ in 0..num_pps {
        if pos.saturating_add(2) > config.len() {
            break;
        }
        let len = u16::from_be_bytes([
            config.get(pos).copied().unwrap_or(0),
            config.get(pos.saturating_add(1)).copied().unwrap_or(0),
        ]) as usize;
        pos = pos.saturating_add(2);
        if pos.saturating_add(len) > config.len() {
            break;
        }
        params.push(Bytes::copy_from_slice(
            config.get(pos..pos.saturating_add(len)).unwrap_or(&[]),
        ));
        pos = pos.saturating_add(len);
    }

    Some(params)
}

mod tags;
pub use tags::{
    build_aac_sequence_header, build_audio_tag, build_avc_sequence_header, build_video_tag,
    build_video_tag_cached, build_video_tag_shared, video_payload_cached,
};

/// Build MediaDescription tracks from RTMP metadata + sequence headers.
pub fn tracks_from_rtmp(
    has_video: bool,
    has_audio: bool,
    video_codec: Option<Codec>,
    audio_config: Option<&[u8]>,
) -> Vec<TrackDescription> {
    let mut tracks = Vec::new();

    if has_video {
        let codec = video_codec.unwrap_or(Codec::H264);
        tracks.push(TrackDescription {
            simulcast_id: None,
            extradata: Default::default(),
            id: 0,
            kind: MediaKind::Video,
            codec,
            clock_rate: rtflow_media::clock::VIDEO_CLOCK_RATE,
            channels: None,
            payload_type: 96,
            fmtp: None,
            control: "trackID=0".into(),
            width: None,
            height: None,
            frame_rate: None,
            crypto: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
        });
    }

    if has_audio {
        let (sample_rate, channels) = parse_aac_config(audio_config);
        tracks.push(TrackDescription { simulcast_id: None,
            extradata: Default::default(),
            id: if has_video { 1 } else { 0 },
            kind: MediaKind::Audio,
            codec: Codec::AAC,
            clock_rate: sample_rate,
            channels: Some(channels),
            payload_type: 97,
            fmtp: Some(
                format!(
                    "profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config={:02x}{:02x}",
                    audio_config.map_or(0x12, |c| c.first().copied().unwrap_or(0x12)),
                    audio_config.and_then(|c| c.get(1).copied()).unwrap_or(0x10),
                )
                .into(),
            ),
            control: if has_video { "trackID=1" } else { "trackID=0" }.into(),
            width: None,
            height: None,
            frame_rate: None,
            crypto: None,
                    direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
rtx: None,
});
    }

    tracks
}

fn parse_aac_config(config: Option<&[u8]>) -> (u32, u8) {
    use rtflow_media::bitstream::aac_sample_rate_for_index;
    match config {
        Some(c) if c.len() >= 2 => {
            let byte0 = c.first().copied().unwrap_or(0);
            let byte1 = c.get(1).copied().unwrap_or(0);
            let freq_index = ((byte0 & 0x07) << 1) | ((byte1 >> 7) & 0x01);
            let channels = (byte1 >> 3) & 0x0F;
            let sample_rate = aac_sample_rate_for_index(freq_index).unwrap_or(44_100);
            (sample_rate, channels.max(1))
        }
        _ => (44_100, 2),
    }
}

/// Compute RTP timestamp from Duration and clock rate.
pub fn duration_to_rtp_timestamp(d: Duration, clock_rate: u32) -> u32 {
    rtflow_media::clock::duration_to_ticks(d, clock_rate) as u32
}

/// Compute Duration from RTMP timestamp (milliseconds) and clock rate.
pub fn rtmp_timestamp_to_duration(ts_ms: u32) -> Duration {
    Duration::from_millis(ts_ms as u64)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod enhanced_codec_tests;

#[cfg(test)]
mod enhanced_mux_tests;
