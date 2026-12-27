//! Video-on-demand source abstraction.
//!
//! A [`VodSource`] opens an independent [`Demuxer`] per playback session, which
//! is what `MountConfig::Vod` needs. The trait lives with the media types so
//! the mount registry does not have to depend on the storage implementation.

use super::{MediaDescription, demux::Demuxer};
use rtflow_core::error::Result;

/// Factory for per-session VOD playback cursors.
pub trait VodSource: Send + Sync + 'static {
    fn description(&self) -> &MediaDescription;
    fn open(&self) -> Result<Box<dyn Demuxer>>;

    /// Stable fingerprint of the source contents (mtime/size, catalog
    /// generation). `None` keeps the existing cache forever; sources that can
    /// change should return a value so the HLS cache is regenerated.
    fn fingerprint(&self) -> Option<String> {
        None
    }
}

impl std::fmt::Debug for dyn VodSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("VodSource")
    }
}

/// Collect one subtitle track from `source` as a WebVTT document.
/// Returns `None` when the track carries no non-empty cues. Cues are
/// clamped so each ends at or before the next cue starts.
pub fn collect_webvtt(source: &dyn VodSource, track_id: u8) -> Result<Option<String>> {
    let mut demuxer = source.open()?;
    let mut cues: Vec<(std::time::Duration, std::time::Duration, String)> = Vec::new();
    while let Some(sample) = demuxer.next_sample()? {
        if sample.unit.track_id != track_id {
            continue;
        }
        let text = String::from_utf8_lossy(&sample.unit.data).trim().to_owned();
        if text.is_empty() {
            continue;
        }
        let start = sample.unit.pts;
        let end = sample
            .duration
            .map(|duration| start.saturating_add(duration))
            .unwrap_or_else(|| start.saturating_add(std::time::Duration::from_secs(2)));
        cues.push((start, end, text));
    }
    if cues.is_empty() {
        return Ok(None);
    }
    cues.sort_by_key(|cue| cue.0);
    for index in 0..cues.len().saturating_sub(1) {
        let next_start = cues.get(index.saturating_add(1)).map(|cue| cue.0);
        if let (Some(slot), Some(next_start)) = (cues.get_mut(index), next_start)
            && slot.1 > next_start
        {
            slot.1 = next_start;
        }
    }
    let mut out = String::from(
        "WEBVTT

",
    );
    for (start, end, text) in &cues {
        out.push_str(&format!(
            "{} --> {}
{}",
            fmt_vtt_time(*start),
            fmt_vtt_time(*end),
            text.replace("-->", "➔")
        ));
        out.push_str(
            "

",
        );
    }
    Ok(Some(out))
}

fn fmt_vtt_time(duration: std::time::Duration) -> String {
    let ms = duration.as_millis();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}
