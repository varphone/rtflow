use super::segmenter::{Segment, SubtitleCue};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn asset_uri(asset_prefix: &str, asset: &str, query: &str) -> String {
    let prefix = asset_prefix.trim_end_matches('/');
    let base = if prefix.is_empty() {
        asset.to_owned()
    } else {
        format!("{prefix}/{asset}")
    };
    if query.is_empty() {
        base
    } else {
        format!("{base}?{query}")
    }
}

/// Generate a live HLS M3U8 playlist.
pub fn write_live_playlist(segments: &[Segment], target_duration: Duration) -> String {
    write_live_playlist_at(segments, target_duration, "")
}

/// Generate a live playlist whose init and media URIs are rooted at `asset_prefix`.
pub fn write_live_playlist_at(
    segments: &[Segment],
    target_duration: Duration,
    asset_prefix: &str,
) -> String {
    write_live_playlist_at_q(segments, target_duration, asset_prefix, "")
}

/// Like [`write_live_playlist_at`], with a query suffix appended to every
/// embedded URI (e.g. `?token=...` for token-protected deployments).
pub fn write_live_playlist_at_q(
    segments: &[Segment],
    target_duration: Duration,
    asset_prefix: &str,
    query: &str,
) -> String {
    write_live_playlist_at_q_pdt(segments, target_duration, asset_prefix, query, None)
}

/// Like [`write_live_playlist_at_q`], with wall-clock `EXT-X-PROGRAM-DATE-TIME`
/// anchored at `program_date_time` (the first segment's wall clock).
pub fn write_live_playlist_at_q_pdt(
    segments: &[Segment],
    target_duration: Duration,
    asset_prefix: &str,
    query: &str,
    program_date_time: Option<SystemTime>,
) -> String {
    if segments.is_empty() {
        // A valid but empty playlist: players poll it until segments
        // appear (an empty 200 body would be rejected by strict parsers).
        return String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n");
    }

    let target_secs = segments
        .iter()
        .map(|segment| segment.duration.as_secs_f64().ceil() as u64)
        .max()
        .unwrap_or(1)
        .max(target_duration.as_secs_f64().ceil() as u64)
        .max(1);
    let mut playlist = String::with_capacity(512);

    playlist.push_str("#EXTM3U\n");
    playlist.push_str("#EXT-X-VERSION:7\n");
    playlist.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
    playlist.push_str(&format!("#EXT-X-TARGETDURATION:{}\n", target_secs));
    playlist.push_str("#EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES\n");

    // Media sequence is the sequence number of the first segment
    if let Some(first) = segments.first() {
        playlist.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{}\n", first.sequence));
    }

    let discontinuity_sequence = segments
        .iter()
        .find_map(|segment| segment.discontinuity_sequence)
        .unwrap_or(0);
    playlist.push_str(&format!(
        "#EXT-X-DISCONTINUITY-SEQUENCE:{discontinuity_sequence}\n"
    ));
    let mpeg_ts = segments
        .first()
        .is_some_and(|segment| segment.format == crate::segmenter::SegmentFormat::MpegTs);
    if !mpeg_ts {
        playlist.push_str(&format!(
            "#EXT-X-MAP:URI=\"{}\"\n",
            asset_uri(asset_prefix, "init.m4s", query)
        ));
    }

    for segment in segments {
        if segment.discontinuity {
            playlist.push_str("#EXT-X-DISCONTINUITY\n");
        }
        if mpeg_ts && let Some(base) = program_date_time {
            playlist.push_str(&format!(
                "#EXT-X-PROGRAM-DATE-TIME:{}\n",
                format_pdt(base.checked_add(segment.timestamp).unwrap_or(base))
            ));
        }
        let duration = segment.duration.as_secs_f64();
        playlist.push_str(&format!("#EXTINF:{:.3},\n", duration));
        let extension = if mpeg_ts { "ts" } else { "m4s" };
        playlist.push_str(&format!(
            "{}\n",
            asset_uri(
                asset_prefix,
                &format!("{}.{}", segment.sequence, extension),
                query
            )
        ));
    }

    playlist
}

fn vtt_timestamp(value: Duration) -> String {
    let total_ms = value.as_millis();
    let hours = total_ms / 3_600_000;
    let mins = (total_ms / 60_000) % 60;
    let secs = (total_ms / 1_000) % 60;
    let ms = total_ms % 1_000;
    format!("{hours:02}:{mins:02}:{secs:02}.{ms:03}")
}

/// One live WebVTT segment for `cues`, timestamp-mapped onto the media
/// timeline at `segment_start` (90 kHz MPEGTS ticks).
pub fn write_webvtt_segment(cues: &[SubtitleCue], segment_start: Duration) -> String {
    let mut out = String::from(
        "WEBVTT
",
    );
    let mpegts = segment_start.as_millis().saturating_mul(90);
    out.push_str(&format!(
        "X-TIMESTAMP-MAP=LOCAL:00:00.000,MPEGTS:{mpegts}

"
    ));
    for cue in cues {
        let start = cue.start.saturating_sub(segment_start);
        let end = cue.end.saturating_sub(segment_start).max(start);
        if end <= start {
            continue;
        }
        out.push_str(&format!(
            "{} --> {}
",
            vtt_timestamp(start),
            vtt_timestamp(end)
        ));
        out.push_str(&cue.text.replace("-->", "- ->"));
        out.push_str(
            "

",
        );
    }
    out
}

/// Rolling live subtitle playlist over the retained media segments.
pub fn write_live_subtitle_playlist(segments: &[Segment], query: &str) -> String {
    let mut playlist = String::from(
        "#EXTM3U
#EXT-X-VERSION:3
",
    );
    let target_secs = segments
        .iter()
        .map(|segment| segment.duration.as_secs_f64().ceil() as u64)
        .max()
        .unwrap_or(1)
        .max(1);
    playlist.push_str(&format!(
        "#EXT-X-TARGETDURATION:{target_secs}
"
    ));
    if let Some(first) = segments.first() {
        playlist.push_str(&format!(
            "#EXT-X-MEDIA-SEQUENCE:{}
",
            first.sequence
        ));
    }
    for segment in segments {
        playlist.push_str(&format!(
            "#EXTINF:{:.3},
",
            segment.duration.as_secs_f64()
        ));
        playlist.push_str(&format!(
            "{}
",
            asset_uri("", &format!("subs-{}.vtt", segment.sequence), query)
        ));
    }
    playlist
}

/// Generate a VOD HLS M3U8 playlist (with EXT-X-ENDLIST).
pub fn write_vod_playlist(segments: &[Segment]) -> String {
    write_vod_playlist_at(segments, "")
}

/// Generate a VOD playlist whose init and media URIs are rooted at `asset_prefix`.
pub fn write_vod_playlist_at(segments: &[Segment], asset_prefix: &str) -> String {
    write_vod_playlist_at_q(segments, asset_prefix, "")
}

/// Like [`write_vod_playlist_at`], with a query suffix on every URI.
pub fn write_vod_playlist_at_q(segments: &[Segment], asset_prefix: &str, query: &str) -> String {
    if segments.is_empty() {
        return String::new();
    }

    let max_duration = segments
        .iter()
        .map(|s| s.duration.as_secs_f64().ceil() as u64)
        .max()
        .unwrap_or(1)
        .max(1);

    let mut playlist = String::with_capacity(512);

    playlist.push_str("#EXTM3U\n");
    playlist.push_str("#EXT-X-VERSION:7\n");
    playlist.push_str("#EXT-X-INDEPENDENT-SEGMENTS\n");
    playlist.push_str(&format!("#EXT-X-TARGETDURATION:{}\n", max_duration));
    playlist.push_str("#EXT-X-MEDIA-SEQUENCE:0\n");
    playlist.push_str("#EXT-X-PLAYLIST-TYPE:VOD\n");
    let mpeg_ts = segments
        .first()
        .is_some_and(|segment| segment.format == crate::segmenter::SegmentFormat::MpegTs);
    if !mpeg_ts {
        playlist.push_str(&format!(
            "#EXT-X-MAP:URI=\"{}\"\n",
            asset_uri(asset_prefix, "init.m4s", query)
        ));
    }

    for segment in segments {
        if segment.discontinuity {
            playlist.push_str("#EXT-X-DISCONTINUITY\n");
        }
        let duration = segment.duration.as_secs_f64();
        playlist.push_str(&format!("#EXTINF:{:.3},\n", duration));
        let extension = if mpeg_ts { "ts" } else { "m4s" };
        playlist.push_str(&format!(
            "{}\n",
            asset_uri(
                asset_prefix,
                &format!("{}.{}", segment.sequence, extension),
                query
            )
        ));
    }

    playlist.push_str("#EXT-X-ENDLIST\n");
    playlist
}

/// RFC 3339 UTC with milliseconds (HLS `EXT-X-PROGRAM-DATE-TIME`).
fn format_pdt(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let millis = since.subsec_millis();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch.saturating_add(719_468);
    let era = (if z >= 0 { z } else { z.saturating_sub(146_096) })
        .checked_div(146_097)
        .unwrap_or(0);
    let doe = z.saturating_sub(era.saturating_mul(146_097));
    let yoe = doe
        .saturating_sub(doe.checked_div(1_460).unwrap_or(0))
        .saturating_add(doe.checked_div(36_524).unwrap_or(0))
        .saturating_sub(doe.checked_div(146_096).unwrap_or(0))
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
    (
        if m <= 2 { y.saturating_add(1) } else { y },
        m as u32,
        d as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn make_segment(sequence: u64, duration_ms: u64) -> Segment {
        Segment {
            sequence,
            duration: Duration::from_millis(duration_ms),
            init: Bytes::new(),
            data: Bytes::new(),
            starts_with_keyframe: true,
            discontinuity: false,
            discontinuity_sequence: None,
            timestamp: Duration::from_millis(sequence.saturating_mul(2000)),
            format: crate::segmenter::SegmentFormat::Fmp4,
            subtitles: Vec::new(),
            events: Vec::new(),
        }
    }

    #[test]
    fn live_playlist_format() {
        let segments = vec![
            make_segment(0, 2000),
            make_segment(1, 2500),
            make_segment(2, 2000),
        ];
        let playlist = write_live_playlist(&segments, Duration::from_secs(3));

        assert!(playlist.starts_with("#EXTM3U"));
        assert!(playlist.contains("#EXT-X-VERSION:7"));
        assert!(playlist.contains("#EXT-X-TARGETDURATION:3"));
        assert!(playlist.contains("#EXT-X-MEDIA-SEQUENCE:0"));
        assert!(playlist.contains("#EXT-X-MAP:URI=\"init.m4s\""));
        assert!(playlist.contains("#EXTINF:2.000,"));
        assert!(playlist.contains("#EXTINF:2.500,"));
        assert!(playlist.contains("0.m4s"));
        assert!(playlist.contains("2.m4s"));
        assert!(!playlist.contains("#EXT-X-ENDLIST"));
    }

    #[test]
    fn vod_playlist_format() {
        let segments = vec![make_segment(0, 2000), make_segment(1, 2000)];
        let playlist = write_vod_playlist(&segments);

        assert!(playlist.contains("#EXT-X-PLAYLIST-TYPE:VOD"));
        assert!(playlist.contains("#EXT-X-ENDLIST"));
        assert!(playlist.contains("#EXT-X-MEDIA-SEQUENCE:0"));
    }

    #[test]
    fn empty_playlist() {
        // An empty window still yields a valid (header-only) playlist so
        // strict parsers do not reject the response.
        let playlist = write_live_playlist(&[], Duration::from_secs(2));
        assert!(playlist.starts_with("#EXTM3U"));
        assert!(!playlist.is_empty());
    }

    #[test]
    fn live_playlist_sliding_window() {
        // Simulate sliding window with high sequence numbers
        let segments = vec![
            make_segment(100, 2000),
            make_segment(101, 2000),
            make_segment(102, 2000),
        ];
        let playlist = write_live_playlist(&segments, Duration::from_secs(2));

        assert!(playlist.contains("#EXT-X-MEDIA-SEQUENCE:100"));
        assert!(playlist.contains("100.m4s"));
        assert!(playlist.contains("102.m4s"));
    }
}
