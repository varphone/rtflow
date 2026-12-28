//! DASH HTTP handlers for MPD, init segment, and media segments.
use super::mpd::{self, MpdConfig};
use rtflow_core::error::Result;
use rtflow_hls::segment_ring::SegmentRing;
use rtflow_http::{HttpRequest, ResponseWriter};
use rtflow_media::{MediaDescription, TrackDescription};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::SystemTime;
use tokio::io::AsyncWrite;

/// Shared state for the DASH MPD handler, tracking the fixed availability
/// start time (wall-clock instant of the first segment).
pub struct DashState {
    /// Incremented on hot reconfiguration so init/segment URLs get a new
    /// cache-busting query token.
    generation: std::sync::atomic::AtomicU64,
    /// Seconds since UNIX epoch when the first segment was produced.
    /// Stored as AtomicI64 so it can be set once from the segmenter task.
    availability_epoch_secs: AtomicI64,
    /// The raw segment timestamp (microseconds) of the very first segment produced.
    /// Used as the base for computing absolute SegmentTimeline `t` values.
    base_timestamp_micros: AtomicI64,
    /// Timeline offset added to media timestamps after a publisher reconnect.
    timeline_offset_micros: AtomicI64,
    /// The actual H.264 codec string derived from the SPS (e.g., "avc1.640028").
    codec_string: std::sync::RwLock<Option<String>>,
    /// Video dimensions (width, height) parsed from the init segment's avcC/hvcC.
    video_dimensions: std::sync::RwLock<Option<(u16, u16)>>,
}

impl Default for DashState {
    fn default() -> Self {
        Self::new()
    }
}

impl DashState {
    pub fn new() -> Self {
        Self {
            generation: std::sync::atomic::AtomicU64::new(0),
            availability_epoch_secs: AtomicI64::new(0),
            base_timestamp_micros: AtomicI64::new(-1),
            timeline_offset_micros: AtomicI64::new(0),
            codec_string: std::sync::RwLock::new(None),
            video_dimensions: std::sync::RwLock::new(None),
        }
    }

    /// Bump the manifest/init cache token after a hot reconfiguration.
    pub fn bump_generation(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Current cache-busting generation (0 before any reconfiguration).
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Record the availability start instant (called once on first segment).
    pub fn set_availability_start(&self, time: SystemTime) {
        let secs = time
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        self.availability_epoch_secs.store(secs, Ordering::Release);
    }

    /// Get the fixed availability start time.
    pub fn availability_start(&self) -> SystemTime {
        let secs = self.availability_epoch_secs.load(Ordering::Acquire);
        SystemTime::UNIX_EPOCH
            .checked_add(std::time::Duration::from_secs(secs as u64))
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }

    /// Record the base timestamp (first segment's PTS) for timeline calculation.
    pub fn set_base_timestamp(&self, ts: std::time::Duration) {
        let micros = ts.as_micros() as i64;
        self.base_timestamp_micros.store(micros, Ordering::Release);
    }

    /// Get the base timestamp. Returns None if not yet set.
    pub fn base_timestamp(&self) -> Option<std::time::Duration> {
        let micros = self.base_timestamp_micros.load(Ordering::Acquire);
        if micros < 0 {
            None
        } else {
            Some(std::time::Duration::from_micros(micros as u64))
        }
    }

    /// Set the actual codec string derived from the init segment.
    pub fn set_codec_string(&self, value: String) {
        *self
            .codec_string
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value);
    }

    /// Get the actual codec string, or None if not yet determined.
    pub fn codec_string(&self) -> Option<String> {
        self.codec_string
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Set the video dimensions parsed from the init segment.
    pub fn set_video_dimensions(&self, width: u16, height: u16) {
        *self
            .video_dimensions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((width, height));
    }

    /// Get the video dimensions, or None if not yet determined.
    pub fn video_dimensions(&self) -> Option<(u16, u16)> {
        *self
            .video_dimensions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Add a timeline offset for segments produced after a reconnect.
    pub fn set_timeline_offset(&self, offset: std::time::Duration) {
        self.timeline_offset_micros.store(
            offset.as_micros().min(i64::MAX as u128) as i64,
            Ordering::Release,
        );
    }

    pub fn timeline_offset(&self) -> std::time::Duration {
        std::time::Duration::from_micros(
            self.timeline_offset_micros.load(Ordering::Acquire).max(0) as u64
        )
    }

    /// Reset presentation state: a new availability start, timeline origin,
    /// offset and codec metadata. Used when the init segment changes.
    pub fn reset_timeline(&self) {
        self.availability_epoch_secs.store(0, Ordering::Release);
        self.base_timestamp_micros.store(-1, Ordering::Release);
        self.timeline_offset_micros.store(0, Ordering::Release);
        *self
            .codec_string
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        *self
            .video_dimensions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// Serialize a parsed query map back into `k=v&k2=v2` form (used to
/// propagate auth tokens from the manifest request into segment URLs).
fn serialize_query(query: &std::collections::HashMap<String, String>) -> String {
    let mut parts: Vec<String> = query
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    parts.sort();
    parts.join("&")
}

/// One video or audio track's sliding window.
pub struct DashTrackRing {
    pub id: u8,
    /// Track metadata, updated on hot reconfiguration while the handler is
    /// already serving requests.
    pub track: Arc<std::sync::RwLock<TrackDescription>>,
    pub ring: Arc<SegmentRing>,
}

/// The rings exposed by a DASH handler set.
pub struct DashRings {
    pub video: Vec<DashTrackRing>,
    pub audio: Vec<DashTrackRing>,
}

/// Track selected by an init/segment request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DashTrackSelector {
    /// `None` means the first audio track (legacy `audio-N.m4s` names).
    Audio(Option<u8>),
    /// `None` means the first video track (legacy `video-N.m4s` names).
    Video(Option<u8>),
    /// WebVTT subtitle segment (`subs-N.vtt`) rendered from the cue
    /// list attached to video segment N.
    Subtitle,
}

/// Serve the DASH MPD manifest.
pub async fn serve_mpd<W: AsyncWrite + Unpin>(
    mut req: HttpRequest,
    mut writer: ResponseWriter<W>,
    rings: &DashRings,
    description: &MediaDescription,
    config: &MpdConfig,
    state: &DashState,
) -> Result<ResponseWriter<W>> {
    if state.generation() > 0 {
        req.query
            .insert("g".to_string(), state.generation().to_string());
    }
    // Clone the small descriptors instead of holding !Send std RwLock guards
    // across the response awaits.
    let video_descs: Vec<TrackDescription> = rings
        .video
        .iter()
        .map(|track| {
            track
                .track
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        })
        .collect();
    let audio_descs: Vec<TrackDescription> = rings
        .audio
        .iter()
        .map(|track| {
            track
                .track
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        })
        .collect();
    let mut video_segments = Vec::with_capacity(rings.video.len());
    for track in &rings.video {
        let segments = track.ring.snapshot();
        if segments.is_empty() {
            writer
                .write_body(
                    503,
                    "application/dash+xml",
                    b"<MPD/>\n<!-- No segments available yet -->",
                )
                .await?;
            return Ok(writer);
        }
        video_segments.push(segments);
    }
    let mut audio_segments = Vec::with_capacity(rings.audio.len());
    for track in &rings.audio {
        let segments = track.ring.snapshot();
        if segments.is_empty() {
            writer
                .write_body(
                    503,
                    "application/dash+xml",
                    b"<MPD/>\n<!-- No segments available yet -->",
                )
                .await?;
            return Ok(writer);
        }
        audio_segments.push(segments);
    }
    let videos: Vec<mpd::MpdVideoTrack<'_>> = rings
        .video
        .iter()
        .zip(&video_segments)
        .zip(&video_descs)
        .map(|((track, segments), track_desc)| {
            let codec = segments.first().and_then(|segment| {
                crate::extract_h264_codec_string(&segment.init)
                    .or_else(|| crate::extract_h265_codec_string(&segment.init))
            });
            let dimensions = segments
                .first()
                .and_then(|segment| crate::extract_video_dimensions(&segment.init));
            mpd::MpdVideoTrack {
                id: track.id,
                track: track_desc,
                segments,
                codec,
                dimensions,
            }
        })
        .collect();
    let audios: Vec<mpd::MpdAudioTrack<'_>> = rings
        .audio
        .iter()
        .zip(&audio_segments)
        .zip(&audio_descs)
        .map(|((track, segments), track_desc)| mpd::MpdAudioTrack {
            id: track.id,
            track: track_desc,
            segments,
        })
        .collect();

    // Propagate the request query (e.g. ?token=...) into embedded segment
    // URLs so token-protected deployments do not break on segment fetches.
    let query = serialize_query(&req.query);
    let body = mpd::generate_mpd_q(
        &videos,
        &audios,
        description,
        config,
        state.availability_start(),
        state.base_timestamp().unwrap_or_default(),
        &query,
    );

    let content_length = body.len().to_string();
    let headers = [
        ("Content-Type", "application/dash+xml"),
        ("Content-Length", content_length.as_str()),
        ("Cache-Control", "no-cache, no-store, must-revalidate"),
        ("Access-Control-Allow-Origin", "*"),
        ("Access-Control-Allow-Methods", "GET, OPTIONS"),
        ("Connection", "close"),
    ];
    writer.write_headers(200, &headers).await?;
    writer.write_raw(body.as_bytes()).await?;
    writer.flush().await?;
    Ok(writer)
}

/// Serve the DASH init segment (ftyp + moov).
pub async fn serve_init_segment<W: AsyncWrite + Unpin>(
    req: HttpRequest,
    mut writer: ResponseWriter<W>,
    rings: &DashRings,
) -> Result<ResponseWriter<W>> {
    let file = req.path.rsplit('/').next().unwrap_or("");
    let is_audio = file.starts_with("audio-");
    let audio_id = file
        .strip_prefix("audio-")
        .and_then(|rest| rest.strip_suffix("-init.mp4"))
        .and_then(|id| id.parse::<u8>().ok());
    let video_id = file
        .strip_prefix("video-")
        .and_then(|rest| rest.strip_suffix("-init.mp4"))
        .and_then(|id| id.parse::<u8>().ok());
    let ring = if is_audio {
        audio_id
            .and_then(|id| rings.audio.iter().find(|track| track.id == id))
            .or_else(|| rings.audio.first())
            .map(|track| &track.ring)
    } else if let Some(id) = video_id {
        rings
            .video
            .iter()
            .find(|track| track.id == id)
            .map(|track| &track.ring)
    } else {
        rings.video.first().map(|track| &track.ring)
    };
    let Some(ring) = ring else {
        writer.write_body(404, "text/plain", b"not found").await?;
        return Ok(writer);
    };
    let content_type = if is_audio { "audio/mp4" } else { "video/mp4" };
    let init = match ring.latest_init() {
        Some(i) => i,
        None => {
            writer
                .write_body(404, "text/plain", b"No init segment available")
                .await?;
            return Ok(writer);
        }
    };

    // ETag based on content hash (init segment is immutable)
    let etag = format!("\"init-{}\"", simple_hash(&init));

    // Check If-None-Match
    if let Some(inm) = req.header("if-none-match")
        && inm == etag
    {
        writer
            .write_headers(304, &[("ETag", etag.as_str())])
            .await?;
        writer.flush().await?;
        return Ok(writer);
    }

    let content_length = init.len().to_string();
    let headers = [
        ("Content-Type", content_type),
        ("Content-Length", content_length.as_str()),
        ("Cache-Control", "public, max-age=86400, immutable"),
        ("ETag", etag.as_str()),
        ("Access-Control-Allow-Origin", "*"),
        ("Connection", "close"),
    ];
    writer.write_headers(200, &headers).await?;
    writer.write_raw(&init).await?;
    writer.flush().await?;
    Ok(writer)
}

/// Serve a DASH media segment (moof + mdat).
pub async fn serve_segment<W: AsyncWrite + Unpin>(
    req: HttpRequest,
    mut writer: ResponseWriter<W>,
    rings: &DashRings,
    sequence: u64,
    selector: DashTrackSelector,
) -> Result<ResponseWriter<W>> {
    if matches!(selector, DashTrackSelector::Subtitle) {
        let Some(segment) = rings
            .video
            .first()
            .and_then(|track| track.ring.get(sequence))
        else {
            writer.write_body(404, "text/plain", b"not found").await?;
            return Ok(writer);
        };
        let segment_start = segment.timestamp.saturating_sub(segment.duration);
        let body = rtflow_hls::playlist::write_webvtt_segment(&segment.subtitles, segment_start);
        writer.write_body(200, "text/vtt", body.as_bytes()).await?;
        return Ok(writer);
    }
    let is_audio = matches!(selector, DashTrackSelector::Audio(_));
    let ring = match selector {
        DashTrackSelector::Audio(Some(id)) => rings
            .audio
            .iter()
            .find(|track| track.id == id)
            .map(|track| &track.ring),
        DashTrackSelector::Audio(None) => rings.audio.first().map(|track| &track.ring),
        DashTrackSelector::Video(Some(id)) => rings
            .video
            .iter()
            .find(|track| track.id == id)
            .map(|track| &track.ring),
        DashTrackSelector::Video(None) => rings.video.first().map(|track| &track.ring),
        DashTrackSelector::Subtitle => None,
    };
    let Some(ring) = ring else {
        writer.write_body(404, "text/plain", b"not found").await?;
        return Ok(writer);
    };
    let content_type = if is_audio {
        "audio/iso.segment"
    } else {
        "video/iso.segment"
    };
    let segment = match ring.get(sequence) {
        Some(s) => s,
        None => {
            // DASH-IF recommended error response
            writer
                .write_body(404, "text/plain", b"Segment not found in sliding window")
                .await?;
            return Ok(writer);
        }
    };

    // ETag based on sequence number (segments are immutable)
    let etag = format!("\"seg-{sequence}\"");

    // Check If-None-Match
    if let Some(inm) = req.header("if-none-match")
        && inm == etag
    {
        writer
            .write_headers(304, &[("ETag", etag.as_str())])
            .await?;
        writer.flush().await?;
        return Ok(writer);
    }

    let content_length = segment.data.len().to_string();
    let headers = [
        ("Content-Type", content_type),
        ("Content-Length", content_length.as_str()),
        ("Cache-Control", "public, max-age=3600, immutable"),
        ("ETag", etag.as_str()),
        ("Access-Control-Allow-Origin", "*"),
        ("Connection", "close"),
    ];
    writer.write_headers(200, &headers).await?;
    writer.write_raw(&segment.data).await?;
    writer.flush().await?;
    Ok(writer)
}

/// Simple hash for ETag generation (FNV-1a).
fn simple_hash(data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in data {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
