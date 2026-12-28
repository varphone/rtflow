//! Mount description sync and onMetaData application helpers.
use super::*;
use crate::amf::AmfValue;

fn gcd(mut left: u32, mut right: u32) -> u32 {
    while right != 0 {
        let remainder = left.checked_rem(right).unwrap_or(0);
        left = right;
        right = remainder;
    }
    left.max(1)
}

#[allow(clippy::too_many_arguments)]
fn video_fmtp(codec: Codec, config: Option<&[u8]>) -> Option<String> {
    let config = config?;
    match codec {
        Codec::H264 => {
            let params = crate::flv::extract_sps_pps_from_avcc_config(config)?;
            if params.len() < 2 {
                return None;
            }
            match (params.first(), params.get(1)) {
                (Some(sps), Some(pps)) => Some(rtflow_media::bitstream::h264_fmtp(sps, pps)),
                _ => None,
            }
        }
        Codec::H265 => {
            let (vps, sps, pps) = h265_parameter_sets_from_hvcc(config)?;
            Some(rtflow_media::bitstream::h265_fmtp(&vps, &sps, &pps))
        }
        Codec::Vp9 | Codec::Av1 => {
            let hex: String = config.iter().map(|byte| format!("{byte:02x}")).collect();
            Some(format!("config={hex}"))
        }
        _ => None,
    }
}

/// Extract VPS/SPS/PPS from a HEVCDecoderConfigurationRecord (`hvcC`).
pub(super) fn h265_parameter_sets_from_hvcc(config: &[u8]) -> Option<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    if config.len() < 23 || config.first() != Some(&1) {
        return None;
    }
    let num_arrays = config.get(22).copied().unwrap_or(0) as usize;
    let mut pos = 23usize;
    let mut vps = None;
    let mut sps = None;
    let mut pps = None;
    for _ in 0..num_arrays {
        if pos.saturating_add(3) > config.len() {
            return None;
        }
        let nal_type = config.get(pos).copied().unwrap_or(0) & 0x3f;
        pos = pos.saturating_add(1);
        let count = u16::from_be_bytes([
            config.get(pos).copied().unwrap_or(0),
            config.get(pos.saturating_add(1)).copied().unwrap_or(0),
        ]) as usize;
        pos = pos.saturating_add(2);
        for _ in 0..count {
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
            let nal = config
                .get(pos..pos.saturating_add(len))
                .unwrap_or(&[])
                .to_vec();
            pos = pos.saturating_add(len);
            match nal_type {
                32 => vps = Some(nal),
                33 => sps = Some(nal),
                34 => pps = Some(nal),
                _ => {}
            }
        }
    }
    Some((vps?, sps?, pps?))
}

#[allow(clippy::too_many_arguments)] // protocol metadata fields stay explicit
pub(super) fn sync_description(
    mount_handle: &MountHandle,
    stream_name: &str,
    video_codec: Option<Codec>,
    has_video: bool,
    has_audio: bool,
    width: Option<u32>,
    height: Option<u32>,
    frame_rate: Option<(u32, u32)>,
    audio_sample_rate: Option<u32>,
    audio_channels: Option<u8>,
    audio_codec: Option<Codec>,
    video_config: Option<&[u8]>,
) -> rtflow_core::error::Result<()> {
    if !has_video && !has_audio {
        return Ok(());
    }
    let video_id = 0u8;
    let audio_id = if has_video { 1 } else { 0 };
    let mut tracks = Vec::new();
    if has_video {
        tracks.push(rtflow_media::TrackDescription {
            simulcast_id: None,
            extradata: match video_codec {
                Some(Codec::H264 | Codec::H265) => video_config
                    .map(bytes::Bytes::copy_from_slice)
                    .unwrap_or_default(),
                _ => bytes::Bytes::new(),
            },
            id: video_id,
            kind: rtflow_media::MediaKind::Video,
            codec: video_codec.unwrap_or(Codec::H264),
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: video_fmtp(video_codec.unwrap_or(Codec::H264), video_config).map(Arc::from),
            control: Arc::from("trackID=0"),
            width,
            height,
            frame_rate,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            crypto: None,
            rtx: None,
        });
    }
    if has_audio {
        tracks.push(rtflow_media::TrackDescription {
            simulcast_id: None,
            extradata: match audio_codec {
                Some(Codec::Ac3 | Codec::Eac3) => mount_handle
                    .mount()
                    .rtmp_seq_headers
                    .lock()
                    .ok()
                    .and_then(|headers| headers.get(&audio_id).cloned())
                    .unwrap_or_default(),
                _ => Default::default(),
            },
            id: audio_id,
            kind: rtflow_media::MediaKind::Audio,
            codec: audio_codec.unwrap_or(Codec::Aac),
            clock_rate: audio_sample_rate.unwrap_or(48_000),
            channels: Some(audio_channels.unwrap_or(2).max(1)),
            payload_type: 97,
            fmtp: None,
            control: Arc::from(format!("trackID={audio_id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            crypto: None,
            rtx: None,
        });
    }
    mount_handle
        .mount()
        .update_description(rtflow_media::MediaDescription::new(stream_name, tracks))
}

pub(crate) fn apply_metadata(state: &mut SessionState, data: &AmfValue) {
    let SessionState::Publishing {
        mount_handle,
        video_codec,
        has_video,
        has_audio,
        width,
        height,
        frame_rate,
        audio_sample_rate,
        audio_channels,
        audio_codec,
        video_seq_header,
        stream_name,
        ..
    } = state
    else {
        return;
    };
    if let Some(value) = data.get("width").and_then(|v| v.as_number()) {
        *width = Some(value.max(0.0) as u32);
    }
    if let Some(value) = data.get("height").and_then(|v| v.as_number()) {
        *height = Some(value.max(0.0) as u32);
    }
    if let Some(value) = data.get("framerate").and_then(|v| v.as_number())
        && value > 0.0
    {
        let numerator = (value * 1_000.0).round() as u32;
        let divisor = gcd(numerator, 1_000);
        *frame_rate = Some((
            numerator.checked_div(divisor).unwrap_or(0),
            1_000u32.checked_div(divisor).unwrap_or(0),
        ));
    }
    if let Some(value) = data.get("audiosamplerate").and_then(|v| v.as_number())
        && value > 0.0
    {
        *audio_sample_rate = Some(value as u32);
    }
    if let Some(stereo) = data.get("stereo").and_then(|v| v.as_bool()) {
        *audio_channels = Some(if stereo { 2 } else { 1 });
    }
    let _ = sync_description(
        mount_handle,
        stream_name,
        *video_codec,
        *has_video,
        *has_audio,
        *width,
        *height,
        *frame_rate,
        *audio_sample_rate,
        *audio_channels,
        *audio_codec,
        video_seq_header.as_deref(),
    );
}
