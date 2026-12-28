//! Disk-backed HLS VOD generation from `VodSource` (recordings or files).
use super::{
    playlist,
    segmenter::{Segment, Segmenter, SegmenterConfig},
};
use rtflow_http::{Handler, Method, ResponseWriter};
use rtflow_media::vod::VodSource;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::Mutex;

/// One VOD source exposed through HLS.
#[derive(Clone)]
pub struct HlsVodEntry {
    pub id: String,
    pub title: String,
    pub duration: Option<Duration>,
    pub source: Arc<dyn VodSource>,
}

/// VOD generation configuration.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct HlsVodConfig {
    pub segment_duration: Duration,
    pub cache_dir: PathBuf,
}

impl HlsVodConfig {
    /// Create a VOD config with the given segment duration and cache dir.
    pub fn new(segment_duration: Duration, cache_dir: PathBuf) -> Self {
        Self {
            segment_duration,
            cache_dir,
        }
    }
}

/// Bump when the generated fMP4 layout/codec handling changes so existing
/// on-disk VOD caches are regenerated instead of serving stale corrupt data.
const VOD_CACHE_VERSION: u32 = 6;

/// How long a computed source fingerprint is trusted. Long enough to serve a
/// playlist plus its segments without rescanning, short enough that a growing
/// recording is picked up.
const FINGERPRINT_TTL: Duration = Duration::from_secs(2);

/// Caches generated fMP4 files on disk and serializes generation per id.
pub struct HlsVodManager {
    entries: RwLock<HashMap<String, HlsVodEntry>>,
    config: HlsVodConfig,
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Fingerprint of each source with the time it was computed.
    ///
    /// Walking a recording directory costs one `stat` per segment (a day of
    /// 10 s segments is ~8600), and `ensure` used to do that on every request —
    /// including every segment fetch. The value only changes while a recording
    /// is still growing, so a short TTL keeps it fresh.
    fingerprints: std::sync::Mutex<HashMap<String, (std::time::Instant, Option<String>)>>,
    /// Ids whose cache directory was verified (or generated) recently.
    ///
    /// The verification itself stats `index.m3u8` and reads `.fingerprint`
    /// per request; with a playlist plus N segment fetches that is 2 syscalls
    /// per segment. Entries live for the same TTL as the fingerprint and are
    /// dropped whenever the catalog changes.
    validated: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    plays: RwLock<HashMap<String, u64>>,
}

impl HlsVodManager {
    pub fn new(entries: Vec<HlsVodEntry>, config: HlsVodConfig) -> Self {
        Self {
            entries: RwLock::new(
                entries
                    .into_iter()
                    .map(|entry| (entry.id.clone(), entry))
                    .collect(),
            ),
            config,
            locks: Mutex::new(HashMap::new()),
            fingerprints: std::sync::Mutex::new(HashMap::new()),
            validated: std::sync::Mutex::new(HashMap::new()),
            plays: RwLock::new(HashMap::new()),
        }
    }

    /// Remove a generated cache entry so the next request regenerates it
    /// from the (possibly changed) source.
    pub fn invalidate(&self, id: &str) -> rtflow_core::error::Result<bool> {
        if !self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
        {
            return Ok(false);
        }
        self.validated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        let directory = self.config.cache_dir.join(id);
        if directory.is_dir() {
            std::fs::remove_dir_all(directory)?;
        }
        Ok(true)
    }

    /// Snapshot of the current catalog, ordered by id.
    pub fn entries(&self) -> Vec<HlsVodEntry> {
        let mut entries: Vec<HlsVodEntry> = self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        entries.sort_by(|left, right| left.id.cmp(&right.id));
        entries
    }

    pub fn entry(&self, id: &str) -> Option<HlsVodEntry> {
        self.entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
    }

    /// Add or replace an entry. Used by the recording/VOD catalog when new
    /// recordings finish while the server is running.
    pub fn upsert_entry(&self, entry: HlsVodEntry) {
        self.fingerprints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&entry.id);
        self.validated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&entry.id);
        self.entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(entry.id.clone(), entry);
    }

    /// Generated cache size for an entry: `None` when unknown, `Some(0)` when
    /// the VOD exists but has not been generated yet.
    pub fn cache_size(&self, id: &str) -> Option<u64> {
        if !self
            .entries
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
        {
            return None;
        }
        let directory = self.config.cache_dir.join(id);
        if !directory.is_dir() {
            return Some(0);
        }
        let mut total: u64 = 0;
        let mut stack = vec![directory];
        while let Some(current) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(current) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if metadata.is_dir() {
                    stack.push(entry.path());
                } else {
                    total = total.saturating_add(metadata.len());
                }
            }
        }
        Some(total)
    }

    /// Number of playlist/manifest requests served for `id` since registration.
    pub fn play_count(&self, id: &str) -> u64 {
        self.plays
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .copied()
            .unwrap_or(0)
    }

    fn note_play(&self, id: &str) {
        let mut plays = self
            .plays
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = plays.entry(id.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
    }

    pub fn remove_entry(&self, id: &str) -> bool {
        self.plays
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        self.fingerprints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        self.validated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        let removed = self
            .entries
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id)
            .is_some();
        if removed {
            let _ = std::fs::remove_dir_all(self.config.cache_dir.join(id));
        }
        removed
    }

    async fn lock_for(&self, id: &str) -> Arc<Mutex<()>> {
        self.locks
            .lock()
            .await
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Fingerprint of a VOD source, cached for [`FINGERPRINT_TTL`] and
    /// computed on the blocking pool: it stats every segment file in the
    /// recording directory.
    async fn cached_fingerprint(&self, id: &str, source: Arc<dyn VodSource>) -> Option<String> {
        {
            let cached = self
                .fingerprints
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((at, value)) = cached.get(id)
                && at.elapsed() < FINGERPRINT_TTL
            {
                return value.clone();
            }
        }
        let value = tokio::task::spawn_blocking(move || source.fingerprint())
            .await
            .ok()
            .flatten();
        self.fingerprints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.to_owned(), (std::time::Instant::now(), value.clone()));
        value
    }

    /// True when this id's cache directory was verified within the TTL.
    fn is_validated(&self, id: &str) -> bool {
        self.validated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .is_some_and(|at| at.elapsed() < FINGERPRINT_TTL)
    }

    fn mark_validated(&self, id: &str) {
        self.validated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id.to_owned(), std::time::Instant::now());
    }

    pub async fn ensure(&self, id: &str) -> rtflow_core::error::Result<PathBuf> {
        let entry = self
            .entry(id)
            .ok_or_else(|| rtflow_core::error::Error::Rtsp("VOD id not found".into()))?;
        if !valid_vod_id(id) {
            return Err(rtflow_core::error::Error::InvalidConfig(
                "invalid VOD id".into(),
            ));
        }
        let directory = self.config.cache_dir.join(id);
        if self.is_validated(id) {
            return Ok(directory);
        }
        let fingerprint = self.cached_fingerprint(id, entry.source.clone()).await;
        let cache_valid = |directory: &Path| {
            if !directory.join("index.m3u8").is_file() {
                return false;
            }
            match fingerprint.as_deref() {
                Some(expected) => std::fs::read_to_string(directory.join(".fingerprint"))
                    .is_ok_and(|stored| stored == format!("{VOD_CACHE_VERSION}:{expected}")),
                None => true,
            }
        };
        if cache_valid(&directory) {
            self.mark_validated(id);
            return Ok(directory);
        }
        let lock = self.lock_for(id).await;
        let _guard = lock.lock().await;
        if cache_valid(&directory) {
            self.mark_validated(id);
            return Ok(directory);
        }
        let cleanup = directory.clone();
        tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&cleanup) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        })
        .await
        .map_err(|error| {
            rtflow_core::error::Error::Media(format!("VOD cleanup worker failed: {error}"))
        })??;
        let temporary = self.config.cache_dir.join(format!(".tmp-{id}"));
        let source = entry.source.clone();
        let config = self.config.clone();
        let label = entry.title.clone();
        let target = directory.clone();
        let temporary_for_cleanup = temporary.clone();
        tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(&temporary_for_cleanup);
            if let Err(error) = generate(source, &label, &config, &temporary_for_cleanup) {
                let _ = std::fs::remove_dir_all(&temporary_for_cleanup);
                return Err(error);
            }
            if let Some(fingerprint) = fingerprint {
                let _ = std::fs::write(
                    temporary_for_cleanup.join(".fingerprint"),
                    format!("{VOD_CACHE_VERSION}:{fingerprint}"),
                );
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if let Err(error) = std::fs::rename(&temporary_for_cleanup, &target) {
                let _ = std::fs::remove_dir_all(&temporary_for_cleanup);
                return Err(error.into());
            }
            Ok::<(), rtflow_core::error::Error>(())
        })
        .await
        .map_err(|error| {
            rtflow_core::error::Error::Media(format!("VOD worker failed: {error}"))
        })??;
        self.mark_validated(id);
        Ok(directory)
    }

    async fn playlist(&self, id: &str) -> rtflow_core::error::Result<String> {
        let directory = self.ensure(id).await?;
        self.note_play(id);
        Ok(tokio::fs::read_to_string(directory.join("index.m3u8")).await?)
    }

    async fn file(&self, id: &str, name: &str) -> rtflow_core::error::Result<Option<Vec<u8>>> {
        let directory = self.ensure(id).await?;
        let path = directory.join(name);
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(tokio::fs::read(path).await?))
    }
}

fn valid_vod_id(id: &str) -> bool {
    !id.is_empty()
        && id.split("/").all(|segment| {
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && !segment.starts_with(".")
                && segment.chars().all(|c| !c.is_control() && c as u32 != 92)
        })
}

fn generate(
    source: Arc<dyn VodSource>,
    title: &str,
    config: &HlsVodConfig,
    directory: &Path,
) -> rtflow_core::error::Result<()> {
    std::fs::create_dir_all(directory)?;
    let mut description = source.description().clone();
    let subtitle_tracks: Vec<rtflow_media::TrackDescription> = description
        .tracks
        .iter()
        .filter(|track| track.kind == rtflow_media::MediaKind::Subtitle)
        .cloned()
        .collect();
    // The fMP4 fallback cannot carry codecs MSE rejects (e.g. G.711); filter
    // up front so a fallback init segment is packable.
    let dropped = super::retain_hls_playable(&mut description);
    if dropped > 0 {
        tracing::warn!(
            title,
            dropped,
            "HLS VOD: filtered tracks unsupported by fMP4"
        );
    }
    tracing::info!(
        title,
        tracks = description.tracks.len(),
        segment_ms = config.segment_duration.as_millis() as u64,
        "HLS VOD generation started"
    );
    let mut demuxer = source.open()?;
    // MPEG-TS is the most interoperable HLS container (Firefox MSE rejects
    // this project's fMP4 init/sample layout). Fall back to fMP4 when the
    // description has no codec configuration for the TS pipeline.
    let mut segmenter = Segmenter::new_mpegts(
        SegmenterConfig {
            segment_duration: config.segment_duration,
            lookback_count: 1,
        },
        &description,
    );
    let mut segments = segmenter.subscribe();
    let mut completed = Vec::new();
    while let Some(sample) = demuxer.next_sample()? {
        segmenter.push(sample.unit);
        while let Ok(segment) = segments.try_recv() {
            completed.push(segment);
        }
    }
    segmenter.flush();
    while let Ok(segment) = segments.try_recv() {
        completed.push(segment);
    }
    tracing::info!(
        title,
        segments = completed.len(),
        "HLS VOD generation finished"
    );
    if completed.is_empty() {
        return Err(rtflow_core::error::Error::Media(format!(
            "VOD {title} produced no segments"
        )));
    }
    let mpeg_ts = completed
        .first()
        .is_some_and(|segment| segment.format == crate::segmenter::SegmentFormat::MpegTs);
    if !mpeg_ts {
        let init = completed
            .first()
            .map(|segment| segment.init.clone())
            .unwrap_or_default();
        std::fs::write(directory.join("init.m4s"), &init)?;
    }
    let extension = if mpeg_ts { "ts" } else { "m4s" };
    for segment in &completed {
        std::fs::write(
            directory.join(format!("{}.{extension}", segment.sequence)),
            &segment.data,
        )?;
    }
    let playlist_segments: Vec<Segment> = completed
        .into_iter()
        .map(|mut segment| {
            segment.data = bytes::Bytes::new();
            segment
        })
        .collect();
    // Give every regeneration a new URI token: a browser that cached an old
    // (possibly corrupt) init/segment under the same name must fetch the new
    // files instead of reusing them.
    let token = format!(
        "v={VOD_CACHE_VERSION}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let body = playlist::write_vod_playlist_at_q(&playlist_segments, "", &token);
    let mut renditions: Vec<String> = Vec::new();
    for (index, track) in subtitle_tracks.iter().enumerate() {
        if let Some(vtt) = rtflow_media::vod::collect_webvtt(source.as_ref(), track.id)? {
            let name = if index == 0 {
                "subtitles.vtt".to_owned()
            } else {
                format!("subtitles{index}.vtt")
            };
            std::fs::write(directory.join(&name), vtt)?;
            renditions.push(name);
        }
    }
    if renditions.is_empty() {
        std::fs::write(directory.join("index.m3u8"), body)?;
    } else {
        std::fs::write(directory.join("media.m3u8"), body)?;
        let mut master = String::from(
            "#EXTM3U
#EXT-X-VERSION:6
",
        );
        for (index, name) in renditions.iter().enumerate() {
            master.push_str(&format!(
                "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Subtitles {}\",DEFAULT={},AUTOSELECT=YES,URI=\"{}\"
",
                index.saturating_add(1),
                if index == 0 { "YES" } else { "NO" },
                name
            ));
        }
        master.push_str(
            "#EXT-X-STREAM-INF:BANDWIDTH=0,SUBTITLES=\"subs\"
media.m3u8
",
        );
        std::fs::write(directory.join("index.m3u8"), master)?;
    }
    Ok(())
}

fn parse(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/vod/")?;
    if let Some(id) = rest.strip_suffix("/index.m3u8") {
        return Some((id, "playlist"));
    }
    if let Some(id) = rest.strip_suffix("/init.m4s") {
        return Some((id, "init"));
    }
    let (id, file) = rest.rsplit_once('/')?;
    if file.ends_with(".vtt") {
        return Some((id, "subtitle"));
    }
    if file.ends_with(".m4s") || file.ends_with(".ts") {
        return Some((id, "segment"));
    }
    None
}

fn byte_range(header: Option<&str>, length: usize) -> Option<(usize, usize)> {
    let value = header?.strip_prefix("bytes=")?;
    let (start, end) = value.split_once('-')?;
    if start.is_empty() {
        // Suffix form: bytes=-N asks for the last N bytes.
        let suffix = end.parse::<usize>().ok()?.min(length);
        let start = length.checked_sub(suffix)?;
        return (suffix > 0).then_some((start, length.saturating_sub(1)));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        length.checked_sub(1)?
    } else {
        end.parse::<usize>().ok()?.min(length.checked_sub(1)?)
    };
    (start <= end && start < length).then_some((start, end))
}

/// Handler for `/vod/{id}/index.m3u8`, `/init.m4s`, `/{seq}.m4s`.
pub fn create_hls_vod_handler(manager: Arc<HlsVodManager>) -> Handler {
    Arc::new(move |req, mut writer| {
        let manager = manager.clone();
        Box::pin(async move {
            let Some((id, kind)) = parse(&req.path).map(|(id, kind)| (id.to_owned(), kind)) else {
                writer.write_body(404, "text/plain", b"Not Found").await?;
                return Ok(writer);
            };
            if manager.entry(&id).is_none() {
                writer
                    .write_body(404, "text/plain", b"VOD not found")
                    .await?;
                return Ok(writer);
            }
            let head = req.method == Method::Head;
            match kind {
                "playlist" => match manager.playlist(&id).await {
                    Ok(body) => {
                        let length = body.len().to_string();
                        writer
                            .write_headers(
                                200,
                                &[
                                    ("Content-Type", "application/vnd.apple.mpegurl"),
                                    ("Content-Length", length.as_str()),
                                    ("Cache-Control", "no-store"),
                                    ("Access-Control-Allow-Origin", "*"),
                                    ("Connection", "close"),
                                ],
                            )
                            .await?;
                        if !head {
                            writer.write_raw(body.as_bytes()).await?;
                            writer.flush().await?;
                        }
                        Ok(writer)
                    }
                    Err(error) => {
                        tracing::warn!(%error, %id, "HLS VOD generation failed");
                        writer
                            .write_body(500, "text/plain", b"VOD generation failed")
                            .await?;
                        Ok(writer)
                    }
                },
                "init" | "segment" | "subtitle" => {
                    let name = if kind == "init" {
                        "init.m4s".to_owned()
                    } else {
                        req.path.rsplit('/').next().unwrap_or("").to_owned()
                    };
                    match manager.file(&id, &name).await {
                        Ok(Some(body)) => {
                            let content_type = if kind == "init" {
                                "video/mp4"
                            } else if kind == "subtitle" {
                                "text/vtt"
                            } else if name.ends_with(".ts") {
                                "video/mp2t"
                            } else {
                                "video/iso.segment"
                            };
                            let range = byte_range(req.header("range"), body.len());
                            let (status, slice_start, slice_end) = match range {
                                Some((start, end)) => (206, start, end.saturating_add(1)),
                                None => (200, 0, body.len()),
                            };
                            let length = slice_end.saturating_sub(slice_start).to_string();
                            let content_range = format!(
                                "bytes {slice_start}-{}/{body_len}",
                                slice_end.saturating_sub(1),
                                body_len = body.len()
                            );
                            let mut headers = vec![
                                ("Content-Type", content_type),
                                ("Content-Length", length.as_str()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                                ("Accept-Ranges", "bytes"),
                                ("Connection", "close"),
                            ];
                            if status == 206 {
                                headers.push(("Content-Range", content_range.as_str()));
                            }
                            writer.write_headers(status, &headers).await?;
                            if !head && let Some(bytes) = body.get(slice_start..slice_end) {
                                writer.write_raw(bytes).await?;
                            }
                            writer.flush().await?;
                            Ok(writer)
                        }
                        Ok(None) => {
                            writer.write_body(404, "text/plain", b"Not Found").await?;
                            Ok(writer)
                        }
                        Err(error) => {
                            tracing::warn!(%error, %id, "HLS VOD file failed");
                            writer.write_body(500, "text/plain", b"VOD failed").await?;
                            Ok(writer)
                        }
                    }
                }
                _ => {
                    writer.write_body(404, "text/plain", b"Not Found").await?;
                    Ok(writer)
                }
            }
        })
    })
}

#[allow(dead_code)]
fn _keep_handler_import(_: ResponseWriter<tokio::net::tcp::OwnedWriteHalf>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_range_supports_suffix_and_open_ended() {
        assert_eq!(byte_range(Some("bytes=-10"), 100), Some((90, 99)));
        assert_eq!(byte_range(Some("bytes=10-"), 100), Some((10, 99)));
        assert_eq!(byte_range(Some("bytes=10-19"), 100), Some((10, 19)));
        assert_eq!(byte_range(Some("bytes=-0"), 100), None);
        assert_eq!(byte_range(Some("bytes=200-"), 100), None);
    }

    /// The source fingerprint (one `stat` per segment) must not be recomputed
    /// for every playlist/segment request.
    #[tokio::test]
    async fn fingerprint_is_cached_between_requests() {
        use rtflow_media::MediaDescription;
        use rtflow_media::demux::Demuxer;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingSource {
            scans: Arc<AtomicUsize>,
            description: MediaDescription,
        }

        impl VodSource for CountingSource {
            fn description(&self) -> &MediaDescription {
                &self.description
            }

            fn open(&self) -> rtflow_core::error::Result<Box<dyn Demuxer>> {
                Err(rtflow_core::error::Error::Unsupported("test".into()))
            }

            fn fingerprint(&self) -> Option<String> {
                self.scans.fetch_add(1, Ordering::Relaxed);
                Some("test-fingerprint".to_owned())
            }
        }

        let scans = Arc::new(AtomicUsize::new(0));
        let source: Arc<dyn VodSource> = Arc::new(CountingSource {
            scans: scans.clone(),
            description: MediaDescription::new("test", Vec::new()),
        });
        let manager = HlsVodManager::new(
            Vec::new(),
            HlsVodConfig {
                segment_duration: Duration::from_secs(1),
                cache_dir: std::env::temp_dir(),
            },
        );
        let first = manager.cached_fingerprint("vod", source.clone()).await;
        let second = manager.cached_fingerprint("vod", source).await;
        assert_eq!(first, second);
        assert_eq!(
            scans.load(Ordering::Relaxed),
            1,
            "the second lookup within the TTL must not rescan the source"
        );
    }
}
