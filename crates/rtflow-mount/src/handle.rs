use super::*;

/// One RFC 4585 NACK request forwarded to the sender for `track_id`.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct NackRequest {
    pub track_id: u8,
    pub sequences: Vec<u16>,
}

/// Shared per-mount state (data plane, counters, lifecycle).
#[doc(hidden)]
pub struct Mount {
    pub id: MountId,
    pub config: MountConfig,
    pub frames: Arc<frame_bus::FrameBus>,
    pub(crate) consumer_queue_capacity: usize,
    /// PLI/FIR/NACK feedback forwarded to local sources (track id).
    pub keyframe_requests: broadcast::Sender<u8>,
    /// NACK sequence lists for the interleaved sender's retransmission cache.
    pub nack_requests: broadcast::Sender<NackRequest>,
    /// Optional per-mount live NPT timeline override.
    pub timeline: Option<rtflow_rtsp::range::TimelineMode>,
    pub stats: StreamCounters,
    /// Live media description. RTMP/SRT publishers update this from
    /// sequence headers/metadata after the mount was created.
    /// Shared so control-plane readers (per request / per segment) clone an
    /// `Arc` instead of the whole description.
    pub description: std::sync::RwLock<Arc<MediaDescription>>,
    pub startup_cache: Mutex<KeyframeCache>,
    #[allow(dead_code)] // read by update_description from protocol crates
    pub startup_cache_config: crate::continuity::StartupCacheConfig,
    /// How much media a new subscriber replays before the live edge (RTP
    /// timestamp span of the startup snapshot). Defaults to [`STARTUP_WINDOW`];
    /// lowering it cuts start-up latency but makes the player wait for the
    /// next (or a requested) IDR instead of replaying cached frames.
    pub startup_window_ns: std::sync::atomic::AtomicU64,
    /// Per-track bootstrap frame: fixed slots indexed by track_id (avoids
    /// hashing + allocating on every pushed frame).
    pub bootstrap: Mutex<[Option<AccessUnit>; 256]>,
    /// Random SSRC base for this mount (RFC 3550 §5.1). Mixed with the track
    /// id by `Mount::ssrc_for` so the identity is stable for the mount's
    /// lifetime: the SDP a=ssrc advertisement (RFC 5576) at DESCRIBE, the
    /// `ssrc=` echo at SETUP and every RTP header the sender writes all name
    /// the same stream, even when DESCRIBE arrives before SETUP.
    pub(crate) ssrc_seed: u32,
    /// Expected codec per track id, for O(1) push validation without
    /// cloning the whole MediaDescription on every frame.
    pub codec_by_track: std::sync::RwLock<[Option<Codec>; 256]>,
    /// Read by feature-gated adapters (metrics exporter, RTMP/WebRTC).
    #[allow(dead_code)]
    pub event_sink: Arc<dyn EventSink>,
    pub cancel: CancellationToken,
    pub proxy_running: AtomicBool,
    pub publishers: AtomicUsize,
    pub publisher_claimed: AtomicBool,
    /// Unique active play sessions (clients) on this mount. Tracked by the
    /// RTSP session layer (one per connection, regardless of how many
    /// tracks it subscribed); `broadcast::Receiver` count counts track
    /// subscriptions instead and would show 2 for a single video+audio
    /// client.
    pub active_sessions: AtomicUsize,
    /// Signalled when `active_sessions` changes; lets file playback wait for a
    /// subscriber without polling every 20ms.
    pub subscribers_notify: tokio::sync::Notify,
    /// Signalled when the active publisher count changes (e.g. dynamic mount
    /// cleanup waits for an aborted publisher task to release its lease).
    pub publishers_notify: tokio::sync::Notify,
    /// Receivers that include an audio track. A video-only WHEP/RTSP viewer
    /// must not keep the Opus encoder running (on Hi3516CV610 the SDK Opus
    /// ADP costs ~22-28% of one A7 core). Track-specific subscriptions only
    /// increment this when the requested track is audio; the all-tracks
    /// subscriptions (HLS/FLV/DASH/recording) count it once per receiver.
    pub audio_viewers: Arc<AtomicUsize>,
    pub max_queued_bytes_per_session: usize,
    /// SDP fmtp parameters received via ANNOUNCE, keyed by track_id.
    pub announce_fmtp: Mutex<HashMap<u8, Arc<str>>>,
    /// Latest RTMP AVC/HEVC/AAC sequence headers published to this mount,
    /// keyed by track_id — so RTMP play sessions can initialize decoders
    /// before the first GOP arrives.
    /// Read by the RTMP play path (feature-gated).
    #[allow(dead_code)]
    pub rtmp_seq_headers: Mutex<HashMap<u8, Bytes>>,
    /// Payloads derived once per frame and shared by every subscriber of this
    /// mount (e.g. Annex-B → AVCC for HTTP-FLV).
    pub derived_payloads: crate::derived::DerivedPayloadCache,
    /// Per-mount cache of full RTMP video tags (header + AVCC payload) shared
    /// between all RTMP players.
    pub derived_flv_tags: crate::derived::DerivedPayloadCache,
}

/// Build the fixed codec lookup table from a media description.
#[doc(hidden)]
pub fn codec_lookup_table(description: &MediaDescription) -> [Option<Codec>; 256] {
    let mut table = [None; 256];
    for track in &description.tracks {
        if let Some(slot) = table.get_mut(track.id as usize) {
            *slot = Some(track.codec);
        }
    }
    table
}

/// Keys of frames covered by a startup snapshot.
///
/// Consumers that first drain the `startup` frames returned by
/// `Mount::subscribe_with_startup` and then read the broadcast receiver
/// will receive the same frames twice: the broadcast ring replays frames
/// that were sent before subscription. Skip any receiver frame whose
/// `(track_id, rtp_timestamp)` matches one of these keys.
pub fn startup_dedup_keys(startup: &[Arc<AccessUnit>]) -> std::collections::HashSet<(u8, u32)> {
    startup
        .iter()
        .map(|unit| (unit.track_id, unit.rtp_timestamp))
        .collect()
}

/// Stateful startup-snapshot dedup with a per-track fast path.
///
/// A plain `HashSet::contains` per frame hashes on every live frame for the
/// lifetime of the task. Duplicates of the snapshot can only appear as a
/// prefix of each track's delivery order (the ring replays in publish
/// order), so once a track delivers its first non-duplicate live frame no
/// later frame for that track can be a snapshot duplicate and the hash
/// lookup is skipped from then on.
pub struct StartupDedup {
    keys: std::collections::HashSet<(u8, u32)>,
    finished: [bool; 256],
}

impl StartupDedup {
    pub fn new(startup: &[Arc<AccessUnit>]) -> Self {
        Self {
            keys: startup_dedup_keys(startup),
            finished: [false; 256],
        }
    }

    /// True when this live frame is a replay of a startup snapshot frame.
    pub fn is_duplicate(&mut self, track_id: u8, rtp_timestamp: u32) -> bool {
        let track = track_id as usize;
        if self.finished.get(track).copied().unwrap_or(false) {
            return false;
        }
        if self.keys.contains(&(track_id, rtp_timestamp)) {
            return true;
        }
        if let Some(finished) = self.finished.get_mut(track) {
            *finished = true;
        }
        false
    }
}

/// How far back a new subscriber may start relative to the newest cached
/// frame. Bounding the startup window keeps the on-screen delay close to
/// the real-time edge instead of replaying the whole cache.
///
/// Low-latency trade-off: a fresh player first replays this window (paced
/// at media rate), so the on-screen delay equals roughly the window length
/// until it catches the live edge. 500ms keeps startup delay in the
/// sub-second range (VLC + zerolatency encoder total ~300-800ms); the
/// window still starts at the nearest keyframe so decoding is immediate.
pub const STARTUP_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

impl Drop for Mount {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.frames.close();
    }
}

impl Mount {
    fn track_is_audio(&self, track_id: u8) -> bool {
        self.description
            .read()
            .ok()
            .and_then(|d| {
                d.tracks
                    .iter()
                    .find(|t| t.id == track_id)
                    .map(|t| t.kind == rtflow_media::MediaKind::Audio)
            })
            .unwrap_or(false)
    }

    fn has_audio_track(&self) -> bool {
        self.description
            .read()
            .map(|d| {
                d.tracks
                    .iter()
                    .any(|t| t.kind == rtflow_media::MediaKind::Audio)
            })
            .unwrap_or(false)
    }

    /// Ask a local source to emit a keyframe on `track_id`.
    /// Ask local sources to produce a keyframe on `track_id`.
    #[doc(hidden)]
    pub fn request_keyframe(&self, track_id: u8) {
        let _ = self.keyframe_requests.send(track_id);
    }

    /// Cancellation token for this mount's data plane (cancelled on
    /// unregister or server shutdown).
    #[allow(dead_code)] // used by the RTSP server session layer
    /// Mount-scoped cancellation token (children of the server token).
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Publish a frame while maintaining the startup keyframe cache and the
    /// per-track bootstrap frame for new subscribers.
    pub fn publish_cached(
        &self,
        frame: AccessUnit,
    ) -> std::result::Result<usize, crate::FrameRecvError> {
        if frame.data.len() > self.max_queued_bytes_per_session {
            return Err(crate::FrameRecvError::Lagged(0));
        }
        self.auto_inject_fmtp(&frame);
        let frame = Arc::new(frame);
        // A cancelled mount (unregistered, or its server shutting down) must
        // not keep accepting data: publishers would silently write into a
        // detached mount while new registrations of the same path split the
        // stream.
        if self.cancel.is_cancelled() {
            return Err(crate::FrameRecvError::Closed);
        }
        {
            // Cache updates are best-effort: a concurrent subscriber holding
            // the lock must not block the publisher hot path, and dropping
            // one frame from the cache is harmless.
            if let Ok(mut cache) = self.startup_cache.try_lock() {
                cache.push(frame.clone());
            }
        }
        self.stats
            .add_published_bytes(u64::try_from(frame.data.len()).unwrap_or(u64::MAX));
        self.update_bootstrap(&frame);
        let result = self
            .frames
            .send(frame)
            .map(|_| self.frames.receiver_count());
        if tracing::enabled!(tracing::Level::DEBUG) && self.frames.receiver_count() == 0 {
            tracing::debug!("mount: frames.send dropped (no receivers)");
        }
        result
    }

    /// SSRC this mount's sender uses for `track_id` (RFC 3550 §5.1).
    ///
    /// Stable for the mount's lifetime and distinct per track, so the value
    /// advertised in SDP (`a=ssrc`, RFC 5576), echoed by the SETUP response
    /// (`ssrc=`) and carried in the RTP header is always the same one — a
    /// DESCRIBE that arrives before SETUP still names the real stream.
    pub fn ssrc_for(&self, track_id: u8) -> u32 {
        self.ssrc_seed ^ u32::from(track_id).rotate_left(24) ^ 0x5254_5350
    }

    /// Current media description snapshot.
    pub fn description_snapshot(&self) -> Arc<MediaDescription> {
        self.description
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replace the media description (RTMP/SRT sequence headers/metadata).
    /// Rebuilds the codec lookup table and startup cache; protocol senders
    /// take a snapshot per session/request, so this must happen before the
    /// first PLAY/segmenter subscription.
    #[allow(dead_code)] // called by RTMP/SRT ingest when those features are enabled
    pub fn update_description(
        &self,
        description: MediaDescription,
    ) -> rtflow_core::error::Result<()> {
        let mut current = self
            .description
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *current = Arc::new(description.clone());
        *self
            .codec_by_track
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = codec_lookup_table(&description);
        {
            let cache = KeyframeCache::new(&description, self.startup_cache_config)?;
            *self
                .startup_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = cache;
        }
        Ok(())
    }

    /// Keep the latest (key)frame per track for RTP-Info/SDP timing even
    /// while no subscriber is attached: PLAY answers need a rtptime base
    /// the moment a client connects, before the first GOP lands in the
    /// startup cache.
    /// Auto-inject SDP fmtp from the first keyframe carrying parameter
    /// sets (hardware encoders like HiMPP often emit SPS/PPS separated
    /// from the IDR slices). DESCRIBE merges this into the SDP when the
    /// description has no explicit fmtp. Cheap: runs on keyframes only,
    /// once per track, and also while no subscriber is attached (the
    /// very first keyframe typically arrives before the first PLAY).
    pub fn auto_inject_fmtp(&self, frame: &AccessUnit) {
        if !frame.is_keyframe {
            return;
        }
        let codec = self
            .codec_by_track
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(frame.track_id as usize)
            .copied()
            .flatten();
        let Some(codec) = codec else {
            return;
        };
        if !matches!(
            codec,
            rtflow_media::Codec::H264 | rtflow_media::Codec::H265 | rtflow_media::Codec::Opus
        ) {
            return;
        }
        {
            let lock = self
                .announce_fmtp
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if lock.contains_key(&frame.track_id) {
                return;
            }
        }
        use rtflow_media::bitstream::{
            h264_fmtp, h264_parameter_sets, h265_fmtp, h265_parameter_sets,
        };
        let fmtp = match codec {
            rtflow_media::Codec::H264 => {
                let sets = h264_parameter_sets(&frame.data);
                match (sets.sps.as_deref(), sets.pps.as_deref()) {
                    (Some(sps), Some(pps)) => Some(h264_fmtp(sps, pps)),
                    _ => None,
                }
            }
            rtflow_media::Codec::H265 => {
                let sets = h265_parameter_sets(&frame.data);
                match (
                    sets.vps.as_deref(),
                    sets.sps.as_deref(),
                    sets.pps.as_deref(),
                ) {
                    (Some(vps), Some(sps), Some(pps)) => Some(h265_fmtp(vps, sps, pps)),
                    _ => None,
                }
            }
            // RFC 7587: same parameters the WebRTC path announces.
            rtflow_media::Codec::Opus => Some("minptime=10;useinbandfec=1".to_string()),
            _ => None,
        };
        if let Some(fmtp) = fmtp {
            tracing::debug!("auto fmtp for track {}: {fmtp}", frame.track_id);
            self.announce_fmtp
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(frame.track_id, Arc::from(fmtp));
        }
    }

    pub fn update_bootstrap(&self, frame: &AccessUnit) {
        if frame.data.len() <= self.max_queued_bytes_per_session
            && (!matches!(
                frame.codec,
                rtflow_media::Codec::H264 | rtflow_media::Codec::H265
            ) || frame.is_keyframe)
            && let Ok(mut bootstrap) = self.bootstrap.try_lock()
            && let Some(slot) = bootstrap.get_mut(frame.track_id as usize)
        {
            *slot = Some(frame.clone());
        }
    }

    #[allow(dead_code)] // used by RTSP sessions when the server feature is on
    pub fn subscribe_with_startup(
        &self,
        track_id: u8,
    ) -> (crate::FrameReceiver, Vec<Arc<AccessUnit>>) {
        self.subscribe_with_startup_window(track_id, None)
    }

    /// Like [`subscribe_with_startup`](Self::subscribe_with_startup), but
    /// with an explicit replay window for this subscriber. RTSP servers can
    /// expose the window as a server option without changing the mount-wide
    /// setting used by other protocols.
    #[allow(dead_code)] // used by RTSP sessions when the server feature is on
    pub fn subscribe_with_startup_window(
        &self,
        track_id: u8,
        window: Option<std::time::Duration>,
    ) -> (crate::FrameReceiver, Vec<Arc<AccessUnit>>) {
        {
            let cache = self
                .startup_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut receiver = self.frames.subscribe();
            receiver.filter_track(track_id);
            if self.track_is_audio(track_id) {
                receiver.count_audio_viewer(self.audio_viewers.clone());
            }
            let mut startup = cache.snapshot(track_id);
            let mut bytes = startup.iter().fold(0usize, |total, frame| {
                total.saturating_add(frame.data.len())
            });
            if bytes > self.max_queued_bytes_per_session {
                // Roll off the oldest frames up to the limit instead of
                // clearing the whole snapshot (keep a decodable start).
                while bytes > self.max_queued_bytes_per_session && startup.len() > 1 {
                    bytes = bytes.saturating_sub(startup.remove(0).data.len());
                }
                while startup.first().is_some_and(|f| !f.is_keyframe) && startup.len() > 1 {
                    startup.remove(0);
                }
            }
            // Bound how far back a new subscriber starts: a snapshot that
            // reaches seconds into the past makes the on-screen delay equal
            // to the whole cached window. Keep at most STARTUP_WINDOW of
            // media, cutting at the nearest keyframe.
            if let Some(last) = startup.last() {
                let window = window.unwrap_or_else(|| {
                    std::time::Duration::from_nanos(
                        self.startup_window_ns
                            .load(std::sync::atomic::Ordering::Relaxed),
                    )
                });
                if window.is_zero() {
                    // Zero window disables replay entirely: only a
                    // keyframe exactly at the live edge may start.
                    match startup
                        .iter()
                        .position(|frame| frame.pts >= last.pts && frame.is_keyframe)
                    {
                        Some(cut) => {
                            startup.drain(..cut);
                        }
                        None => startup.clear(),
                    }
                } else {
                    // Replay span target: at least ~1.3s of media when
                    // available so stream-info probers (ffmpeg) do not
                    // wait ~1s of live media to estimate fps, while 10x
                    // paced replay keeps live-edge lag around span/10.
                    let span_target = window.max(std::time::Duration::from_millis(1300));
                    let max_span = span_target
                        .checked_add(window.saturating_mul(4))
                        .unwrap_or(span_target);
                    let choose_start = |frames: &[Arc<AccessUnit>]| -> Option<usize> {
                        let last_pts = frames.last()?.pts;
                        let cutoff = last_pts.saturating_sub(span_target);
                        frames
                            .iter()
                            .rposition(|f| f.is_keyframe && f.pts <= cutoff)
                            .filter(|&idx| {
                                frames.get(idx).is_some_and(|frame| {
                                    last_pts.saturating_sub(frame.pts) <= max_span
                                })
                            })
                            .or_else(|| {
                                frames.iter().position(|f| {
                                    f.is_keyframe && f.pts >= last_pts.saturating_sub(max_span)
                                })
                            })
                            .or_else(|| frames.iter().position(|f| f.is_keyframe))
                    };
                    // Audio aligns to the video start when the video
                    // snapshot spans back before the audio cutoff, so
                    // A/V stay in sync during paced replay.
                    let audio_anchor = if self.track_is_audio(track_id) {
                        self.description
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .tracks
                            .iter()
                            .find(|t| t.kind == rtflow_media::MediaKind::Video)
                            .map(|t| t.id)
                            .map(|video_id| cache.snapshot(video_id))
                            .and_then(|video_frames| {
                                choose_start(&video_frames)
                                    .and_then(|idx| video_frames.get(idx).map(|frame| frame.pts))
                            })
                    } else {
                        None
                    };
                    let start = match audio_anchor {
                        Some(anchor) if anchor < last.pts.saturating_sub(span_target) => startup
                            .iter()
                            .position(|f| f.pts >= anchor)
                            .or_else(|| choose_start(&startup)),
                        _ => choose_start(&startup),
                    };
                    if let Some(start) = start {
                        startup.drain(..start);
                    }
                }
            }
            // Deliberately no bootstrap fallback here: an empty snapshot
            // means "wait for the next IDR" (sender's awaiting_key gate),
            // matching surveillance-camera startup. The bootstrap frame is
            // still used for RTP-Info rtptime so the PLAY answer always
            // carries a timing base.
            (receiver, startup)
        }
    }

    /// Subscribe to live frames only, without replaying the startup keyframe
    /// cache. RTSP live playback uses this in low-latency mode: the first
    /// frame is the next live IDR rather than a possibly stale cached GOP.
    pub fn subscribe_live(&self) -> crate::FrameReceiver {
        let mut receiver = self.frames.subscribe();
        if self.has_audio_track() {
            receiver.count_audio_viewer(self.audio_viewers.clone());
        }
        receiver
    }

    /// Low-latency subscription for one track (no startup replay). Unlike
    /// [`subscribe_live`](Self::subscribe_live), a video-only track does not
    /// count as an audio viewer.
    pub fn subscribe_live_track(&self, track_id: u8) -> crate::FrameReceiver {
        let mut receiver = self.frames.subscribe();
        receiver.filter_track(track_id);
        if self.track_is_audio(track_id) {
            receiver.count_audio_viewer(self.audio_viewers.clone());
        }
        receiver
    }

    pub fn subscribe_with_all_startup(&self) -> (crate::FrameReceiver, Vec<Arc<AccessUnit>>) {
        let mut receiver = self.frames.subscribe();
        if self.has_audio_track() {
            receiver.count_audio_viewer(self.audio_viewers.clone());
        }
        {
            let cache = self
                .startup_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut startup = cache.snapshot_all();
            let mut bytes = startup.iter().fold(0usize, |total, frame| {
                total.saturating_add(frame.data.len())
            });
            if bytes > self.max_queued_bytes_per_session {
                // Roll off the oldest frames instead of clearing the snapshot.
                while bytes > self.max_queued_bytes_per_session && startup.len() > 1 {
                    bytes = bytes.saturating_sub(startup.remove(0).data.len());
                }
                while startup.first().is_some_and(|f| !f.is_keyframe) && startup.len() > 1 {
                    startup.remove(0);
                }
            }
            // Bound the startup window (see STARTUP_WINDOW).
            if let Some(last) = startup.last() {
                let cutoff = last.pts.saturating_sub(std::time::Duration::from_nanos(
                    self.startup_window_ns
                        .load(std::sync::atomic::Ordering::Relaxed),
                ));
                if let Some(cut) = startup
                    .iter()
                    .position(|frame| frame.pts >= cutoff && frame.is_keyframe)
                {
                    startup.drain(..cut);
                }
            }
            (receiver, startup)
        }
    }
}

// ---------------------------------------------------------------------------
// MountHandle (public API)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct MountHandle {
    pub path: rtflow_core::identity::MountId,
    pub description: Arc<MediaDescription>,
    pub(crate) inner: Arc<Mount>,
}

impl MountHandle {
    /// Shared mount state behind this handle (control-plane access).
    pub fn mount(&self) -> &Arc<Mount> {
        &self.inner
    }

    /// Current dynamic description (reflects RTMP/SRT sequence headers).
    pub fn description(&self) -> Arc<MediaDescription> {
        self.inner.description_snapshot()
    }

    /// Replace the media description for an ingest-created mount.
    pub fn update_description(
        &self,
        description: MediaDescription,
    ) -> rtflow_core::error::Result<()> {
        self.inner.update_description(description)
    }

    pub fn publisher(&self) -> Result<LocalPublisher> {
        match &self.inner.config {
            MountConfig::Local { .. } => {
                self.inner.publishers.fetch_add(1, Ordering::AcqRel);
            }
            MountConfig::Publisher { .. } => {
                // A claimed Publisher mount is exclusively owned by the
                // RTSP RECORD session: refuse extra publishers instead of
                // silently creating a second, interleaved stream.
                if self.inner.publisher_claimed.load(Ordering::Acquire) {
                    tracing::warn!(
                        mount = %self.inner.id,
                        "publisher attach refused: mount is claimed by an RTSP session"
                    );
                    return Err(Error::Conflict(
                        "publisher is already claimed by an RTSP session".into(),
                    ));
                }
                self.inner.publishers.fetch_add(1, Ordering::AcqRel);
            }
            #[allow(unreachable_patterns)] // only reachable with proxy/VOD mounts
            _ => {
                tracing::warn!(
                    mount = %self.inner.id,
                    "publisher attach refused: mount type does not accept publishers"
                );
                return Err(Error::Conflict("mount does not accept publishers".into()));
            }
        }
        tracing::info!(
            mount = %self.inner.id,
            publishers = self.inner.publishers.load(Ordering::Relaxed),
            "publisher attached"
        );
        Ok(LocalPublisher {
            inner: self.inner.clone(),
            active: true,
        })
    }

    /// Request a keyframe from a local source (RTCP PLI/FIR/NACK action).
    pub fn request_keyframe(&self, track_id: u8) {
        self.inner.request_keyframe(track_id);
    }

    /// Override how much media a new subscriber replays from the startup cache.
    ///
    /// A shorter window cuts start-up latency: the player then begins at the
    /// next IDR (a local source can be asked for one with
    /// [`Self::request_keyframe`]) instead of replaying up to
    /// [`STARTUP_WINDOW`] of cached frames. `Duration::ZERO` disables the
    /// replay entirely.
    pub fn set_startup_window(&self, window: std::time::Duration) {
        self.inner.startup_window_ns.store(
            window.as_nanos() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub fn subscribe(&self) -> crate::FrameReceiver {
        self.inner.frames.subscribe()
    }

    /// Subscribe to live frames together with a cached decodable stream start.
    #[allow(dead_code)] // used by RTSP sessions and HLS/HTTP-FLV adapters
    pub fn subscribe_with_startup(&self) -> (crate::FrameReceiver, Vec<Arc<AccessUnit>>) {
        self.inner.subscribe_with_all_startup()
    }

    /// Subscribe to one track with its cached decodable start. A video-only
    /// WebRTC sender must use this instead of the all-tracks subscription so
    /// the source can stop encoding audio when nobody listens to it.
    pub fn subscribe_with_startup_track(
        &self,
        track_id: u8,
    ) -> (crate::FrameReceiver, Vec<Arc<AccessUnit>>) {
        self.inner.subscribe_with_startup(track_id)
    }

    /// Receivers currently including an audio track on this mount.
    pub fn audio_viewers(&self) -> usize {
        self.inner
            .audio_viewers
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn announce_fmtp(&self) -> HashMap<u8, Arc<str>> {
        self.inner
            .announce_fmtp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Get a shared reference to the live announce_fmtp source.
    ///
    /// Unlike `announce_fmtp()` which returns a snapshot, this allows
    /// long-lived tasks to poll for updates as publishers ANNOUNCE.
    #[doc(hidden)]
    pub fn announce_fmtp_source(&self) -> Arc<Mount> {
        self.inner.clone()
    }

    /// Cancellation token tied to the mount lifetime.
    pub fn cancellation_token(&self) -> CancellationToken {
        self.inner.cancel.clone()
    }

    /// Mount path, suitable as the canonical HTTP asset prefix.
    /// Stable identity of this mount (independent of its path string).
    pub fn mount_id(&self) -> &rtflow_core::identity::MountId {
        &self.inner.id
    }

    pub fn path(&self) -> &str {
        self.inner.id.as_str()
    }

    pub fn snapshot(&self) -> MountSnapshot {
        // Unique sessions, not track subscriptions: one client with a
        // video+audio pair counts once.
        let subscribers = self.inner.active_sessions.load(Ordering::Relaxed);
        // HTTP-FLV / WS-FLV / HLS subscribers hold a broadcast receiver
        // but never register an RTSP session; a publisher's power gate
        // (`subscriber_count + broadcast_receivers == 0` → stop pushing)
        // would otherwise stall browser playback after the startup
        // snapshot. RTSP track subscriptions are included here too.
        let broadcast_receivers = self.inner.frames.receiver_count();
        let s = self.inner.stats.snapshot(subscribers);
        let (startup_cache_frames, startup_cache_bytes) = self
            .inner
            .startup_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage();
        MountSnapshot {
            subscriber_count: s.subscribers,
            broadcast_receivers,
            publisher_connected: self.inner.publishers.load(Ordering::Relaxed) > 0,
            proxy_state: match &self.inner.config {
                MountConfig::Proxy { upstream } => Some(upstream.state()),
                _ => None,
            },
            stats: s,
            startup_cache_frames,
            startup_cache_bytes,
            consumer_queue_capacity: self.inner.consumer_queue_capacity,
        }
    }
}
