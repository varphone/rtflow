//! MPEG-DASH MPD (Media Presentation Description) XML generation.
//!
//! Generates dynamic (live) MPD documents using SegmentTemplate with $Number$
//! substitution, conforming to the DASH-IF IOP live profile.
use rtflow_hls::segmenter::Segment;
use rtflow_media::MediaDescription;
#[cfg(test)]
use rtflow_media::MediaKind;
use std::time::{Duration, SystemTime};

/// DASH MPD configuration.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MpdConfig {
    /// Minimum buffer time suggested to clients.
    pub min_buffer_time: Duration,
    /// Time shift buffer depth (sliding window duration).
    pub time_shift_buffer_depth: Duration,
    /// Segment duration (for SegmentTemplate@duration).
    pub segment_duration: Duration,
    /// Fallback timescale for SegmentTemplate when a track has no clock rate.
    pub timescale: u32,
    /// Suggested presentation delay (live edge offset).
    pub suggested_presentation_delay: Option<Duration>,
    /// Optional HTTP ISO-8601 time source for `UTCTiming`.
    pub utc_timing_url: Option<String>,
}

impl MpdConfig {
    pub fn validate(&self) -> rtflow_core::error::Result<()> {
        if self.segment_duration.is_zero() {
            return Err(rtflow_core::error::Error::Limit(
                "DASH MPD segment duration",
            ));
        }
        if self.timescale == 0 {
            return Err(rtflow_core::error::Error::Limit("DASH MPD timescale"));
        }
        if self.min_buffer_time.is_zero() {
            return Err(rtflow_core::error::Error::Limit("DASH MPD min buffer"));
        }
        if self.time_shift_buffer_depth.is_zero() {
            return Err(rtflow_core::error::Error::Limit(
                "DASH MPD time shift buffer",
            ));
        }
        if self
            .suggested_presentation_delay
            .is_some_and(|delay| delay.is_zero())
        {
            return Err(rtflow_core::error::Error::Limit(
                "DASH MPD suggested presentation delay",
            ));
        }
        Ok(())
    }
}

impl Default for MpdConfig {
    fn default() -> Self {
        Self {
            min_buffer_time: Duration::from_secs(2),
            time_shift_buffer_depth: Duration::from_secs(10),
            segment_duration: Duration::from_secs(2),
            timescale: rtflow_media::clock::VIDEO_CLOCK_RATE,
            suggested_presentation_delay: None,
            utc_timing_url: None,
        }
    }
}

/// One video rendition in the DASH MPD.
///
/// `id` is the source track id used in the segment URLs; `codec` and
/// `dimensions` are derived from the track's init segment when available.
pub struct MpdVideoTrack<'a> {
    pub id: u8,
    pub track: &'a rtflow_media::TrackDescription,
    pub segments: &'a [Segment],
    pub codec: Option<String>,
    pub dimensions: Option<(u16, u16)>,
}
/// One audio rendition in the DASH MPD.
pub struct MpdAudioTrack<'a> {
    pub id: u8,
    pub track: &'a rtflow_media::TrackDescription,
    pub segments: &'a [Segment],
}

/// Generate a dynamic MPD XML document.
///
/// HLS and DASH share the HLS segmenter's fMP4 implementation, but DASH
/// packages each track independently (like SRS): one AdaptationSet per track,
/// `video-init.mp4`/`audio-init.mp4` and `video-N.m4s`/`audio-N.m4s`.
/// Segment URLs are relative to the MPD URL so the same manifest works at
/// `/dash/{mount}/...` and behind a reverse proxy.
#[allow(clippy::too_many_arguments)]
pub fn generate_mpd(
    video: &[MpdVideoTrack<'_>],
    audio: &[MpdAudioTrack<'_>],
    description: &MediaDescription,
    config: &MpdConfig,
    availability_start: SystemTime,
    base_timestamp: Duration,
) -> String {
    generate_mpd_q(
        video,
        audio,
        description,
        config,
        availability_start,
        base_timestamp,
        "",
    )
}

/// Query-suffixed variant of [`generate_mpd`] (e.g. `?token=...`).
#[allow(clippy::too_many_arguments)]
pub fn generate_mpd_q(
    video: &[MpdVideoTrack<'_>],
    audio: &[MpdAudioTrack<'_>],
    description: &MediaDescription,
    config: &MpdConfig,
    availability_start: SystemTime,
    base_timestamp: Duration,
    query: &str,
) -> String {
    let mut xml = String::with_capacity(4096);

    let effective_start = if availability_start == SystemTime::UNIX_EPOCH {
        SystemTime::now()
    } else {
        availability_start
    };
    let ast_duration = effective_start
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let availability_start_str = iso8601_from_duration(ast_duration);

    let now_duration = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let publish_time = iso8601_from_duration(now_duration);

    let suggested_delay = config.suggested_presentation_delay.unwrap_or(
        config
            .segment_duration
            .checked_mul(3)
            .unwrap_or(config.segment_duration),
    );
    let max_segment_duration = video
        .iter()
        .flat_map(|track| track.segments.iter())
        .chain(audio.iter().flat_map(|track| track.segments.iter()))
        .map(|segment| segment.duration)
        .max()
        .unwrap_or(config.segment_duration);

    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!(
        "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" \
         type=\"dynamic\" \
         profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" \
         minBufferTime=\"{}\" \
         timeShiftBufferDepth=\"{}\" \
         suggestedPresentationDelay=\"{}\" \
         maximumSegmentDuration=\"{}\" \
         minimumUpdatePeriod=\"{}\" \
         availabilityStartTime=\"{}\" \
         publishTime=\"{}\">\n",
        format_duration(config.min_buffer_time),
        format_duration(config.time_shift_buffer_depth),
        format_duration(suggested_delay),
        format_duration(max_segment_duration),
        format_duration(config.segment_duration),
        availability_start_str,
        publish_time,
    ));

    xml.push_str("  <Period id=\"0\" start=\"PT0S\">\n");
    let suffix = query_suffix(query);

    if !video.is_empty() {
        push_video_adaptation_set(&mut xml, video, config, base_timestamp, &suffix);
    }
    if !audio.is_empty() {
        push_audio_adaptation_sets(&mut xml, audio, config, base_timestamp, &suffix);
    }
    if !video.is_empty()
        && description
            .tracks
            .iter()
            .any(|track| track.kind == rtflow_media::MediaKind::Subtitle)
    {
        push_subtitle_adaptation_set(&mut xml, video, config, base_timestamp, &suffix);
    }

    xml.push_str("  </Period>\n");
    if let Some(url) = &config.utc_timing_url {
        xml.push_str(&format!(
            "  <UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:http-iso:2014\" value=\"{url}\"/>\n"
        ));
    } else {
        xml.push_str(&format!(
            "  <UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:direct:2014\" value=\"{publish_time}\"/>\n"
        ));
    }
    xml.push_str("</MPD>\n");
    xml
}

/// Generate a static MPD for DASH VOD.
#[allow(clippy::too_many_arguments)]
pub fn generate_static_mpd(
    video: &[MpdVideoTrack<'_>],
    audio: &[MpdAudioTrack<'_>],
    _description: &MediaDescription,
    config: &MpdConfig,
    duration: Duration,
    query: &str,
) -> String {
    let mut xml = String::with_capacity(4096);
    let duration = if duration.is_zero() {
        video
            .iter()
            .flat_map(|track| track.segments.iter())
            .chain(audio.iter().flat_map(|track| track.segments.iter()))
            .map(|segment| segment.timestamp.saturating_add(segment.duration))
            .max()
            .unwrap_or_default()
    } else {
        duration
    };
    let suffix = query_suffix(query);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!(
        "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" minBufferTime=\"{}\" mediaPresentationDuration=\"{}\" >\n",
        format_duration(config.min_buffer_time),
        format_duration(duration)
    ));
    xml.push_str(&format!(
        "  <Period id=\"0\" start=\"PT0S\" duration=\"{}\">\n",
        format_duration(duration)
    ));
    if !video.is_empty() {
        push_video_adaptation_set(&mut xml, video, config, Duration::ZERO, &suffix);
    }
    if !audio.is_empty() {
        push_audio_adaptation_sets(&mut xml, audio, config, Duration::ZERO, &suffix);
    }
    xml.push_str("  </Period>\n");
    xml.push_str("</MPD>\n");
    xml
}

/// Push one video AdaptationSet containing one Representation per rendition.
fn push_video_adaptation_set(
    xml: &mut String,
    video: &[MpdVideoTrack<'_>],
    config: &MpdConfig,
    base_timestamp: Duration,
    suffix: &str,
) {
    if video.is_empty() {
        return;
    }
    // With multiple independent renditions their segment boundaries are not
    // guaranteed to be aligned; do not claim alignment in the MPD.
    let alignment = if video.len() > 1 { "false" } else { "true" };
    xml.push_str(&format!(
        "    <AdaptationSet mimeType=\"video/mp4\" segmentAlignment=\"{alignment}\" startWithSAP=\"1\">\n"
    ));
    for rendition in video {
        let segments = rendition.segments;
        if segments.is_empty() {
            continue;
        }
        let track = rendition.track;
        let timescale = if track.clock_rate > 0 {
            track.clock_rate
        } else {
            config.timescale
        };
        let start_number = segments
            .first()
            .map(|segment| segment.sequence)
            .unwrap_or(0);
        let codecs_owned: String;
        let codecs = match rendition.codec.as_deref() {
            Some(codec) => codec,
            None => {
                codecs_owned = video_codec_string(track);
                &codecs_owned
            }
        };
        let (width, height) = rendition
            .dimensions
            .map(|(width, height)| (width as u32, height as u32))
            .unwrap_or_else(|| (track.width.unwrap_or(1920), track.height.unwrap_or(1080)));
        let frame_rate = video_frame_rate(segments, timescale)
            .or(track.frame_rate)
            .map(|(numerator, denominator)| format!("{numerator}/{denominator}"))
            .unwrap_or_else(|| "30".to_string());
        let bandwidth = estimated_bandwidth(segments, true);
        let id = rendition.id;

        xml.push_str(&format!(
            "      <Representation id=\"video-{id}\" bandwidth=\"{bandwidth}\" codecs=\"{codecs}\" width=\"{width}\" height=\"{height}\" frameRate=\"{frame_rate}\">\n"
        ));
        xml.push_str(&format!(
            "        <SegmentTemplate timescale=\"{timescale}\" startNumber=\"{start_number}\" initialization=\"video-{id}-init.mp4{suffix}\" media=\"video-{id}-$Number$.m4s{suffix}\">\n"
        ));
        push_timeline(xml, segments, base_timestamp, timescale);
        xml.push_str("        </SegmentTemplate>\n");
        xml.push_str("      </Representation>\n");
    }
    xml.push_str("    </AdaptationSet>\n");
}

fn push_audio_adaptation_sets(
    xml: &mut String,
    audio: &[MpdAudioTrack<'_>],
    config: &MpdConfig,
    base_timestamp: Duration,
    suffix: &str,
) {
    let multiple = audio.len() > 1;
    for rendition in audio {
        let segments = rendition.segments;
        if segments.is_empty() {
            continue;
        }
        let track = rendition.track;
        let timescale = if track.clock_rate > 0 {
            track.clock_rate
        } else {
            config.timescale
        };
        let start_number = segments
            .first()
            .map(|segment| segment.sequence)
            .unwrap_or(0);
        let codecs = audio_codec_string(track.codec);
        let bandwidth = estimated_bandwidth(segments, false);
        let channels = track.channels.unwrap_or(2);
        let id = rendition.id;
        let prefix = if multiple {
            format!("audio-{id}")
        } else {
            "audio".to_string()
        };
        let representation_id = if multiple {
            format!("audio-{id}")
        } else {
            "audio".to_string()
        };

        xml.push_str(
            "    <AdaptationSet mimeType=\"audio/mp4\" segmentAlignment=\"true\" startWithSAP=\"1\">\n",
        );
        xml.push_str(&format!(
            "      <Representation id=\"{representation_id}\" bandwidth=\"{bandwidth}\" codecs=\"{codecs}\" audioSamplingRate=\"{}\">\n",
            track.clock_rate
        ));
        xml.push_str(&format!(
            "        <AudioChannelConfiguration schemeIdUri=\"urn:mpeg:dash:23003:3:audio_channel_configuration:2011\" value=\"{channels}\"/>\n"
        ));
        xml.push_str(&format!(
            "        <SegmentTemplate timescale=\"{timescale}\" startNumber=\"{start_number}\" initialization=\"{prefix}-init.mp4{suffix}\" media=\"{prefix}-$Number$.m4s{suffix}\">\n"
        ));
        push_timeline(xml, segments, base_timestamp, timescale);
        xml.push_str("        </SegmentTemplate>\n");
        xml.push_str("      </Representation>\n");
        xml.push_str("    </AdaptationSet>\n");
    }
}

/// Live WebVTT subtitle AdaptationSet mirroring the (first) video
/// rendition's SegmentTimeline; $Number$ aligns with video segment
/// sequence numbers because cues attach to those segments.
fn push_subtitle_adaptation_set(
    xml: &mut String,
    video: &[MpdVideoTrack<'_>],
    config: &MpdConfig,
    base_timestamp: Duration,
    suffix: &str,
) {
    let Some(rendition) = video.first() else {
        return;
    };
    let segments = rendition.segments;
    if segments.is_empty() {
        return;
    }
    let track = rendition.track;
    let timescale = if track.clock_rate > 0 {
        track.clock_rate
    } else {
        config.timescale
    };
    let start_number = segments
        .first()
        .map(|segment| segment.sequence)
        .unwrap_or(0);
    xml.push_str(
        "    <AdaptationSet mimeType=\"text/vtt\" lang=\"und\" segmentAlignment=\"true\">
",
    );
    xml.push_str(
        "      <Representation id=\"subs\" bandwidth=\"0\">
",
    );
    xml.push_str(&format!(
        "        <SegmentTemplate timescale=\"{timescale}\" startNumber=\"{start_number}\" media=\"subs-$Number$.vtt{suffix}\">
"
    ));
    push_timeline(xml, segments, base_timestamp, timescale);
    xml.push_str(
        "        </SegmentTemplate>
",
    );
    xml.push_str(
        "      </Representation>
",
    );
    xml.push_str(
        "    </AdaptationSet>
",
    );
}

fn push_timeline(xml: &mut String, segments: &[Segment], base_timestamp: Duration, timescale: u32) {
    xml.push_str("          <SegmentTimeline>\n");
    for segment in segments {
        let relative_ts = segment.timestamp.saturating_sub(base_timestamp);
        let t_ticks = duration_to_ticks(relative_ts, timescale);
        let d_ticks = duration_to_ticks(segment.duration, timescale).max(1);
        xml.push_str(&format!(
            "            <S t=\"{t_ticks}\" d=\"{d_ticks}\"/>\n"
        ));
    }
    xml.push_str("          </SegmentTimeline>\n");
}

fn query_suffix(query: &str) -> String {
    if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    }
}

/// Estimate average video frame rate from the `trun` sample durations in
/// fMP4 media segments. Falls back to the track description when the data is
/// unavailable or not fMP4.
fn video_frame_rate(segments: &[Segment], timescale: u32) -> Option<(u32, u32)> {
    if timescale == 0 {
        return None;
    }
    let mut samples: u64 = 0;
    let mut duration_ticks: u64 = 0;
    for segment in segments {
        let Some((count, ticks)) = trun_stats(&segment.data) else {
            continue;
        };
        samples = samples.saturating_add(count as u64);
        duration_ticks = duration_ticks.saturating_add(ticks);
    }
    if samples == 0 || duration_ticks == 0 {
        return None;
    }
    let fps = samples as f64 * f64::from(timescale) / duration_ticks as f64;
    if !(1.0..=240.0).contains(&fps) {
        return None;
    }
    Some((fps.round() as u32, 1))
}

/// Sum sample count and sample durations over all `trun` boxes in an fMP4
/// media segment.
fn trun_stats(data: &[u8]) -> Option<(u32, u64)> {
    let mut count = 0u32;
    let mut ticks = 0u64;
    let mut offset = 0usize;
    while offset.saturating_add(16) <= data.len() {
        let Some(position) = data
            .get(offset..)
            .and_then(|rest| rest.windows(4).position(|window| window == b"trun"))
        else {
            break;
        };
        let type_pos = offset.saturating_add(position);
        let box_start = type_pos.checked_sub(4)?;
        let size = u32::from_be_bytes(
            data.get(box_start..box_start.saturating_add(4))?
                .try_into()
                .ok()?,
        ) as usize;
        let box_end = box_start.checked_add(size)?;
        if size < 16 || box_end > data.len() {
            offset = type_pos.saturating_add(4);
            continue;
        }
        let flags = u32::from_be_bytes(
            data.get(type_pos.saturating_add(4)..type_pos.saturating_add(8))?
                .try_into()
                .ok()?,
        );
        let sample_count = u32::from_be_bytes(
            data.get(type_pos.saturating_add(8)..type_pos.saturating_add(12))?
                .try_into()
                .ok()?,
        );
        let sample_duration = flags & 0x000100 != 0;
        let sample_size = flags & 0x000200 != 0;
        let sample_flags = flags & 0x000400 != 0;
        let sample_cts = flags & 0x000800 != 0;
        let _data_offset = flags & 0x000001 != 0;
        // run data starts right after the optional data_offset field, which
        // occupies the 4 bytes immediately after sample_count.
        let mut cursor = type_pos.saturating_add(16);
        let mut sample_ticks = 0u64;
        for _ in 0..sample_count {
            if cursor.saturating_add(4) > box_end {
                return None;
            }
            if sample_duration {
                sample_ticks = sample_ticks.saturating_add(u64::from(u32::from_be_bytes(
                    data.get(cursor..cursor.saturating_add(4))?
                        .try_into()
                        .ok()?,
                )));
                cursor = cursor.saturating_add(4);
            }
            if sample_size {
                cursor = cursor.saturating_add(4);
            }
            if sample_flags {
                cursor = cursor.saturating_add(4);
            }
            if sample_cts {
                cursor = cursor.saturating_add(4);
            }
            if cursor > box_end {
                return None;
            }
        }
        count = count.saturating_add(sample_count);
        ticks = ticks.saturating_add(sample_ticks);
        offset = box_end;
    }
    (count > 0).then_some((count, ticks))
}

fn estimated_bandwidth(segments: &[Segment], video: bool) -> u64 {
    let bytes: u64 = segments
        .iter()
        .map(|segment| segment.data.len() as u64)
        .sum();
    let seconds: f64 = segments
        .iter()
        .map(|segment| segment.duration.as_secs_f64())
        .sum();
    if bytes == 0 || seconds <= 0.0 {
        return if video { 2_000_000 } else { 128_000 };
    }
    ((bytes as f64 * 8.0 / seconds).ceil() as u64).max(1)
}

/// Convert a Duration to ticks at the given timescale.
fn duration_to_ticks(d: Duration, timescale: u32) -> u64 {
    rtflow_media::clock::duration_to_ticks(d, timescale)
}

fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let frac = d.subsec_millis();
    format!("PT{}.{:03}S", secs, frac)
}

/// Format current time as ISO 8601 UTC.
#[allow(dead_code)]
fn iso8601_now() -> String {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    iso8601_from_duration(now)
}

/// Format a duration since epoch as ISO 8601 UTC.
fn iso8601_from_duration(d: Duration) -> String {
    let total_secs = d.as_secs();
    let days = total_secs / 86400;
    let time_secs = total_secs % 86400;
    let hours = time_secs / 3600;
    let minutes = (time_secs % 3600) / 60;
    let seconds = time_secs % 60;

    // Days since 1970-01-01 -> approximate Y/M/D
    let (year, month, day) = days_to_ymd(days);

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hours, minutes, seconds
    )
}

/// Convert days since epoch to (year, month, day).
fn days_to_ymd(days: u64) -> (u64, u64, u64) {
    // Algorithm from http://howardhinnant.github.io/date_algorithms.html
    let z = days.saturating_add(719468);
    let era = z.checked_div(146097).unwrap_or(0);
    let doe = z.saturating_sub(era.saturating_mul(146097));
    let yoe = doe
        .saturating_sub(doe.checked_div(1460).unwrap_or(0))
        .saturating_add(doe.checked_div(36524).unwrap_or(0))
        .saturating_sub(doe.checked_div(146096).unwrap_or(0))
        .checked_div(365)
        .unwrap_or(0);
    let y = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe.saturating_sub(
        yoe.saturating_mul(365)
            .saturating_add(yoe.checked_div(4).unwrap_or(0))
            .saturating_sub(yoe.checked_div(100).unwrap_or(0)),
    );
    let mp = doy
        .saturating_mul(5)
        .saturating_add(2)
        .checked_div(153)
        .unwrap_or(0);
    let d = doy
        .saturating_sub(
            mp.saturating_mul(153)
                .saturating_add(2)
                .checked_div(5)
                .unwrap_or(0),
        )
        .saturating_add(1);
    let m = if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    };
    let y = if m <= 2 { y.saturating_add(1) } else { y };
    (y, m, d)
}

fn fmtp_param<'a>(track: &'a rtflow_media::TrackDescription, key: &str) -> Option<&'a str> {
    track.fmtp.as_deref().and_then(|fmtp| {
        fmtp.split(';').find_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            (name.trim() == key).then_some(value.trim())
        })
    })
}

fn video_codec_string(track: &rtflow_media::TrackDescription) -> String {
    match track.codec {
        rtflow_media::Codec::H264 => match fmtp_param(track, "profile-level-id") {
            Some(profile) if profile.len() >= 6 => format!("avc1.{profile}"),
            _ => "avc1.42E01E".to_string(),
        },
        // fMP4 sample entry is hvc1 (parameter sets in-band), so the codecs
        // string must match: hev1 would make Chrome/Safari reject the
        // stream as mislabeled.
        rtflow_media::Codec::H265 => "hvc1.1.6.L93.B0".to_string(),
        rtflow_media::Codec::Vp8 => "vp08.00.00.00".to_string(),
        rtflow_media::Codec::Vp9 => {
            let profile = fmtp_param(track, "profile-id").unwrap_or("0");
            let level = fmtp_param(track, "level-idx").unwrap_or("10");
            format!("vp09.{profile}.00.{level}.08")
        }
        rtflow_media::Codec::Av1 => {
            let profile = fmtp_param(track, "profile").unwrap_or("0");
            let tier = fmtp_param(track, "tier").unwrap_or("0");
            let level = fmtp_param(track, "level-idx").unwrap_or("00");
            format!("av01.{profile}.{tier}{level}.08")
        }
        _ => "avc1.42E01E".to_string(),
    }
}

fn audio_codec_string(codec: rtflow_media::Codec) -> &'static str {
    match codec {
        rtflow_media::Codec::Aac => "mp4a.40.2",
        rtflow_media::Codec::Opus => "opus",
        // RFC 6381 audio object types for G.711.
        rtflow_media::Codec::Pcma => "alaw",
        rtflow_media::Codec::Pcmu => "ulaw",
        rtflow_media::Codec::Ac3 => "ac-3",
        rtflow_media::Codec::Eac3 => "ec-3",
        _ => "mp4a.40.2",
    }
}

#[cfg(test)]
mod tests;
