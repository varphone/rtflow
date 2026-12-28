//! MPEG-DASH (Dynamic Adaptive Streaming over HTTP) output support.
//!
//! Generates DASH MPD manifests and serves per-track fMP4 segments via HTTP,
//! reusing the HLS segmenter implementation for segment production.
//!
//! # Architecture
//!
//! Like SRS, DASH packages each track independently:
//! - one `hls::segmenter::Segmenter` per media kind, fed a filtered description
//! - one `hls::segment_ring::SegmentRing` per track
//! - `video-init.mp4`/`audio-init.mp4` and `video-N.m4s`/`audio-N.m4s`
//! - DASH adds MPD XML generation on top
//!
//! # Example
//!
//! ```no_run
//! use rtflow_dash::{create_dash_handlers, DashConfig};
//! use rtflow_mount::{MountConfig, MountHandle};
//!
//! fn example(mount: &MountHandle) {
//!     let (mpd_handler, segment_handler, init_handler) =
//!         create_dash_handlers(DashConfig::default(), mount);
//!     let _ = (mpd_handler, segment_handler, init_handler);
//!     let _ = MountConfig::Local {
//!         description: (*mount.description()).clone(),
//!     };
//! }
//! ```
#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
pub mod handler;
pub mod ll;
pub mod mpd;
pub mod vod;

use handler::DashState;
use mpd::MpdConfig;
use rtflow_hls::segment_ring::SegmentRing;
use rtflow_hls::segmenter::{Segment, Segmenter, SegmenterConfig, keyframe_fmtp, video_layout};
use rtflow_http::Handler;
use rtflow_media::MediaDescription;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// DASH output configuration.
#[derive(Clone, Debug)]
pub struct DashConfig {
    /// Target segment duration.
    pub segment_duration: Duration,
    /// Number of segments to keep in the sliding window.
    pub segment_count: usize,
    /// MPD-specific configuration.
    pub mpd: MpdConfig,
}

impl DashConfig {
    /// Reject degenerate segment duration; `segment_count` is clamped by
    /// the HLS `SegmentRing`.
    pub fn validate(&self) -> rtflow_core::error::Result<()> {
        if self.segment_duration.is_zero() {
            return Err(rtflow_core::error::Error::Limit("DASH segment duration"));
        }
        if self.segment_count == 0 {
            return Err(rtflow_core::error::Error::Limit("DASH segment count"));
        }
        self.mpd.validate()
    }
}

impl Default for DashConfig {
    fn default() -> Self {
        Self {
            segment_duration: Duration::from_secs(2),
            segment_count: 5,
            mpd: MpdConfig::default(),
        }
    }
}

/// Create DASH HTTP handlers backed by a mount's live stream.
///
/// Returns three handlers:
/// 1. MPD manifest handler (`/manifest.mpd`)
/// 2. Media segment handler (`/segment_$Number$.m4s`)
/// 3. Init segment handler (`/init.mp4`)
///
/// Named DASH handler set. Prefer this over positional tuples.
pub struct DashHandlers {
    pub manifest: Handler,
    pub segment: Handler,
    pub init: Handler,
}

/// Named-constructor variant of [`create_dash_handlers`].
pub fn create_dash_router(config: DashConfig, mount: &rtflow_mount::MountHandle) -> DashHandlers {
    let (manifest, segment, init) = create_dash_handlers(config, mount);
    DashHandlers {
        manifest,
        segment,
        init,
    }
}

/// Current mount description filtered to fMP4-playable tracks and enriched
/// with announced fmtp. Used at startup and on hot reconfiguration.
fn live_description(mount: &rtflow_mount::MountHandle) -> MediaDescription {
    let mut description = (*mount.description()).clone();
    let announced = mount.announce_fmtp();
    for track in &mut description.tracks {
        if let Some(fmtp) = announced.get(&track.id) {
            track.fmtp = Some(fmtp.clone());
        }
    }
    description.tracks.retain(|track| {
        matches!(
            track.codec,
            rtflow_media::Codec::H264
                | rtflow_media::Codec::H265
                | rtflow_media::Codec::Vp8
                | rtflow_media::Codec::Vp9
                | rtflow_media::Codec::Av1
                | rtflow_media::Codec::Aac
                | rtflow_media::Codec::Opus
        )
    });
    description
}

pub fn create_dash_handlers(
    config: DashConfig,
    mount: &rtflow_mount::MountHandle,
) -> (Handler, Handler, Handler) {
    // Mirror served-segment counts into the global metrics registry when
    // the mount's event sink is a MetricsEventSink.
    #[cfg(feature = "metrics")]
    let metrics = rtflow_core::metrics::registry_from_sink(&mount.mount().event_sink);
    let dash_state = Arc::new(DashState::new());
    let mut description = (*mount.description()).clone();
    let announced_fmtp = mount.announce_fmtp();
    for track in &mut description.tracks {
        if let Some(fmtp) = announced_fmtp.get(&track.id) {
            track.fmtp = Some(fmtp.clone());
        }
    }
    // fMP4 cannot carry G.711 or other codecs the segmenter does not support;
    // leaving them in would add an unplayable adaptation set and can break
    // player initialisation for the whole manifest.
    let before = description.tracks.len();
    description.tracks.retain(|track| {
        matches!(
            track.codec,
            rtflow_media::Codec::H264
                | rtflow_media::Codec::H265
                | rtflow_media::Codec::Vp8
                | rtflow_media::Codec::Vp9
                | rtflow_media::Codec::Av1
                | rtflow_media::Codec::Aac
                | rtflow_media::Codec::Opus
        )
    });
    if description.tracks.len() != before {
        tracing::warn!(
            mount = %mount.path(),
            dropped = before.saturating_sub(description.tracks.len()),
            "DASH: filtered tracks unsupported by fMP4"
        );
    }
    let (mut receiver, startup) = mount.subscribe_with_startup();
    let cancel = mount.cancellation_token();
    let mount_source = mount.announce_fmtp_source();

    let video_tracks: Vec<rtflow_media::TrackDescription> = description
        .tracks
        .iter()
        .filter(|track| track.kind == rtflow_media::MediaKind::Video)
        .cloned()
        .collect();
    let audio_tracks: Vec<rtflow_media::TrackDescription> = description
        .tracks
        .iter()
        .filter(|track| track.kind == rtflow_media::MediaKind::Audio)
        .cloned()
        .collect();
    let video_descriptions: Vec<MediaDescription> = video_tracks
        .iter()
        .map(|track| {
            let mut filtered = description.clone();
            filtered.tracks = vec![track.clone()];
            filtered
        })
        .collect();
    let audio_descriptions: Vec<MediaDescription> = audio_tracks
        .iter()
        .map(|track| {
            let mut filtered = description.clone();
            filtered.tracks = vec![track.clone()];
            filtered
        })
        .collect();
    let video_rings: Vec<Arc<SegmentRing>> = video_tracks
        .iter()
        .map(|_| Arc::new(SegmentRing::new(config.segment_count)))
        .collect();
    let audio_rings: Vec<Arc<SegmentRing>> = audio_tracks
        .iter()
        .map(|_| Arc::new(SegmentRing::new(config.segment_count)))
        .collect();
    let video_handles: Vec<Arc<std::sync::RwLock<rtflow_media::TrackDescription>>> = video_tracks
        .iter()
        .map(|track| Arc::new(std::sync::RwLock::new(track.clone())))
        .collect();
    let audio_handles: Vec<Arc<std::sync::RwLock<rtflow_media::TrackDescription>>> = audio_tracks
        .iter()
        .map(|track| Arc::new(std::sync::RwLock::new(track.clone())))
        .collect();
    let rings = Arc::new(handler::DashRings {
        video: video_tracks
            .iter()
            .zip(&video_rings)
            .zip(&video_handles)
            .map(|((track, ring), handle)| handler::DashTrackRing {
                id: track.id,
                track: handle.clone(),
                ring: ring.clone(),
            })
            .collect(),
        audio: audio_tracks
            .iter()
            .zip(&audio_rings)
            .zip(&audio_handles)
            .map(|((track, ring), handle)| handler::DashTrackRing {
                id: track.id,
                track: handle.clone(),
                ring: ring.clone(),
            })
            .collect(),
    });

    let mut video_rings_task = video_rings.clone();
    let mut audio_rings_task = audio_rings.clone();
    let video_handles_task = video_handles.clone();
    let audio_handles_task = audio_handles.clone();
    let task_mount = mount.clone();
    let state_task = dash_state.clone();
    let mut current_layout = video_layout(&description);
    let seg_config = SegmenterConfig {
        segment_duration: config.segment_duration,
        lookback_count: config.segment_count,
    };
    let has_video = !video_tracks.is_empty();
    tokio::spawn(async move {
        let mut video_segmenters: Vec<Segmenter> = video_descriptions
            .iter()
            .map(|description| Segmenter::new(seg_config.clone(), description))
            .collect();
        let mut video_receivers: Vec<_> = video_segmenters
            .iter()
            .map(|segmenter| segmenter.subscribe())
            .collect();
        let video_index: HashMap<u8, usize> = video_tracks
            .iter()
            .enumerate()
            .map(|(index, track)| (track.id, index))
            .collect();
        // Audio is cut at video boundaries; without video the segmenter's
        // 2× hard cut is used, so halve the target to get ~segment_duration.
        let audio_segment_duration = if has_video {
            seg_config.segment_duration.saturating_mul(2)
        } else {
            seg_config
                .segment_duration
                .checked_div(2)
                .unwrap_or_default()
        };
        let mut audio_segmenters: Vec<Segmenter> = audio_descriptions
            .iter()
            .map(|description| {
                Segmenter::new(
                    SegmenterConfig {
                        segment_duration: audio_segment_duration,
                        lookback_count: seg_config.lookback_count,
                    },
                    description,
                )
            })
            .collect();
        let mut audio_receivers: Vec<_> = audio_segmenters
            .iter()
            .map(|segmenter| segmenter.subscribe())
            .collect();
        let audio_index: HashMap<u8, usize> = audio_tracks
            .iter()
            .enumerate()
            .map(|(index, track)| (track.id, index))
            .collect();

        let mut startup_dedup = rtflow_mount::StartupDedup::new(&startup);
        let mut startup = VecDeque::from(startup);
        let mut awaiting_keyframe = has_video;
        let mut fmtp_applied = false;
        let mut frame_count: u64 = 0;
        let mut keyframe_count: u64 = 0;
        let mut segment_count: u64 = 0;
        let mut base_pts: Option<Duration> = None;
        let mut last_pts: HashMap<u8, Duration> = HashMap::new();
        let mut initialized = false;
        let mut pending_events: std::collections::VecDeque<(
            Duration,
            rtflow_media::scte35::SpliceInsert,
        )> = std::collections::VecDeque::new();
        let mut pending_subtitles: std::collections::VecDeque<(Duration, String)> =
            std::collections::VecDeque::new();
        let mut video_fmtp: Option<String> = None;
        let mut seen_video = false;
        tracing::info!(
            video_tracks = video_tracks.len(),
            has_audio = !audio_tracks.is_empty(),
            startup_frames = startup.len(),
            "DASH segmenter task started"
        );

        loop {
            let unit = if let Some(unit) = startup.pop_front() {
                unit
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    result = receiver.recv() => match result {
                        Ok(unit) => unit,
                        Err(rtflow_mount::FrameRecvError::Lagged(count)) => {
                            tracing::warn!(count, "DASH input lagged; waiting for keyframe");
                            for segmenter in &mut video_segmenters {
                                segmenter.reset_after_discontinuity();
                            }
                            for segmenter in &mut audio_segmenters {
                                segmenter.reset_after_discontinuity();
                            }
                            awaiting_keyframe = has_video;
                            continue;
                        }
                        Err(rtflow_mount::FrameRecvError::Closed) => break,
                        Err(_) => break,
                    },
                }
            };

            frame_count = frame_count.saturating_add(1);
            if frame_count == 1 {
                tracing::debug!(
                    codec = ?unit.codec,
                    is_keyframe = unit.is_keyframe,
                    track_id = unit.track_id,
                    "DASH first frame received"
                );
            }

            if awaiting_keyframe
                && matches!(
                    unit.codec,
                    rtflow_media::Codec::H264 | rtflow_media::Codec::H265
                )
            {
                if !unit.is_keyframe {
                    continue;
                }
                tracing::info!(frame_count, "DASH first keyframe detected");
                awaiting_keyframe = false;
            }

            if matches!(
                unit.codec,
                rtflow_media::Codec::H264 | rtflow_media::Codec::H265
            ) && unit.is_keyframe
            {
                let desc_now = live_description(&task_mount);
                let layout_now = video_layout(&desc_now);
                let fmtp_now = keyframe_fmtp(unit.codec, &unit.data);
                let layout_changed = layout_now.is_some() && layout_now != current_layout;
                let fmtp_changed = seen_video && fmtp_now.as_deref() != video_fmtp.as_deref();
                if layout_changed || fmtp_changed {
                    for (index, old) in video_tracks.iter().enumerate() {
                        let Some(new_track) = desc_now
                            .tracks
                            .iter()
                            .find(|track| {
                                track.id == old.id && track.kind == rtflow_media::MediaKind::Video
                            })
                            .cloned()
                        else {
                            continue;
                        };
                        if let Some(handle) = video_handles_task.get(index) {
                            *handle
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                new_track.clone();
                        }
                        let mut filtered = desc_now.clone();
                        filtered.tracks = vec![new_track];
                        let next = video_rings_task
                            .get(index)
                            .and_then(|ring| ring.latest_sequence())
                            .map(|sequence| sequence.saturating_add(1))
                            .unwrap_or(0);
                        if let Some(ring) = video_rings_task.get(index) {
                            ring.clear();
                        }
                        let mut fresh = Segmenter::new(seg_config.clone(), &filtered);
                        fresh.set_sequence(next);
                        fresh.reset_after_discontinuity();
                        let subscription = fresh.subscribe();
                        if let Some(slot) = video_receivers.get_mut(index) {
                            *slot = subscription;
                        }
                        if let Some(slot) = video_segmenters.get_mut(index) {
                            *slot = fresh;
                        }
                    }
                    for (index, old) in audio_tracks.iter().enumerate() {
                        let Some(new_track) = desc_now
                            .tracks
                            .iter()
                            .find(|track| {
                                track.id == old.id && track.kind == rtflow_media::MediaKind::Audio
                            })
                            .cloned()
                        else {
                            continue;
                        };
                        if let Some(handle) = audio_handles_task.get(index) {
                            *handle
                                .write()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                new_track.clone();
                        }
                        let mut filtered = desc_now.clone();
                        filtered.tracks = vec![new_track];
                        let next = audio_rings_task
                            .get(index)
                            .and_then(|ring| ring.latest_sequence())
                            .map(|sequence| sequence.saturating_add(1))
                            .unwrap_or(0);
                        if let Some(ring) = audio_rings_task.get(index) {
                            ring.clear();
                        }
                        let mut fresh = Segmenter::new(
                            SegmenterConfig {
                                segment_duration: audio_segment_duration,
                                lookback_count: seg_config.lookback_count,
                            },
                            &filtered,
                        );
                        fresh.set_sequence(next);
                        fresh.reset_after_discontinuity();
                        let subscription = fresh.subscribe();
                        if let Some(slot) = audio_receivers.get_mut(index) {
                            *slot = subscription;
                        }
                        if let Some(slot) = audio_segmenters.get_mut(index) {
                            *slot = fresh;
                        }
                    }
                    state_task.bump_generation();
                    current_layout = layout_now;
                    tracing::info!(
                        layout_changed,
                        fmtp_changed,
                        "DASH: parameters changed; rebuilt segmenters"
                    );
                }
                if fmtp_now.is_some() {
                    video_fmtp = fmtp_now;
                    seen_video = true;
                }
            }
            // Subtitle cues ride the startup snapshot too; exempting
            // them from dedup keeps the first cue (the broadcast replay
            // is suppressed by the pending-cue dedup below instead).
            if unit.codec != rtflow_media::Codec::Text
                && unit.codec != rtflow_media::Codec::Scte35
                && startup_dedup.is_duplicate(unit.track_id, unit.rtp_timestamp)
            {
                continue;
            }
            if unit.is_keyframe {
                keyframe_count = keyframe_count.saturating_add(1);
            }

            let previous_pts = last_pts.insert(unit.track_id, unit.pts);
            if let Some(previous) = previous_pts
                && unit.pts.saturating_add(Duration::from_secs(5)) < previous
            {
                tracing::info!(
                    old_pts_ms = previous.as_millis() as u64,
                    new_pts_ms = unit.pts.as_millis() as u64,
                    "DASH timestamp discontinuity detected (publisher reconnect?), resetting"
                );
                base_pts = None;
                last_pts.clear();
                let mut offset = Duration::ZERO;
                for ring in &video_rings_task {
                    if let Some(segment) = ring.snapshot().last() {
                        offset = offset.max(segment.timestamp.saturating_add(segment.duration));
                    }
                }
                for ring in &audio_rings_task {
                    if let Some(segment) = ring.snapshot().last() {
                        offset = offset.max(segment.timestamp.saturating_add(segment.duration));
                    }
                }
                state_task.set_timeline_offset(offset);
                for segmenter in &mut video_segmenters {
                    segmenter.reset_after_discontinuity();
                }
                for segmenter in &mut audio_segmenters {
                    segmenter.reset_after_discontinuity();
                }
                awaiting_keyframe = has_video;
                if has_video && video_index.contains_key(&unit.track_id) && !unit.is_keyframe {
                    continue;
                }
                awaiting_keyframe = false;
            }

            if !fmtp_applied {
                let fmtp = mount_source
                    .announce_fmtp
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if !fmtp.is_empty() {
                    tracing::debug!(tracks = fmtp.len(), "DASH applying announce fmtp");
                    for segmenter in &mut video_segmenters {
                        segmenter.update_fmtp(&fmtp);
                    }
                    for segmenter in &mut audio_segmenters {
                        segmenter.update_fmtp(&fmtp);
                    }
                    fmtp_applied = true;
                }
            }

            let mut unit = (*unit).clone();
            let base = *base_pts.get_or_insert(unit.pts);
            unit.pts = unit.pts.saturating_sub(base);
            if let Some(dts) = unit.dts {
                unit.dts = Some(dts.saturating_sub(base));
            }
            if unit.codec == rtflow_media::Codec::Scte35 {
                if let Some(rtflow_media::scte35::Scte35Command::SpliceInsert(event)) =
                    rtflow_media::scte35::parse_scte35_section(&unit.data)
                {
                    pending_events.push_back((unit.pts, event));
                }
                continue;
            }
            if unit.codec == rtflow_media::Codec::Text {
                let text = String::from_utf8_lossy(&unit.data).into_owned();
                let duplicate = pending_subtitles
                    .back()
                    .is_some_and(|(pts, prev)| *pts == unit.pts && *prev == text);
                if !duplicate {
                    pending_subtitles.push_back((unit.pts, text));
                }
                continue;
            }
            if let Some(index) = video_index.get(&unit.track_id).copied() {
                if let Some(segmenter) = video_segmenters.get_mut(index) {
                    segmenter.push(unit);
                }
            } else if let Some(index) = audio_index.get(&unit.track_id).copied()
                && let Some(segmenter) = audio_segmenters.get_mut(index)
            {
                segmenter.push(unit);
            }

            for (index, receiver) in video_receivers.iter_mut().enumerate() {
                while let Ok(mut segment) = receiver.try_recv() {
                    segment_count = segment_count.saturating_add(1);
                    if !initialized {
                        state_task.set_availability_start(SystemTime::now());
                        state_task.set_base_timestamp(Duration::ZERO);
                        state_task.set_timeline_offset(Duration::ZERO);
                        initialized = true;
                    }
                    segment.subtitles = rtflow_hls::segmenter::take_subtitles(
                        &mut pending_subtitles,
                        segment.timestamp.saturating_add(segment.duration),
                    );
                    segment.events = rtflow_hls::segmenter::take_events(
                        &mut pending_events,
                        segment.timestamp.saturating_add(segment.duration),
                    );
                    apply_offset(&state_task, &mut segment);
                    tracing::debug!(
                        segment_count,
                        sequence = segment.sequence,
                        keyframe_count,
                        track_id = video_tracks.get(index).map_or(0, |track| track.id),
                        ring_len = video_rings_task.get(index).map_or(0, |ring| ring.len()),
                        "DASH video segment produced"
                    );
                    if let Some(ring) = video_rings_task.get_mut(index) {
                        ring.push(segment);
                    }
                    for segmenter in &mut audio_segmenters {
                        segmenter.cut_current();
                    }
                }
            }
            for (index, receiver) in audio_receivers.iter_mut().enumerate() {
                while let Ok(mut segment) = receiver.try_recv() {
                    segment_count = segment_count.saturating_add(1);
                    if !initialized {
                        state_task.set_availability_start(SystemTime::now());
                        state_task.set_base_timestamp(Duration::ZERO);
                        state_task.set_timeline_offset(Duration::ZERO);
                        initialized = true;
                    }
                    apply_offset(&state_task, &mut segment);
                    tracing::debug!(
                        segment_count,
                        sequence = segment.sequence,
                        track_id = audio_tracks.get(index).map_or(0, |track| track.id),
                        "DASH audio segment produced"
                    );
                    if let Some(ring) = audio_rings_task.get_mut(index) {
                        ring.push(segment);
                    }
                }
            }
        }

        tracing::info!(
            frame_count,
            keyframe_count,
            segment_count,
            "DASH segmenter task exiting"
        );
        for segmenter in &mut video_segmenters {
            segmenter.flush();
        }
        for segmenter in &mut audio_segmenters {
            segmenter.flush();
        }
        for (index, receiver) in video_receivers.iter_mut().enumerate() {
            while let Ok(mut segment) = receiver.try_recv() {
                segment.subtitles = rtflow_hls::segmenter::take_subtitles(
                    &mut pending_subtitles,
                    segment.timestamp.saturating_add(segment.duration),
                );
                segment.events = rtflow_hls::segmenter::take_events(
                    &mut pending_events,
                    segment.timestamp.saturating_add(segment.duration),
                );
                apply_offset(&state_task, &mut segment);
                if let Some(ring) = video_rings_task.get_mut(index) {
                    ring.push(segment);
                }
            }
        }
        for (index, receiver) in audio_receivers.iter_mut().enumerate() {
            while let Ok(mut segment) = receiver.try_recv() {
                apply_offset(&state_task, &mut segment);
                if let Some(ring) = audio_rings_task.get_mut(index) {
                    ring.push(segment);
                }
            }
        }
    });

    let rings_mpd = rings.clone();
    let mount_mpd = mount.clone();
    let mpd_config = config.mpd.clone();
    let state_mpd = dash_state.clone();
    tracing::debug!("DASH handlers created");
    let mpd_handler: Handler = Arc::new(move |req, writer| {
        let rings = rings_mpd.clone();
        // Fetch the description per request: tracks discovered after
        // handler creation (e.g. SRT-extracted CEA-608 subtitle) must
        // appear in the MPD without recreating the handlers.
        let description = (*mount_mpd.description()).clone();
        let config = mpd_config.clone();
        let state = state_mpd.clone();
        Box::pin(async move {
            handler::serve_mpd(req, writer, &rings, &description, &config, &state).await
        })
    });

    let rings_seg = rings.clone();
    let segment_handler: Handler = Arc::new(move |req, writer| {
        #[cfg(feature = "metrics")]
        let metrics = metrics.clone();
        let rings = rings_seg.clone();
        Box::pin(async move {
            let file = req.path.rsplit('/').next().unwrap_or("");
            let (selector, sequence) = parse_segment_name(file);
            #[cfg(feature = "metrics")]
            if let Some(metrics) = &metrics {
                use std::sync::atomic::Ordering;
                metrics.dash_segments_served.fetch_add(1, Ordering::Relaxed);
            }
            handler::serve_segment(req, writer, &rings, sequence, selector).await
        })
    });

    let rings_init = rings.clone();
    let init_handler: Handler = Arc::new(move |req, writer| {
        let rings = rings_init.clone();
        Box::pin(async move { handler::serve_init_segment(req, writer, &rings).await })
    });

    (mpd_handler, segment_handler, init_handler)
}

fn parse_segment_name(file: &str) -> (handler::DashTrackSelector, u64) {
    if let Some(rest) = file.strip_prefix("subs-")
        && let Ok(sequence) = rest.strip_suffix(".vtt").unwrap_or(rest).parse::<u64>()
    {
        return (handler::DashTrackSelector::Subtitle, sequence);
    }
    if let Some(rest) = file.strip_prefix("audio-") {
        let body = rest.strip_suffix(".m4s").unwrap_or(rest);
        if let Some((id, sequence)) = body.split_once('-')
            && let Ok(id) = id.parse::<u8>()
            && let Ok(sequence) = sequence.parse::<u64>()
        {
            return (handler::DashTrackSelector::Audio(Some(id)), sequence);
        }
        if let Ok(sequence) = body.parse::<u64>() {
            return (handler::DashTrackSelector::Audio(None), sequence);
        }
    }
    if let Some(rest) = file.strip_prefix("video-") {
        let body = rest.strip_suffix(".m4s").unwrap_or(rest);
        if let Some((id, sequence)) = body.split_once('-')
            && let Ok(id) = id.parse::<u8>()
            && let Ok(sequence) = sequence.parse::<u64>()
        {
            return (handler::DashTrackSelector::Video(Some(id)), sequence);
        }
        if let Ok(sequence) = body.parse::<u64>() {
            return (handler::DashTrackSelector::Video(None), sequence);
        }
    }
    if let Some(sequence) = file
        .strip_prefix("segment_")
        .and_then(|value| value.strip_suffix(".m4s"))
        .and_then(|value| value.parse::<u64>().ok())
    {
        return (handler::DashTrackSelector::Video(None), sequence);
    }
    (handler::DashTrackSelector::Video(None), u64::MAX)
}

fn apply_offset(state: &DashState, segment: &mut Segment) {
    let offset = state.timeline_offset();
    if !offset.is_zero() {
        segment.timestamp = segment.timestamp.saturating_add(offset);
        for (pts, _) in &mut segment.events {
            *pts = pts.saturating_add(offset);
        }
        for cue in &mut segment.subtitles {
            cue.start = cue.start.saturating_add(offset);
            cue.end = cue.end.saturating_add(offset);
        }
    }
}

/// Extract the H.264 codec string (e.g., "avc1.640028") from an init segment's avcC box.
///
/// Searches for the `avcC` box marker and reads profile/compat/level bytes.
pub(crate) fn extract_h264_codec_string(init: &[u8]) -> Option<String> {
    // Find "avcC" marker in the init segment
    let marker = b"avcC";
    let pos = init.windows(4).position(|window| window == marker)?;
    // avcC payload starts right after the 4-byte marker
    let payload = init.get(pos.saturating_add(4)..)?;
    if payload.len() < 4 {
        return None;
    }
    // payload[0] = configurationVersion (should be 1)
    // payload[1] = AVCProfileIndication
    // payload[2] = profile_compatibility
    // payload[3] = AVCLevelIndication
    if payload.first() != Some(&1) {
        return None;
    }
    Some(format!(
        "avc1.{:02X}{:02X}{:02X}",
        payload.get(1).copied().unwrap_or(0),
        payload.get(2).copied().unwrap_or(0),
        payload.get(3).copied().unwrap_or(0)
    ))
}

/// Extract an HEVC codec string from an init segment's hvcC box.
///
/// Format follows ISO/IEC 14496-15 Annex E: profile space/idc, reversed
/// compatibility flags, tier/level and the non-zero constraint bytes. The
/// sample entry written by the segmenter is hvc1, so the codec prefix is hvc1.
pub(crate) fn extract_h265_codec_string(init: &[u8]) -> Option<String> {
    let position = init.windows(4).position(|window| window == b"hvcC")?;
    let payload = init.get(position.saturating_add(4)..)?;
    if payload.len() < 13 || payload.first() != Some(&1) {
        return None;
    }
    let byte1 = payload.get(1).copied().unwrap_or(0);
    let profile_space = (byte1 >> 6) & 0x03;
    let tier = (byte1 >> 5) & 0x01;
    let profile_idc = byte1 & 0x1f;
    let compatibility = u32::from_be_bytes([
        payload.get(2).copied().unwrap_or(0),
        payload.get(3).copied().unwrap_or(0),
        payload.get(4).copied().unwrap_or(0),
        payload.get(5).copied().unwrap_or(0),
    ]);
    let compatibility = compatibility.reverse_bits();
    let level = payload.get(12).copied().unwrap_or(0);
    let space = if profile_space > 0 {
        ((b'A'.saturating_add(profile_space).saturating_sub(1)) as char).to_string()
    } else {
        String::new()
    };
    let mut codec = format!(
        "hvc1.{space}{profile_idc}.{compatibility:X}.{}{level}",
        if tier == 1 { 'H' } else { 'L' }
    );
    let mut constraint_end = 6;
    for (index, byte) in payload.get(6..12).unwrap_or(&[]).iter().enumerate() {
        if *byte != 0 {
            constraint_end = 6usize.saturating_add(index).saturating_add(1);
        }
    }
    for byte in payload.get(6..constraint_end).unwrap_or(&[]) {
        codec.push_str(&format!(".{byte:X}"));
    }
    Some(codec)
}

/// Extract video dimensions (width, height) from an init segment's avc1/hvc1 box.
///
/// The width/height fields are at fixed offsets within the visual sample entry:
/// offset 32 = width (u16), offset 34 = height (u16) from the box start.
pub(crate) fn extract_video_dimensions(init: &[u8]) -> Option<(u16, u16)> {
    // Search for "avc1" or "hvc1" marker
    let pos = init.windows(4).position(|w| w == b"avc1" || w == b"hvc1")?;
    // The box starts 4 bytes before the marker (size field)
    // width is at offset 32 from box start = pos - 4 + 32 = pos + 28
    // height is at offset 34 from box start = pos + 30
    let width_offset = pos.saturating_add(28);
    let height_offset = pos.saturating_add(30);
    if init.len() < height_offset.saturating_add(2) {
        return None;
    }
    let width = u16::from_be_bytes([
        init.get(width_offset).copied().unwrap_or(0),
        init.get(width_offset.saturating_add(1))
            .copied()
            .unwrap_or(0),
    ]);
    let height = u16::from_be_bytes([
        init.get(height_offset).copied().unwrap_or(0),
        init.get(height_offset.saturating_add(1))
            .copied()
            .unwrap_or(0),
    ]);
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_h265_codec_string() {
        let mut init = b"\0\0\0\0hvcC".to_vec();
        let mut payload = [0u8; 13];
        payload[0] = 1;
        payload[1] = 0x01; // profile_space 0, tier 0, profile_idc 1
        payload[12] = 93;
        init.extend_from_slice(&payload);
        assert_eq!(
            extract_h265_codec_string(&init).as_deref(),
            Some("hvc1.1.0.L93")
        );
        assert!(extract_h265_codec_string(b"no hvcC here").is_none());
    }

    #[test]
    fn zero_durations_are_rejected() {
        let config = DashConfig {
            segment_duration: Duration::ZERO,
            ..DashConfig::default()
        };
        assert!(config.validate().is_err());
        let mut config = DashConfig::default();
        config.mpd.timescale = 0;
        assert!(config.validate().is_err());
        let config = DashConfig {
            segment_count: 0,
            ..DashConfig::default()
        };
        assert!(config.validate().is_err());
    }
}
