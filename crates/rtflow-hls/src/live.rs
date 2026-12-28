//! Registry-backed HLS live endpoints for dynamic mounts (notably RTMP
//! publishers that create their mount after startup).
use super::{
    HlsConfig, handler,
    segment_ring::SegmentRing,
    segmenter::{Segmenter, SegmenterConfig, keyframe_fmtp, video_layout},
};
use rtflow_http::Handler;
use rtflow_mount::{FrameRecvError, MountHandle, MountRegistry};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

struct Channel {
    ring: Arc<SegmentRing>,
    /// `Some(generation)` while exactly one segmenter owns this channel.
    /// Never start a second segmenter for the same mount: two segmenters
    /// have independent sequence counters and interleave 114/115/116/115
    /// into one playlist.
    active: Arc<Mutex<Option<u64>>>,
    next_generation: AtomicU64,
    /// Next media sequence. Preserved across segmenter restarts so the
    /// playlist's EXT-X-MEDIA-SEQUENCE never goes backwards.
    next_sequence: Arc<AtomicU64>,
    /// Cache-busting token for init/segments. A server restart or segmenter
    /// restart must not reuse the previous run's browser-cached init.m4s.
    generation: Mutex<String>,
    /// Wall-clock start of the current segmenter generation, used for
    /// `EXT-X-PROGRAM-DATE-TIME`.
    started_at: Mutex<std::time::SystemTime>,
}

/// Per-registry HLS live manager. One segmenter/channel per mount.
pub struct HlsLiveManager {
    registry: Arc<MountRegistry>,
    config: HlsConfig,
    channels: Mutex<HashMap<String, Arc<Channel>>>,
}

impl HlsLiveManager {
    pub fn new(registry: Arc<MountRegistry>, config: HlsConfig) -> Self {
        Self {
            registry,
            config,
            channels: Mutex::new(HashMap::new()),
        }
    }

    fn channel(&self, mount: &MountHandle) -> Arc<Channel> {
        let key = mount.path().to_owned();
        self.channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Channel {
                    ring: Arc::new(SegmentRing::with_retention(
                        self.config.segment_count,
                        self.config.segment_count.saturating_mul(3),
                    )),
                    active: Arc::new(Mutex::new(None)),
                    next_generation: AtomicU64::new(0),
                    next_sequence: Arc::new(AtomicU64::new(0)),
                    generation: Mutex::new(format!(
                        "{:x}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    )),
                    started_at: Mutex::new(std::time::SystemTime::now()),
                })
            })
            .clone()
    }

    fn ensure_started(&self, mount: &MountHandle, channel: &Arc<Channel>) {
        let mut active = channel
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.is_some() {
            return;
        }
        let description = mount.description();
        if description.tracks.is_empty() {
            return;
        }
        let generation = channel
            .next_generation
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        *channel
            .started_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = std::time::SystemTime::now();
        *active = Some(generation);
        *channel
            .generation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = format!(
            "{generation}-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        tracing::info!(
            mount = %mount.path(),
            tracks = description.tracks.len(),
            segment_ms = self.config.segment_duration.as_millis() as u64,
            window = self.config.segment_count,
            generation,
            "HLS live segmenter started"
        );
        let ring = channel.ring.clone();
        let next_sequence = channel.next_sequence.clone();
        let channel = channel.clone();
        let mount = mount.clone();
        let cancel = mount.cancellation_token();
        let task_mount = mount.clone();
        let seg_config = SegmenterConfig {
            segment_duration: self.config.segment_duration,
            lookback_count: self.config.segment_count,
        };
        tokio::spawn(async move {
            let mut segmenter = Segmenter::new_mpegts(seg_config.clone(), &description);
            segmenter.set_sequence(next_sequence.load(Ordering::Acquire));
            let mut segments = segmenter.subscribe();
            let (mut receiver, startup) = mount.subscribe_with_startup();
            let mut startup_dedup = rtflow_mount::StartupDedup::new(&startup);
            let mut startup = std::collections::VecDeque::from(startup);
            let has_video = description
                .tracks
                .iter()
                .any(|track| track.kind == rtflow_media::MediaKind::Video);
            let mut awaiting_keyframe = has_video;
            let mut from_startup = true;
            // Hot reconfiguration (resolution/parameter sets): rebuild the
            // segmenter on the next keyframe and drop stale segments/init.
            let mut current_layout = video_layout(&description);
            let mut video_fmtp: Option<String> = None;
            let mut seen_video = false;
            loop {
                let unit = if let Some(unit) = startup.pop_front() {
                    unit
                } else {
                    from_startup = false;
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        result = receiver.recv() => match result {
                            Ok(unit) => unit,
                            Err(FrameRecvError::Lagged(count)) => {
                                tracing::debug!(count, "HLS live lagged; waiting for a keyframe");
                                segmenter.reset_after_discontinuity();
                                awaiting_keyframe = has_video;
                                continue;
                            }
                            Err(FrameRecvError::Closed) => break,
                            Err(_) => break,
                        },
                    }
                };
                if awaiting_keyframe {
                    let video = matches!(
                        unit.codec,
                        rtflow_media::Codec::H264
                            | rtflow_media::Codec::H265
                            | rtflow_media::Codec::Vp8
                            | rtflow_media::Codec::Vp9
                            | rtflow_media::Codec::Av1
                    );
                    if video {
                        if !unit.is_keyframe {
                            continue;
                        }
                        awaiting_keyframe = false;
                    } else {
                        // Do not let audio start a segment before the first
                        // video IDR: the segment would begin at an audio PTS
                        // and the video track would join it mid-GOP. hls.js
                        // then has no decodable video at the segment start.
                        continue;
                    }
                }
                if matches!(
                    unit.codec,
                    rtflow_media::Codec::H264
                        | rtflow_media::Codec::H265
                        | rtflow_media::Codec::Vp8
                        | rtflow_media::Codec::Vp9
                        | rtflow_media::Codec::Av1
                ) && unit.is_keyframe
                {
                    let desc_now = task_mount.description();
                    let layout_now = video_layout(&desc_now);
                    let mut desc_playable = (*desc_now).clone();
                    let _ = super::retain_hls_playable(&mut desc_playable);
                    let fmtp_now = keyframe_fmtp(unit.codec, &unit.data);
                    let layout_changed = layout_now.is_some() && layout_now != current_layout;
                    let fmtp_changed = seen_video && fmtp_now.as_deref() != video_fmtp.as_deref();
                    if (layout_changed || fmtp_changed) && !desc_playable.tracks.is_empty() {
                        let next = next_sequence.load(Ordering::Acquire);
                        ring.clear();
                        let mut fresh = Segmenter::new_mpegts(seg_config.clone(), &desc_playable);
                        fresh.set_sequence(next);
                        fresh.reset_after_discontinuity();
                        segments = fresh.subscribe();
                        segmenter = fresh;
                        current_layout = layout_now;
                        // New cache-busting token: clients must refetch the
                        // playlist/segments built with the new parameters.
                        let mut generation = channel
                            .generation
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *generation = format!(
                            "{}-{:x}",
                            channel.next_generation.load(Ordering::Relaxed),
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_nanos()
                        );
                        tracing::info!(
                            mount = %task_mount.path(),
                            layout_changed,
                            fmtp_changed,
                            "HLS live: parameters changed; rebuilt segmenter"
                        );
                    }
                    if fmtp_now.is_some() {
                        video_fmtp = fmtp_now;
                        seen_video = true;
                    }
                }
                if from_startup || !startup_dedup.is_duplicate(unit.track_id, unit.rtp_timestamp) {
                    segmenter.push((*unit).clone());
                }
                while let Ok(segment) = segments.try_recv() {
                    next_sequence.store(segment.sequence.saturating_add(1), Ordering::Release);
                    ring.push(segment);
                }
            }
            let mut active = channel
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *active == Some(generation) {
                channel.ring.clear();
                *active = None;
            }
        });
    }
}

fn mount_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/hls/")?;
    if let Some(mount) = rest.strip_suffix("/subs.m3u8") {
        return Some((mount, "subsplaylist"));
    }
    if let Some(mount) = rest.strip_suffix("/media.m3u8") {
        return Some((mount, "mediaplaylist"));
    }
    if let Some(mount) = rest.strip_suffix("/index.m3u8") {
        return Some((mount, "playlist"));
    }
    if let Some(mount) = rest.strip_suffix("/init.m4s") {
        return Some((mount, "init"));
    }
    let (mount, file) = rest.rsplit_once('/')?;
    if file.ends_with(".m4s") || file.ends_with(".ts") || file.ends_with(".vtt") {
        return Some((mount, "segment"));
    }
    None
}

/// Handler for `/hls/{mount}/index.m3u8`, `/init.m4s`, `/{seq}.m4s`.
pub fn create_hls_live_handler(manager: Arc<HlsLiveManager>) -> Handler {
    Arc::new(move |req, mut writer| {
        let manager = manager.clone();
        Box::pin(async move {
            let Some((mount_path, kind)) =
                mount_path(&req.path).map(|(mount, kind)| (mount.to_owned(), kind))
            else {
                writer.write_body(404, "text/plain", b"Not Found").await?;
                return Ok(writer);
            };
            let Some(mount) = manager.registry.get_handle(&format!("/{mount_path}")) else {
                writer
                    .write_body(404, "text/plain", b"Mount not found")
                    .await?;
                return Ok(writer);
            };
            let channel = manager.channel(&mount);
            manager.ensure_started(&mount, &channel);
            match kind {
                "playlist" | "mediaplaylist" => {
                    if mount.description().tracks.is_empty() {
                        writer
                            .write_headers(
                                503,
                                &[
                                    ("Retry-After", "2"),
                                    ("Content-Length", "0"),
                                    ("Connection", "close"),
                                ],
                            )
                            .await?;
                        return Ok(writer);
                    }
                    // hls.js treats a live playlist without any segment
                    // (or without EXT-X-MEDIA-SEQUENCE) as a fatal
                    // internalException. Wait for the first segment after
                    // starting the segmenter; keep a bounded wait so a
                    // publisher that never sends data gets 503 + retry.
                    if channel.ring.is_empty() {
                        let deadline = tokio::time::Instant::now()
                            .checked_add(std::time::Duration::from_secs(3))
                            .unwrap_or_else(tokio::time::Instant::now);
                        loop {
                            if !channel.ring.is_empty() {
                                break;
                            }
                            let left =
                                deadline.saturating_duration_since(tokio::time::Instant::now());
                            if left.is_zero() {
                                break;
                            }
                            let notified = channel.ring.notified();
                            tokio::pin!(notified);
                            let _ = notified.as_mut().enable();
                            if !channel.ring.is_empty() {
                                break;
                            }
                            let _ = tokio::time::timeout(left, notified).await;
                        }
                    }
                    if channel.ring.is_empty() {
                        writer
                            .write_headers(
                                503,
                                &[
                                    ("Retry-After", "1"),
                                    ("Content-Length", "0"),
                                    ("Connection", "close"),
                                ],
                            )
                            .await?;
                        return Ok(writer);
                    }
                    let wants_master = kind == "playlist";
                    let mut req = req;
                    // LL-HLS blocking playlist reload: hold the request until
                    // the requested media sequence exists (bounded).
                    if let Some(msn) = req
                        .query
                        .get("_HLS_msn")
                        .and_then(|value| value.parse::<u64>().ok())
                    {
                        let deadline = tokio::time::Instant::now()
                            .checked_add(std::time::Duration::from_secs(3))
                            .unwrap_or_else(tokio::time::Instant::now);
                        loop {
                            if channel
                                .ring
                                .latest_sequence()
                                .is_some_and(|latest| latest >= msn)
                            {
                                break;
                            }
                            let left =
                                deadline.saturating_duration_since(tokio::time::Instant::now());
                            if left.is_zero() {
                                break;
                            }
                            // Register before re-checking so a segment pushed
                            // between the check and the await is not missed;
                            // the wait consumes the whole remaining budget
                            // instead of re-polling every 50 ms (which cloned
                            // and sorted the whole ring each time).
                            let notified = channel.ring.notified();
                            tokio::pin!(notified);
                            let _ = notified.as_mut().enable();
                            if channel
                                .ring
                                .latest_sequence()
                                .is_some_and(|latest| latest >= msn)
                            {
                                break;
                            }
                            let _ = tokio::time::timeout(left, notified).await;
                        }
                        req.query.remove("_HLS_msn");
                        req.query.remove("_HLS_part");
                    }
                    let generation = channel
                        .generation
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    // With a subtitle track, index.m3u8 is the master
                    // playlist; the media playlist lives at media.m3u8.
                    if wants_master
                        && mount
                            .description()
                            .tracks
                            .iter()
                            .any(|t| t.kind == rtflow_media::MediaKind::Subtitle)
                    {
                        let body = format!(
                            "#EXTM3U
#EXT-X-VERSION:7
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Subtitles 1\",DEFAULT=YES,AUTOSELECT=YES,URI=\"subs.m3u8?v={generation}\"
#EXT-X-STREAM-INF:BANDWIDTH=0,SUBTITLES=\"subs\"
media.m3u8?v={generation}
"
                        );
                        writer
                            .write_body(200, "application/vnd.apple.mpegurl", body.as_bytes())
                            .await?;
                        return Ok(writer);
                    }
                    req.query.insert("v".to_owned(), generation);
                    let started_at = *channel
                        .started_at
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    handler::serve_playlist(
                        req,
                        writer,
                        &channel.ring,
                        true,
                        manager.config.segment_duration,
                        "",
                        Some(started_at),
                    )
                    .await
                }
                "subsplaylist" => {
                    let generation = channel
                        .generation
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    let body = super::playlist::write_live_subtitle_playlist(
                        &channel.ring.snapshot(),
                        &format!("v={generation}"),
                    );
                    writer
                        .write_body(200, "application/vnd.apple.mpegurl", body.as_bytes())
                        .await?;
                    Ok(writer)
                }
                "init" => handler::serve_init_segment(req, writer, &channel.ring).await,
                "segment" => {
                    let file = req.path.rsplit('/').next().unwrap_or("");
                    if let Some(seq_text) = file
                        .strip_suffix(".vtt")
                        .and_then(|name| name.strip_prefix("subs-"))
                    {
                        match seq_text
                            .parse::<u64>()
                            .ok()
                            .and_then(|sequence| channel.ring.get(sequence))
                        {
                            Some(segment) => {
                                let segment_start =
                                    segment.timestamp.saturating_sub(segment.duration);
                                let body = super::playlist::write_webvtt_segment(
                                    &segment.subtitles,
                                    segment_start,
                                );
                                writer.write_body(200, "text/vtt", body.as_bytes()).await?;
                            }
                            None => {
                                writer.write_body(404, "text/plain", b"Not Found").await?;
                            }
                        }
                        return Ok(writer);
                    }
                    let sequence = req
                        .path
                        .rsplit('/')
                        .next()
                        .and_then(|file| {
                            file.strip_suffix(".m4s")
                                .or_else(|| file.strip_suffix(".ts"))
                        })
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or(u64::MAX);
                    handler::serve_segment(req, writer, &channel.ring, sequence).await
                }
                _ => {
                    writer.write_body(404, "text/plain", b"Not Found").await?;
                    Ok(writer)
                }
            }
        })
    })
}

// Keep the type visible in docs/tests without exposing internals.
#[allow(dead_code)]
fn _assert_send_sync() {
    fn check<T: Send + Sync>() {}
    check::<HlsLiveManager>();
}
