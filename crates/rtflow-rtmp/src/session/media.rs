use super::*;

pub(super) fn handle_video_message(msg: &RtmpMessage, mut state: &mut SessionState) -> bool {
    if let SessionState::Publishing {
        publisher,
        mount_handle,
        stream_name,
        video_seq_header,
        video_codec,
        has_video,
        has_audio,
        width,
        height,
        frame_rate,
        audio_sample_rate,
        audio_channels,
        audio_codec,
        base_timestamp,
        drop_streak,
        ..
    } = &mut state
        && let Some(video_data) = flv::parse_video_tag(&msg.payload)
    {
        match video_data {
            VideoData::AvcSequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "h264", "RTMP video sequence header");
                *video_seq_header = Some(data.clone());
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(0, data);
                }
                *video_codec = Some(Codec::H264);
                *has_video = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    Some(Codec::H264),
                    true,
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
            VideoData::HevcSequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "h265", "RTMP video sequence header");
                *video_seq_header = Some(data.clone());
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(0, data);
                }
                *video_codec = Some(Codec::H265);
                *has_video = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    Some(Codec::H265),
                    true,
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
            VideoData::AvcNalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                let base = *base_timestamp.get_or_insert(msg.timestamp);
                let ts_ms = msg.timestamp.wrapping_sub(base);
                let pts_ms = (ts_ms as i64)
                    .saturating_add(composition_time as i64)
                    .max(0) as u32;
                let data = if is_keyframe {
                    flv::avcc_to_annexb(&data, video_seq_header.as_deref())
                } else {
                    flv::avcc_to_annexb(&data, None)
                };

                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id: 0,
                    codec: Codec::H264,
                    pts: Duration::from_millis(pts_ms as u64),
                    dts: Some(Duration::from_millis(ts_ms as u64)),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data,
                };
                if !publish_frame(publisher, unit, drop_streak) {
                    return true;
                }
            }
            VideoData::HevcNalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                let base = *base_timestamp.get_or_insert(msg.timestamp);
                let ts_ms = msg.timestamp.wrapping_sub(base);
                let pts_ms = (ts_ms as i64)
                    .saturating_add(composition_time as i64)
                    .max(0) as u32;
                let data = if is_keyframe {
                    flv::avcc_to_annexb(&data, video_seq_header.as_deref())
                } else {
                    flv::avcc_to_annexb(&data, None)
                };

                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id: 0,
                    codec: Codec::H265,
                    pts: Duration::from_millis(pts_ms as u64),
                    dts: Some(Duration::from_millis(ts_ms as u64)),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data,
                };
                if !publish_frame(publisher, unit, drop_streak) {
                    return true;
                }
            }
            VideoData::Vp9SequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "vp9", "RTMP video sequence header");
                let codec = Codec::VP9;
                *video_seq_header = Some(data.clone());
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(0, data);
                }
                *video_codec = Some(codec);
                *has_video = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    Some(codec),
                    true,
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
            VideoData::Av1SequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "av1", "RTMP video sequence header");
                let codec = Codec::AV1;
                *video_seq_header = Some(data.clone());
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(0, data);
                }
                *video_codec = Some(codec);
                *has_video = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    Some(codec),
                    true,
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
            VideoData::Vp9Nalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                let codec = Codec::VP9;
                let base = *base_timestamp.get_or_insert(msg.timestamp);
                let ts_ms = msg.timestamp.wrapping_sub(base);
                let pts_ms = (ts_ms as i64)
                    .saturating_add(composition_time as i64)
                    .max(0) as u32;
                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id: 0,
                    codec,
                    pts: Duration::from_millis(pts_ms as u64),
                    dts: Some(Duration::from_millis(ts_ms as u64)),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data,
                };
                if !publish_frame(publisher, unit, drop_streak) {
                    return true;
                }
            }
            VideoData::Av1Nalu {
                data,
                is_keyframe,
                composition_time,
            } => {
                let codec = Codec::AV1;
                let base = *base_timestamp.get_or_insert(msg.timestamp);
                let ts_ms = msg.timestamp.wrapping_sub(base);
                let pts_ms = (ts_ms as i64)
                    .saturating_add(composition_time as i64)
                    .max(0) as u32;
                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id: 0,
                    codec,
                    pts: Duration::from_millis(pts_ms as u64),
                    dts: Some(Duration::from_millis(ts_ms as u64)),
                    rtp_timestamp: ts_ms.wrapping_mul(90),
                    is_keyframe,
                    data,
                };
                if !publish_frame(publisher, unit, drop_streak) {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) fn handle_audio_message(msg: &RtmpMessage, mut state: &mut SessionState) -> bool {
    if let SessionState::Publishing {
        publisher,
        mount_handle,
        stream_name,
        audio_seq_header,
        video_codec,
        has_audio,
        has_video,
        width,
        height,
        frame_rate,
        audio_sample_rate,
        audio_channels,
        audio_codec,
        video_seq_header,
        base_timestamp,
        drop_streak,
        ..
    } = &mut state
        && let Some(audio_data) = flv::parse_audio_tag(&msg.payload)
    {
        match audio_data {
            AudioData::AacSequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "aac", "RTMP audio sequence header");
                *audio_seq_header = Some(data.clone());
                *audio_codec = Some(Codec::AAC);
                if let Some((rate, channels)) = aac_audio_config(&data) {
                    *audio_sample_rate = Some(rate);
                    *audio_channels = Some(channels);
                }
                let track_id: u8 = if *has_video { 1 } else { 0 };
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(track_id, data);
                }
                *has_audio = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    *video_codec,
                    *has_video,
                    true,
                    *width,
                    *height,
                    *frame_rate,
                    *audio_sample_rate,
                    *audio_channels,
                    *audio_codec,
                    video_seq_header.as_deref(),
                );
            }
            AudioData::AacRaw(data) => {
                audio_codec.get_or_insert(Codec::AAC);
                let base = *base_timestamp.get_or_insert(msg.timestamp);
                let ts_ms = msg.timestamp.wrapping_sub(base);
                let track_id: u8 = if *has_video { 1 } else { 0 };

                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id,
                    codec: Codec::AAC,
                    pts: Duration::from_millis(ts_ms as u64),
                    dts: None,
                    // 44.1/48/32kHz from ms: use 64-bit
                    // intermediate so 44100/1000 is not
                    // truncated to an integer ×44.
                    rtp_timestamp: ((ts_ms as u64)
                        .saturating_mul(u64::from(audio_sample_rate.unwrap_or(48_000)))
                        .checked_div(1000)
                        .unwrap_or(0)) as u32,
                    is_keyframe: true,
                    data,
                };
                if !publish_frame(publisher, unit, drop_streak) {
                    return true;
                }
            }
            AudioData::OpusSequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "opus", "RTMP audio sequence header");
                *audio_seq_header = Some(data.clone());
                *audio_codec = Some(Codec::OPUS);
                *audio_sample_rate = Some(48_000);
                // OpusHead: 8-byte magic, version, channel count.
                if data.len() >= 10 && data.get(..8) == Some(b"OpusHead".as_slice()) {
                    *audio_channels = Some(data.get(9).copied().unwrap_or(1).max(1));
                } else {
                    *audio_channels = Some(2);
                }
                let track_id: u8 = if *has_video { 1 } else { 0 };
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(track_id, data);
                }
                *has_audio = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    *video_codec,
                    *has_video,
                    true,
                    *width,
                    *height,
                    *frame_rate,
                    *audio_sample_rate,
                    *audio_channels,
                    *audio_codec,
                    video_seq_header.as_deref(),
                );
            }
            AudioData::OpusRaw(data) => {
                audio_codec.get_or_insert(Codec::OPUS);
                let sample_rate = audio_sample_rate.unwrap_or(48_000);
                *audio_sample_rate = Some(sample_rate);
                let base = *base_timestamp.get_or_insert(msg.timestamp);
                let ts_ms = msg.timestamp.wrapping_sub(base);
                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id: if *has_video { 1 } else { 0 },
                    codec: Codec::OPUS,
                    pts: Duration::from_millis(u64::from(ts_ms)),
                    dts: None,
                    rtp_timestamp: (u64::from(ts_ms)
                        .saturating_mul(u64::from(sample_rate))
                        .checked_div(1_000)
                        .unwrap_or(0)) as u32,
                    is_keyframe: true,
                    data,
                };
                if !publish_frame(publisher, unit, drop_streak) {
                    return true;
                }
            }
            AudioData::Ac3SequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "ac3", "RTMP audio sequence header");
                *audio_seq_header = Some(data.clone());
                *audio_codec = Some(Codec::AC3);
                let fscod = data.first().map(|byte| byte >> 6).unwrap_or(0);
                *audio_sample_rate = Some(match fscod {
                    0 => 48_000,
                    1 => 44_100,
                    2 => 32_000,
                    _ => 48_000,
                });
                let acmod = data.get(1).map(|byte| (byte >> 3) & 0x07).unwrap_or(2);
                let lfe = data.get(1).is_some_and(|byte| byte & 0x04 != 0);
                *audio_channels = Some(rtflow_media::bitstream::ac3_channel_count(acmod, lfe));
                let track_id: u8 = if *has_video { 1 } else { 0 };
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(track_id, data);
                }
                *has_audio = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    *video_codec,
                    *has_video,
                    true,
                    *width,
                    *height,
                    *frame_rate,
                    *audio_sample_rate,
                    *audio_channels,
                    *audio_codec,
                    video_seq_header.as_deref(),
                );
            }
            AudioData::Eac3SequenceHeader(data) => {
                tracing::info!(stream = %stream_name, codec = "eac3", "RTMP audio sequence header");
                *audio_seq_header = Some(data.clone());
                *audio_codec = Some(Codec::EAC3);
                let fscod = data.get(2).map(|byte| byte >> 6).unwrap_or(0);
                *audio_sample_rate = Some(match fscod {
                    0 => 48_000,
                    1 => 44_100,
                    2 => 32_000,
                    _ => 48_000,
                });
                *audio_channels = Some(match data.get(3) {
                    Some(byte) => rtflow_media::bitstream::ac3_channel_count(
                        (byte >> 1) & 0x07,
                        byte & 0x01 != 0,
                    ),
                    None => 2,
                });
                let track_id: u8 = if *has_video { 1 } else { 0 };
                if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                    headers.insert(track_id, data);
                }
                *has_audio = true;
                let _ = commands::sync_description(
                    mount_handle,
                    stream_name,
                    *video_codec,
                    *has_video,
                    true,
                    *width,
                    *height,
                    *frame_rate,
                    *audio_sample_rate,
                    *audio_channels,
                    *audio_codec,
                    video_seq_header.as_deref(),
                );
            }
            AudioData::Ac3Raw {
                data,
                composition_time,
            }
            | AudioData::Eac3Raw {
                data,
                composition_time,
            } => {
                let codec = audio_codec.unwrap_or(Codec::AC3);
                audio_codec.get_or_insert(codec);
                // ffmpeg writes an empty AC-3/E-AC-3 sequence
                // start (FourCC only), so learn the real
                // sample rate and channel count from the
                // first syncframe header and re-sync the
                // mount description when they differ.
                if let Some(info) =
                    rtflow_media::bitstream::ac3_frame_info(&data, codec == Codec::EAC3)
                {
                    let mut changed = false;
                    if *audio_sample_rate != Some(info.sample_rate) {
                        *audio_sample_rate = Some(info.sample_rate);
                        changed = true;
                    }
                    if *audio_channels != Some(info.channels) {
                        *audio_channels = Some(info.channels);
                        changed = true;
                    }
                    // ffmpeg's sequence start carries no dac3/dec3;
                    // synthesize it from this frame so descriptions
                    // (and RTMP re-publishers) carry a real config.
                    if audio_seq_header.as_deref().is_none_or(|seq| seq.is_empty()) {
                        let synthesized = if codec == Codec::EAC3 {
                            rtflow_media::bitstream::eac3_dec3_from_frame(&data)
                        } else {
                            rtflow_media::bitstream::ac3_dac3_from_frame(&data)
                        };
                        if let Some(seq) = synthesized {
                            let seq_bytes = bytes::Bytes::copy_from_slice(&seq);
                            *audio_seq_header = Some(seq_bytes.clone());
                            let audio_track_id: u8 = if *has_video { 1 } else { 0 };
                            if let Ok(mut headers) = mount_handle.mount().rtmp_seq_headers.lock() {
                                headers.insert(audio_track_id, seq_bytes);
                            }
                            changed = true;
                        }
                    }
                    if changed && *has_audio {
                        let _ = commands::sync_description(
                            mount_handle,
                            stream_name,
                            *video_codec,
                            *has_video,
                            true,
                            *width,
                            *height,
                            *frame_rate,
                            *audio_sample_rate,
                            *audio_channels,
                            *audio_codec,
                            video_seq_header.as_deref(),
                        );
                    }
                }
                let sample_rate = audio_sample_rate.unwrap_or(48_000);
                *audio_sample_rate = Some(sample_rate);
                let base = *base_timestamp.get_or_insert(msg.timestamp);
                let ts_ms = msg.timestamp.wrapping_sub(base);
                let pts_ms = i64::from(ts_ms)
                    .saturating_add(i64::from(composition_time))
                    .max(0) as u64;
                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id: if *has_video { 1 } else { 0 },
                    codec,
                    pts: Duration::from_millis(pts_ms),
                    dts: Some(Duration::from_millis(u64::from(ts_ms))),
                    rtp_timestamp: (pts_ms
                        .saturating_mul(u64::from(sample_rate))
                        .checked_div(1000)
                        .unwrap_or(0)) as u32,
                    is_keyframe: true,
                    data,
                };
                if !publish_frame(publisher, unit, drop_streak) {
                    return true;
                }
            }
            AudioData::Mp3 {
                data,
                sample_rate,
                channels,
            } => {
                let ok = publish_g711(
                    Codec::MP3,
                    data,
                    msg.timestamp,
                    publisher,
                    mount_handle,
                    stream_name,
                    *video_codec,
                    *has_video,
                    *width,
                    *height,
                    *frame_rate,
                    audio_seq_header,
                    audio_sample_rate,
                    audio_channels,
                    audio_codec,
                    has_audio,
                    video_seq_header.as_deref(),
                    base_timestamp,
                    drop_streak,
                    sample_rate,
                    channels,
                );
                if !ok {
                    return true;
                }
            }
            AudioData::Pcma(data) | AudioData::Pcmu(data) => {
                let codec = if matches!(msg.payload.first(), Some(first) if (first >> 4) == 7) {
                    Codec::PCMA
                } else {
                    Codec::PCMU
                };
                let ok = publish_g711(
                    codec,
                    data,
                    msg.timestamp,
                    publisher,
                    mount_handle,
                    stream_name,
                    *video_codec,
                    *has_video,
                    *width,
                    *height,
                    *frame_rate,
                    audio_seq_header,
                    audio_sample_rate,
                    audio_channels,
                    audio_codec,
                    has_audio,
                    video_seq_header.as_deref(),
                    base_timestamp,
                    drop_streak,
                    8_000,
                    1,
                );
                if !ok {
                    return true;
                }
            }
        }
    }
    false
}
