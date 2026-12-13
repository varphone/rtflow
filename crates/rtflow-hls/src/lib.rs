pub mod handler;
pub mod live;
pub mod ll;
pub mod playlist;
pub mod segment_ring;
pub mod segmenter;
pub mod vod;

use rtflow_http::Handler;
use segment_ring::SegmentRing;
use segmenter::{Segmenter, SegmenterConfig, keyframe_fmtp, video_layout};
use std::time::Duration;
use std::{collections::VecDeque, sync::Arc};

/// HLS configuration.
#[derive(Clone, Debug)]
pub struct HlsConfig {
    /// Target segment duration.
    pub segment_duration: Duration,
    /// Number of segments to keep in the sliding window.
    pub segment_count: usize,
    /// Whether this is a live or VOD stream.
    pub live: bool,
}

impl HlsConfig {
    /// Reject degenerate segment duration; `segment_count` is clamped by
    /// [`segment_ring::SegmentRing`].
    pub fn validate(&self) -> rtflow_core::error::Result<()> {
        if self.segment_duration.is_zero() {
            return Err(rtflow_core::error::Error::Limit("HLS segment duration"));
        }
        Ok(())
    }
}

impl Default for HlsConfig {
    fn default() -> Self {
        Self {
            // 1 s segments: with a 1 s GOP this is the theoretical minimum
            // server-side cut latency (average GOP/2 = 0.5 s to the next
            // segment). The 3-segment window still satisfies the HLS
            // spec's 3×TARGETDURATION lookback requirement.
            segment_duration: Duration::from_secs(1),
            // Embedded budget: lookback segments are retained in RAM
            // after finalization (1s×bitrate×count peak).
            segment_count: 3,
            live: true,
        }
    }
}

/// Named HLS handler set. Prefer this over positional tuples.
pub struct HlsHandlers {
    pub playlist: Handler,
    pub segment: Handler,
    pub init: Handler,
}

/// Named-constructor variant of [`create_hls_handlers`].
pub fn create_hls_router(config: HlsConfig, mount: &rtflow_mount::MountHandle) -> HlsHandlers {
    let (playlist, segment, init) = create_hls_handlers(config, mount);
    HlsHandlers {
        playlist,
        segment,
        init,
    }
}

/// Create HLS HTTP handlers backed by a mount startup snapshot and tied to its lifetime.
pub fn create_hls_handlers(
    config: HlsConfig,
    mount: &rtflow_mount::MountHandle,
) -> (Handler, Handler, Handler) {
    let ring = Arc::new(SegmentRing::with_retention(
        config.segment_count,
        config.segment_count.saturating_mul(3),
    ));
    let target_duration = config.segment_duration;
    let is_live = config.live;
    let mut description = (*mount.description()).clone();
    let announced_fmtp = mount.announce_fmtp();
    for track in &mut description.tracks {
        if let Some(fmtp) = announced_fmtp.get(&track.id) {
            track.fmtp = Some(fmtp.clone());
        }
    }
    let (mut receiver, startup) = mount.subscribe_with_startup();
    let cancel = mount.cancellation_token();
    let asset_prefix: Arc<str> = Arc::from(mount.path());

    // Mirror served-segment counts into the global metrics registry when
    // the mount's event sink is a MetricsEventSink.
    #[cfg(feature = "metrics")]
    let metrics = rtflow_core::metrics::registry_from_sink(&mount.mount().event_sink);

    let ring_clone = ring.clone();
    let seg_config = SegmenterConfig {
        segment_duration: config.segment_duration,
        lookback_count: config.segment_count,
    };
    tracing::info!(
        mount = %mount.path(),
        tracks = description.tracks.len(),
        segment_ms = seg_config.segment_duration.as_millis() as u64,
        "HLS segmenter started"
    );
    let task_mount = (*mount).clone();
    tokio::spawn(async move {
        let mut segmenter = Segmenter::new(seg_config.clone(), &description);
        let mut segments = segmenter.subscribe();
        // 最近一次见到的视频参数集 / 描述指纹（热重配后要换 init 段并打断点）
        let mut video_fmtp: Option<String> = None;
        let mut seen_video = false;
        let mut current_layout = video_layout(&description);
        // Skip broadcast replays of frames the startup snapshot already
        // delivered (duplicate keyframes would corrupt segment timing).
        let startup_keys = rtflow_mount::startup_dedup_keys(&startup);
        let mut startup = VecDeque::from(startup);
        let has_video = description
            .tracks
            .iter()
            .any(|track| track.kind == rtflow_media::MediaKind::Video);
        let mut awaiting_keyframe = has_video;
        let mut from_startup = true;
        loop {
            let unit = if let Some(unit) = startup.pop_front() {
                unit
            } else {
                from_startup = false;
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    result = receiver.recv() => match result {
                        Ok(unit) => unit,
                        Err(rtflow_mount::FrameRecvError::Lagged(count)) => {
                            tracing::debug!(count, "HLS input lagged; waiting for a keyframe");
                            segmenter.reset_after_discontinuity();
                            awaiting_keyframe = has_video;
                            continue;
                        }
                        Err(rtflow_mount::FrameRecvError::Closed) => break,
                    },
                }
            };
            if awaiting_keyframe {
                let video = matches!(
                    unit.codec,
                    rtflow_media::Codec::H264 | rtflow_media::Codec::H265
                );
                if video {
                    if !unit.is_keyframe {
                        continue;
                    }
                    awaiting_keyframe = false;
                } else {
                    continue;
                }
            }
            // 热重配（改分辨率/编码参数）：切片器只在建的时候拿一次轨道描述，init 段
            // （SPS/PPS）之后不会更新，播放器会按旧尺寸解新分片（花屏）。两个信号：
            //   1) 挂载点描述的尺寸/帧率变了（hi-ipc 热重配后会 update_description）；
            //   2) 关键帧自带的 SPS/PPS 变了（有的平台每个 IDR 都带参数集）。
            // 检测在关键帧上做：重建后第一帧就是随机接入点，分片从干净处开始。
            if matches!(unit.codec, rtflow_media::Codec::H264 | rtflow_media::Codec::H265)
                && unit.is_keyframe
            {
                let desc_now = task_mount.description();
                let layout_now = video_layout(&desc_now);
                let fmtp_now = keyframe_fmtp(unit.codec, &unit.data);
                let layout_changed = layout_now.is_some() && layout_now != current_layout;
                let fmtp_changed = seen_video && fmtp_now.as_deref() != video_fmtp.as_deref();

                if layout_changed || fmtp_changed {
                    let mut fresh = Segmenter::new(seg_config.clone(), &desc_now);

                    // 分片号接着走：SegmentRing 会丢弃“比现有更旧”的分片
                    fresh.set_sequence(ring_clone.latest_sequence().map(|s| s + 1).unwrap_or(0));
                    fresh.reset_after_discontinuity();
                    segmenter = fresh;
                    segments = segmenter.subscribe();
                    current_layout = layout_now;
                    tracing::info!(
                        mount = %task_mount.path(),
                        layout_changed,
                        fmtp_changed,
                        "HLS：视频参数变化，重建切片器并打断点"
                    );
                }
                if fmtp_now.is_some() {
                    video_fmtp = fmtp_now;
                    seen_video = true;
                }
            }
            // Skip broadcast replays of frames the startup snapshot already
            // delivered (duplicate keyframes would corrupt segment timing).
            if !from_startup && startup_keys.contains(&(unit.track_id, unit.rtp_timestamp)) {
                continue;
            }
            segmenter.push((*unit).clone());
            while let Ok(segment) = segments.try_recv() {
                ring_clone.push(segment);
            }
        }
        segmenter.flush();
        while let Ok(segment) = segments.try_recv() {
            ring_clone.push(segment);
        }
    });

    if !is_live {
        // HlsConfig.live=false promises a VOD playlist, but segments are
        // still served from the sliding window ring and get evicted (404).
        // Refuse honestly instead of advertising an unusable VOD mode.
        tracing::warn!(
            "HLS VOD mode (HlsConfig.live=false) is not implemented; segments would be evicted from the sliding window. Use live mode (default)."
        );
        let reject: Handler = Arc::new(|_req, mut writer| {
            Box::pin(async move {
                writer
                    .write_body(
                        501,
                        "text/plain",
                        b"HLS VOD mode is not implemented; use live mode",
                    )
                    .await?;
                Ok(writer)
            })
        });
        return (reject.clone(), reject.clone(), reject);
    }

    let ring_p = ring.clone();
    let playlist_asset_prefix = asset_prefix.clone();
    let playlist_handler: Handler = Arc::new(move |_req, writer| {
        let r = ring_p.clone();
        let asset_prefix = playlist_asset_prefix.clone();
        Box::pin(async move {
            handler::serve_playlist(
                _req,
                writer,
                &r,
                is_live,
                target_duration,
                &asset_prefix,
                None,
            )
            .await
        })
    });

    let ring_s = ring.clone();
    let segment_handler: Handler = Arc::new(move |_req, writer| {
        #[cfg(feature = "metrics")]
        let metrics = metrics.clone();
        let r = ring_s.clone();
        Box::pin(async move {
            let seq = _req
                .path
                .rsplit('/')
                .next()
                .and_then(|value| value.trim_end_matches(".m4s").parse::<u64>().ok())
                .unwrap_or(u64::MAX);
            #[cfg(feature = "metrics")]
            if let Some(metrics) = &metrics {
                use std::sync::atomic::Ordering;
                metrics.hls_segments_served.fetch_add(1, Ordering::Relaxed);
            }
            handler::serve_segment(_req, writer, &r, seq).await
        })
    });

    let ring_i = ring.clone();
    let init_handler: Handler = Arc::new(move |_req, writer| {
        let r = ring_i.clone();
        Box::pin(async move { handler::serve_init_segment(_req, writer, &r).await })
    });

    (playlist_handler, segment_handler, init_handler)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_segment_duration_is_rejected() {
        let config = HlsConfig {
            segment_duration: Duration::ZERO,
            ..HlsConfig::default()
        };
        assert!(config.validate().is_err());
    }
}
