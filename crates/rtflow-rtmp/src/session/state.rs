//! Session state, outcome helpers, and the 1-frame publisher hand-off.
use crate::chunk::{MessageType, RtmpMessage};
use bytes::Bytes;
use rtflow_media::{AccessUnit, Codec};
use rtflow_mount::{LocalPublisher, MountHandle, PushResult};
use std::sync::Arc;
use std::time::Duration;
use tracing::debug;

use super::commands;
use super::publish_auth::{AsyncPublishAuthenticator, PublishAuthenticator};

/// RTMP session configuration.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RtmpSessionConfig {
    /// Default application name if not specified in connect.
    pub default_app: String,
    /// Chunk size to negotiate (outgoing).
    pub chunk_size: u32,
    /// Window acknowledgement size.
    pub window_ack_size: u32,
    /// Per-write deadline for the playback path (R21): a frozen peer
    /// must not pin the writer task forever.
    pub write_timeout: Duration,
    /// Optional publish authenticator. If `None`, all publishes are allowed.
    pub authenticator: Option<Arc<dyn PublishAuthenticator>>,
    /// Optional HMAC URL token (OBS stream key: `name?token=...`).
    pub token: Option<rtflow_rtsp::token_auth::TokenConfig>,
    /// Optional asynchronous policy check (HTTP hooks, key introspection).
    pub async_authenticator: Option<Arc<dyn AsyncPublishAuthenticator>>,
}

impl Default for RtmpSessionConfig {
    fn default() -> Self {
        Self {
            default_app: "live".to_string(),
            chunk_size: 4096,
            window_ack_size: 2_500_000,
            write_timeout: Duration::from_secs(30),
            authenticator: None,
            token: None,
            async_authenticator: None,
        }
    }
}

#[allow(dead_code)]
pub(super) enum SessionState {
    /// Waiting for connect command.
    Init,
    /// Connected, waiting for createStream/publish/play.
    Connected { app: String },
    /// Publishing to a mount.
    Publishing {
        app: String,
        stream_name: String,
        publisher: LocalPublisher,
        mount_handle: MountHandle,
        /// Whether this session registered the mount itself (and should
        /// unregister it when the session ends).
        registered_here: bool,
        video_seq_header: Option<Bytes>,
        audio_seq_header: Option<Bytes>,
        video_codec: Option<Codec>,
        has_video: bool,
        has_audio: bool,
        width: Option<u32>,
        height: Option<u32>,
        frame_rate: Option<(u32, u32)>,
        audio_sample_rate: Option<u32>,
        audio_channels: Option<u8>,
        audio_codec: Option<Codec>,
        base_timestamp: Option<u32>,
        /// Consecutive publisher-queue drops; a persistently slow
        /// subscriber must not grow the mount buffer forever.
        drop_streak: u32,
    },
    /// Playing from a mount.
    Playing {
        app: String,
        stream_name: String,
        mount_handle: MountHandle,
        /// Set by the pause command; the play task drops live media while set.
        paused: Arc<std::sync::atomic::AtomicBool>,
    },
}

/// Expand an RTMP Aggregate message (type 22) into the FLV tags it carries.
/// Each sub-tag has an 11-byte FLV tag header followed by its payload and a
/// 4-byte PreviousTagSize. Malformed tails are ignored rather than panicking.
pub(super) fn expand_aggregate(msg: RtmpMessage) -> Vec<RtmpMessage> {
    if msg.msg_type != MessageType::Aggregate as u8 {
        return vec![msg];
    }
    let data = &msg.payload;
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos.saturating_add(11) <= data.len() {
        let msg_type = data.get(pos).copied().unwrap_or(0);
        let size = ((data.get(pos.saturating_add(1)).copied().unwrap_or(0) as usize)
            .wrapping_shl(16))
            | ((data.get(pos.saturating_add(2)).copied().unwrap_or(0) as usize).wrapping_shl(8))
            | data.get(pos.saturating_add(3)).copied().unwrap_or(0) as usize;
        let timestamp = ((data.get(pos.saturating_add(4)).copied().unwrap_or(0) as u32)
            .wrapping_shl(16))
            | ((data.get(pos.saturating_add(5)).copied().unwrap_or(0) as u32).wrapping_shl(8))
            | data.get(pos.saturating_add(6)).copied().unwrap_or(0) as u32
            | ((data.get(pos.saturating_add(7)).copied().unwrap_or(0) as u32).wrapping_shl(24));
        let data_start = pos.saturating_add(11);
        let Some(data_end) = data_start.checked_add(size) else {
            break;
        };
        if data_end > data.len() {
            break;
        }
        out.push(RtmpMessage {
            chunk_stream_id: msg.chunk_stream_id,
            timestamp,
            msg_type,
            msg_stream_id: msg.msg_stream_id,
            payload: data.slice(data_start..data_end),
        });
        pos = data_end.saturating_add(4);
        if pos >= data.len() {
            break;
        }
    }
    out
}

/// Push one frame to the mount. Returns false once the publisher has been
/// continuously dropping for `MAX_DROP_STREAK` frames; continuing would only
/// grow latency for every subscriber.
pub(super) fn publish_frame(
    publisher: &LocalPublisher,
    unit: AccessUnit,
    drop_streak: &mut u32,
) -> bool {
    match publisher.push(unit) {
        Ok(PushResult::Dropped) => {
            *drop_streak = drop_streak.saturating_add(1);
            if *drop_streak == 1 || drop_streak.is_multiple_of(30) {
                debug!(
                    streak = *drop_streak,
                    "RTMP: publisher queue dropping frames"
                );
            }
            *drop_streak < 90
        }
        Ok(_) => {
            *drop_streak = 0;
            true
        }
        Err(error) => {
            debug!(?error, "RTMP: publisher push failed");
            false
        }
    }
}

/// Publish one G.711 frame received over RTMP and lazily add/update the audio
/// track in the mount description on the first packet.
#[allow(clippy::too_many_arguments)]
pub(super) fn publish_g711(
    codec: Codec,
    data: Bytes,
    msg_timestamp: u32,
    publisher: &LocalPublisher,
    mount_handle: &MountHandle,
    stream_name: &str,
    video_codec: Option<Codec>,
    has_video: bool,
    width: Option<u32>,
    height: Option<u32>,
    frame_rate: Option<(u32, u32)>,
    audio_seq_header: &Option<Bytes>,
    audio_sample_rate: &mut Option<u32>,
    audio_channels: &mut Option<u8>,
    audio_codec: &mut Option<Codec>,
    has_audio: &mut bool,
    video_seq_header: Option<&[u8]>,
    base_timestamp: &mut Option<u32>,
    drop_streak: &mut u32,
    sample_rate: u32,
    channels: u8,
) -> bool {
    *audio_codec = Some(codec);
    *audio_sample_rate = Some(sample_rate);
    *audio_channels = Some(channels);
    let first = !*has_audio;
    *has_audio = true;
    if first {
        let _ = commands::sync_description(
            mount_handle,
            stream_name,
            video_codec,
            has_video,
            true,
            width,
            height,
            frame_rate,
            *audio_sample_rate,
            *audio_channels,
            *audio_codec,
            video_seq_header,
        );
    }
    let _ = audio_seq_header;
    let base = *base_timestamp.get_or_insert(msg_timestamp);
    let ts_ms = msg_timestamp.wrapping_sub(base);
    let unit = AccessUnit {
        nal_offsets: None,
        track_id: if has_video { 1 } else { 0 },
        codec,
        pts: Duration::from_millis(u64::from(ts_ms)),
        dts: None,
        rtp_timestamp: (u64::from(ts_ms)
            .saturating_mul(u64::from(sample_rate.max(1)))
            .checked_div(1_000)
            .unwrap_or(0)) as u32,
        is_keyframe: true,
        data,
    };
    publish_frame(publisher, unit, drop_streak)
}

/// Serve a single RTMP connection.
/// Mirrors RTMP publisher/player session counts into the global metrics
/// registry for the lifetime of the session (RAII).
#[cfg(feature = "metrics")]
pub(super) struct RtmpSessionMetrics {
    pub(super) metrics: Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
    pub(super) is_publisher: bool,
}
#[cfg(feature = "metrics")]
impl RtmpSessionMetrics {
    /// Register an active publisher/player for the lifetime of the guard.
    pub(super) fn register(
        metrics: Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
        is_publisher: bool,
    ) -> Self {
        use std::sync::atomic::Ordering;
        if let Some(metrics) = &metrics {
            if is_publisher {
                metrics
                    .rtmp_publishers_active
                    .fetch_add(1, Ordering::Relaxed);
            } else {
                metrics.rtmp_players_active.fetch_add(1, Ordering::Relaxed);
            }
        }
        Self {
            metrics,
            is_publisher,
        }
    }
}

#[cfg(feature = "metrics")]
impl Drop for RtmpSessionMetrics {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        if let Some(metrics) = &self.metrics {
            if self.is_publisher {
                metrics
                    .rtmp_publishers_active
                    .fetch_sub(1, Ordering::Relaxed);
            } else {
                metrics.rtmp_players_active.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}
