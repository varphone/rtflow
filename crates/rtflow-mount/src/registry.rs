use super::*;

// ---------------------------------------------------------------------------
// MountRegistry
// ---------------------------------------------------------------------------

/// Publish fence hook: returns true when a path must not accept a
/// new Publisher registration (served by a higher-order peer).
pub type PublishFence = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Publish steering hook: given a gated/fenced mount path, return
/// a redirect Location URL on another node, if any.
pub type PublishSteering = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Shared mount registry accessible by all protocol servers.
pub struct MountRegistry {
    mounts: RwLock<HashMap<MountId, Arc<Mount>>>,
    max_mounts: usize,
    /// Global metrics registry mirrored by every mount created through
    /// this registry (R12: frame counters were previously only wired for
    /// mounts registered via RtspServer, leaving RTMP/SRT/gateway mounts
    /// invisible in /metrics).
    /// HA publish gate: when false (standby), Publisher mount
    /// registrations are rejected with Conflict until promotion.
    publish_active: RwLock<bool>,
    global: Option<Arc<rtflow_core::metrics::MetricsRegistry>>,
    event_sink: std::sync::Mutex<Option<Arc<dyn EventSink>>>,
    publish_fence: std::sync::Mutex<Option<PublishFence>>,
    publish_steering: std::sync::Mutex<Option<PublishSteering>>,
}

/// Default per-consumer buffering limit (bytes) applied to every mount
/// unless overridden via [`MountOptions`] or the server/gateway config.
pub const DEFAULT_MAX_QUEUED_BYTES_PER_SESSION: usize = 4 * 1024 * 1024;
/// Hard upper bound for the per-mount broadcast ring. A configuration typo
/// must not allocate an unbounded queue.
pub const MAX_CONSUMER_QUEUE_CAPACITY: usize = 4096;

/// Random per-mount SSRC base (RFC 3550 §5.1): two mounts (and two servers on
/// one network) must not mint the same stream identity. Falls back to the
/// clock only when the OS RNG is unavailable; a predictable start is still
/// better than panicking a live mount.
fn random_ssrc_seed() -> u32 {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_ok() {
        return u32::from_le_bytes(bytes);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    (now.as_nanos() as u32) ^ (std::process::id() << 16)
}

/// Per-mount tuning knobs for [`MountRegistry::register_with`].
///
/// All fields are optional; `None` falls back to the defaults that
/// [`MountRegistry::register`] historically used, so existing callers keep
/// identical behavior.
#[derive(Default, Clone)]
#[non_exhaustive]
pub struct MountOptions {
    /// Capacity (frames) of the per-mount broadcast ring. Slow consumers
    /// lag and recover; the broadcaster never blocks the encoder.
    pub consumer_queue_capacity: Option<usize>,
    /// Frame-size budget used by senders and startup snapshots. This is not
    /// a full broadcast-ring byte budget yet; size the ring together with
    /// the expected frame size.
    pub max_queued_bytes_per_session: Option<usize>,
    /// Sink for mount lifecycle/stream events; `None` → no-op sink.
    pub event_sink: Option<Arc<dyn EventSink>>,
    /// Startup (keyframe) cache policy for every mount type; `None` uses
    /// the server default.
    pub startup_cache_config: Option<crate::continuity::StartupCacheConfig>,
    /// Per-mount override of the server's live NPT timeline mode.
    pub timeline: Option<rtflow_rtsp::range::TimelineMode>,
    /// Parent cancellation token. Server-owned mounts pass a child token so
    /// `RtspServer::shutdown` also stops file demuxers/proxies; standalone
    /// registries may leave this `None`.
    pub cancel: Option<CancellationToken>,
}

impl std::fmt::Debug for MountOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("MountOptions");
        debug
            .field("consumer_queue_capacity", &self.consumer_queue_capacity)
            .field(
                "max_queued_bytes_per_session",
                &self.max_queued_bytes_per_session,
            )
            .field("event_sink", &self.event_sink.as_ref().map(|_| "<sink>"))
            .field("timeline", &self.timeline)
            .field("cancel", &self.cancel.is_some());
        debug.field("startup_cache_config", &self.startup_cache_config);
        debug.finish()
    }
}

pub struct MountOptionsBuilder {
    options: MountOptions,
}

impl MountOptions {
    pub fn builder() -> MountOptionsBuilder {
        MountOptionsBuilder {
            options: MountOptions::default(),
        }
    }
}

impl MountOptionsBuilder {
    pub fn consumer_queue_capacity(mut self, value: usize) -> Self {
        self.options.consumer_queue_capacity = Some(value);
        self
    }

    pub fn max_queued_bytes_per_session(mut self, value: usize) -> Self {
        self.options.max_queued_bytes_per_session = Some(value);
        self
    }

    pub fn event_sink(mut self, value: Arc<dyn EventSink>) -> Self {
        self.options.event_sink = Some(value);
        self
    }

    pub fn startup_cache_config(mut self, value: crate::continuity::StartupCacheConfig) -> Self {
        self.options.startup_cache_config = Some(value);
        self
    }

    pub fn timeline(mut self, value: rtflow_rtsp::range::TimelineMode) -> Self {
        self.options.timeline = Some(value);
        self
    }

    pub fn cancel(mut self, value: CancellationToken) -> Self {
        self.options.cancel = Some(value);
        self
    }

    pub fn build(self) -> MountOptions {
        self.options
    }
}

impl MountRegistry {
    pub fn new(max_mounts: usize) -> Self {
        Self {
            mounts: RwLock::new(HashMap::new()),
            max_mounts,
            global: None,
            publish_active: RwLock::new(true),
            event_sink: std::sync::Mutex::new(None),
            publish_fence: std::sync::Mutex::new(None),
            publish_steering: std::sync::Mutex::new(None),
        }
    }

    /// Whether Publisher registrations are currently accepted (HA gate).
    pub fn publish_active(&self) -> bool {
        *self
            .publish_active
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Open or close the HA publish gate (standby promotion/demotion).
    pub fn set_publish_active(&self, active: bool) {
        *self
            .publish_active
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = active;
    }

    /// Install a publish fence consulted on Publisher registration:
    /// when the hook returns true for a path, registration is
    /// rejected with Conflict (a higher-order active peer already
    /// serves the path). HA split-brain fencing hook.
    pub fn set_publish_fence(&self, fence: PublishFence) {
        *self
            .publish_fence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(fence);
    }

    /// Whether publish registration for `path` is currently fenced
    /// by the installed hook (false when no hook is installed).
    pub fn publish_fenced(&self, path: &str) -> bool {
        let hook = self
            .publish_fence
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        hook.is_some_and(|fence| fence(path))
    }

    /// Install the publish steering hook consulted when a Publisher
    /// registration is rejected by the HA gate or fence (RTSP
    /// ANNOUNCE and WHIP answer 302 to the returned Location).
    pub fn set_publish_steering(&self, steering: PublishSteering) {
        *self
            .publish_steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(steering);
    }

    /// Steering Location for a gated/fenced publish path, if any.
    pub fn publish_steering_target(&self, path: &str) -> Option<String> {
        let hook = self
            .publish_steering
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        hook.and_then(|steering| steering(path))
    }

    /// Cancel every Publisher mount with a connected publisher
    /// (HA demotion drain: existing sessions keep flowing during
    /// the grace window, then publishers reconnect to the new
    /// active instance). Returns how many mounts were cancelled.
    pub fn drain_publishers(&self) -> usize {
        let mounts = self
            .mounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut drained = 0usize;
        for mount in mounts.values() {
            if matches!(mount.config, MountConfig::Publisher { .. })
                && mount.publishers.load(std::sync::atomic::Ordering::Relaxed) > 0
            {
                mount.cancel.cancel();
                drained = drained.saturating_add(1);
            }
        }
        drained
    }

    /// Mirror per-mount frame counters into a global metrics registry.
    /// Must be called before mounts are registered.
    pub fn attach_global(&mut self, registry: Arc<rtflow_core::metrics::MetricsRegistry>) {
        self.global = Some(registry);
    }

    /// Set the sink receiving mount lifecycle events (Registered /
    /// Unregistered) for every mount entering or leaving this
    /// registry, regardless of which protocol server created it.
    /// The RTSP server installs its configured sink at bind time.
    pub fn set_event_sink(&self, sink: Arc<dyn EventSink>) {
        *self
            .event_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sink);
    }

    fn emit_mount(&self, event: rtflow_core::observe::MountEvent) {
        let sink = self
            .event_sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(sink) = sink {
            sink.record(&rtflow_core::observe::FrameworkEvent::Mount(event));
        }
    }

    /// Insert a pre-built mount. Returns error on conflict or limit.
    #[doc(hidden)]
    pub fn insert(&self, path: Arc<str>, mount: Arc<Mount>) -> Result<()> {
        let id = MountId::from(path);
        let mut mounts = self
            .mounts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if mounts.contains_key(&id) {
            return Err(Error::Conflict(id.to_string()));
        }
        if mounts.len() >= self.max_mounts {
            return Err(Error::Limit("mounts"));
        }
        mounts.insert(id.clone(), mount);
        drop(mounts);
        self.emit_mount(rtflow_core::observe::MountEvent::Registered { id });
        Ok(())
    }

    #[doc(hidden)]
    pub fn remove(&self, path: &str) -> Option<Arc<Mount>> {
        let removed = self
            .mounts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(path);
        if let Some(mount) = &removed {
            self.emit_mount(rtflow_core::observe::MountEvent::Unregistered {
                id: mount.id.clone(),
            });
        }
        removed
    }

    /// Shared mount state for `path` (control-plane access).
    #[doc(hidden)]
    pub fn get(&self, path: &str) -> Option<Arc<Mount>> {
        self.mounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .cloned()
    }

    /// Number of currently registered mounts.
    pub fn len(&self) -> usize {
        self.mounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Cancel every mount's data plane and drop the registry entries.
    /// Protocol servers call this on shutdown; the mount handles held by
    /// callers become detached but their broadcast receivers close when
    /// those handles are dropped.
    pub fn cancel_all(&self) {
        let ids: Vec<MountId> = {
            let mut mounts = self
                .mounts
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let ids = mounts.keys().cloned().collect();
            for mount in mounts.values() {
                mount.cancel.cancel();
            }
            mounts.clear();
            ids
        };
        for id in ids {
            self.emit_mount(rtflow_core::observe::MountEvent::Unregistered { id });
        }
    }

    /// List all registered mounts in stable path order.
    pub fn paths(&self) -> Vec<MountId> {
        let mut paths = self
            .mounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        paths.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        paths
    }

    /// Find the mount whose path is the longest prefix of `requested`.
    #[allow(dead_code)] // used by the RTSP server
    /// Longest registered path that prefixes `requested`.
    #[doc(hidden)]
    pub fn find_longest_prefix(&self, requested: &str) -> Option<(MountId, Arc<Mount>)> {
        let mounts = self
            .mounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Exact match is the overwhelmingly common case: O(1) hash lookup
        // instead of a linear prefix scan over every registered mount.
        if let Some((path, mount)) = mounts.get_key_value(&MountId::new(requested)) {
            return Some((path.clone(), mount.clone()));
        }
        mounts
            .iter()
            .filter(|(path, _)| {
                requested
                    .strip_prefix(path.as_str())
                    .is_some_and(|suffix| suffix.starts_with('/'))
            })
            .max_by_key(|(path, _)| path.as_str().len())
            .map(|(path, mount)| (path.clone(), mount.clone()))
    }

    /// Register a new mount from a config with default options. Returns a
    /// handle on success.
    pub fn register(&self, path: Arc<str>, config: MountConfig) -> Result<MountHandle> {
        self.register_with(path, config, MountOptions::default())
    }

    /// Register a new mount from a config plus per-mount tuning options
    /// (queue capacity, event sink, startup cache policy). Returns a
    /// handle on success.
    ///
    /// This is the single construction path for `Mount`: protocol servers
    /// (RTSP via `register_mount`, RTMP, SRT) and the multi-protocol
    /// gateway all funnel through it, so every mount gets identical
    /// wiring for stats, startup cache and lifecycle.
    pub fn register_with(
        &self,
        path: Arc<str>,
        config: MountConfig,
        options: MountOptions,
    ) -> Result<MountHandle> {
        if !path.starts_with('/') {
            return Err(Error::InvalidConfig(
                "mount path must start with '/'".into(),
            ));
        }
        if matches!(config, MountConfig::Publisher { .. }) && !self.publish_active() {
            return Err(Error::Conflict(
                "standby: publish registration disabled until HA promotion".into(),
            ));
        }
        if matches!(config, MountConfig::Publisher { .. }) && self.publish_fenced(&path) {
            return Err(Error::Conflict(format!(
                "fenced: path {path} is served by a higher-order active peer"
            )));
        }
        let description = description_for(&config)?;
        let queue_capacity = options
            .consumer_queue_capacity
            .unwrap_or(256)
            .clamp(1, MAX_CONSUMER_QUEUE_CAPACITY);
        let max_bytes = options
            .max_queued_bytes_per_session
            .unwrap_or(DEFAULT_MAX_QUEUED_BYTES_PER_SESSION);
        let frames = FrameBus::new(queue_capacity, max_bytes);
        let (keyframe_requests, _) = broadcast::channel(16);
        let (nack_requests, _) = broadcast::channel(64);
        let startup_cache = KeyframeCache::new(
            &description,
            options.startup_cache_config.unwrap_or_default(),
        )?;
        let mount = Arc::new(Mount {
            id: MountId::from(path.clone()),
            config,
            frames,
            consumer_queue_capacity: queue_capacity,
            keyframe_requests,
            nack_requests,
            timeline: options.timeline,
            stats: {
                #[cfg_attr(not(feature = "metrics"), allow(unused_mut))]
                let mut counters = StreamCounters::default();
                if let Some(global) = &self.global {
                    counters.attach_global(global.clone());
                } else if let Some(sink) = &options.event_sink {
                    // Gateway-style registries carry metrics through the
                    // event sink instead of a registry-global handle.
                    if let Some(registry) = rtflow_core::metrics::registry_from_sink(sink) {
                        counters.attach_global(registry);
                    }
                }
                counters
            },
            description: std::sync::RwLock::new(Arc::new(description.clone())),
            startup_cache: Mutex::new(startup_cache),
            startup_cache_config: options.startup_cache_config.unwrap_or_default(),
            startup_window_ns: std::sync::atomic::AtomicU64::new(
                crate::STARTUP_WINDOW.as_nanos() as u64
            ),
            bootstrap: Mutex::new(std::array::from_fn(|_| None)),
            ssrc_seed: random_ssrc_seed(),
            codec_by_track: std::sync::RwLock::new(codec_lookup_table(&description)),
            event_sink: options
                .event_sink
                .unwrap_or_else(|| Arc::new(rtflow_core::observe::NoopEventSink)),
            cancel: options.cancel.unwrap_or_default(),
            proxy_running: AtomicBool::new(false),
            publishers: AtomicUsize::new(0),
            publisher_claimed: AtomicBool::new(false),
            active_sessions: AtomicUsize::new(0),
            subscribers_notify: tokio::sync::Notify::new(),
            publishers_notify: tokio::sync::Notify::new(),
            audio_viewers: Arc::new(AtomicUsize::new(0)),
            max_queued_bytes_per_session: max_bytes,
            announce_fmtp: Mutex::new(HashMap::new()),
            rtmp_seq_headers: Mutex::new(HashMap::new()),
            // Two frames: enough for the frame currently being fanned out
            // plus one in flight, without pinning a visible amount of memory.
            derived_payloads: crate::derived::DerivedPayloadCache::new(2),
            derived_flv_tags: crate::derived::DerivedPayloadCache::new(2),
        });
        self.insert(path.clone(), mount.clone())?;
        Ok(MountHandle {
            path: MountId::from(path),
            description: Arc::new(description),
            inner: mount,
        })
    }

    /// Get a mount handle by path.
    pub fn get_handle(&self, path: &str) -> Option<MountHandle> {
        self.get(path).map(|mount| {
            let description = mount.description_snapshot();
            MountHandle {
                path: mount.id.clone(),
                description,
                inner: mount,
            }
        })
    }

    /// Remove a mount from the registry and cancel its data plane.
    ///
    /// Protocol servers (RTMP/SRT) must call this when the publishing
    /// session that created the mount ends, otherwise every distinct
    /// stream path permanently consumes one of the `max_mounts` slots.
    pub fn unregister(&self, path: &str) -> Option<MountHandle> {
        let removed = self.remove(path)?;
        removed.cancel.cancel();
        tracing::info!(path, "mount unregistered");
        Some(MountHandle {
            path: removed.id.clone(),
            description: Arc::new(description_for(&removed.config).unwrap_or_else(|_| {
                MediaDescription {
                    session_name: path.into(),
                    tracks: Vec::new(),
                    connection: None,
                }
            })),
            inner: removed,
        })
    }

    /// Paths originated locally: connected publishers and local
    /// (file/VOD) mounts. Proxy mounts are never origins. Used as
    /// relay anchors by cluster relay chaining.
    pub fn origin_paths(&self) -> Vec<String> {
        let mounts = self
            .mounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mounts
            .values()
            .filter(|mount| match &mount.config {
                MountConfig::Publisher { .. } => {
                    mount.publishers.load(std::sync::atomic::Ordering::Relaxed) > 0
                }
                MountConfig::Local { .. } | MountConfig::Vod { .. } => true,
                MountConfig::Proxy { .. } => false,
            })
            .map(|mount| mount.id.as_str().to_string())
            .collect()
    }

    /// Snapshot all registered mounts (identity + stats).
    pub fn snapshots(&self) -> Vec<(MountId, MountSnapshot)> {
        let mut snapshots = self
            .mounts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(path, mount)| {
                let handle = MountHandle {
                    path: path.clone(),
                    description: Arc::new(MediaDescription {
                        session_name: path.as_str().into(),
                        tracks: Vec::new(),
                        connection: None,
                    }),
                    inner: mount.clone(),
                };
                (path.clone(), handle.snapshot())
            })
            .collect::<Vec<_>>();
        snapshots.sort_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
        snapshots
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(path: &str) -> rtflow_media::MediaDescription {
        rtflow_media::MediaDescription::new(
            path,
            vec![rtflow_media::TrackDescription::h264_video(
                0,
                &[],
                &[],
                640,
                360,
                30,
            )],
        )
    }

    #[test]
    fn longest_prefix_respects_path_boundaries() {
        let registry = MountRegistry::new(4);
        registry
            .register(
                Arc::from("/cam"),
                MountConfig::Local {
                    description: local("cam"),
                },
            )
            .unwrap();
        registry
            .register(
                Arc::from("/cam/main"),
                MountConfig::Local {
                    description: local("main"),
                },
            )
            .unwrap();
        let (path, _) = registry
            .find_longest_prefix("/cam/main/track0")
            .expect("prefix");
        assert_eq!(path.as_str(), "/cam/main");
        assert!(registry.find_longest_prefix("/camera").is_none());
    }

    #[test]
    fn paths_are_sorted_and_cancel_all_clears() {
        let registry = MountRegistry::new(4);
        for path in ["/b", "/a"] {
            registry
                .register(
                    Arc::from(path),
                    MountConfig::Local {
                        description: local(path),
                    },
                )
                .unwrap();
        }
        assert_eq!(
            registry
                .paths()
                .iter()
                .map(|id| id.as_str())
                .collect::<Vec<_>>(),
            vec!["/a", "/b"]
        );
        let handle = registry.get_handle("/a").unwrap();
        registry.cancel_all();
        assert!(handle.cancellation_token().is_cancelled());
        assert!(registry.is_empty());
    }

    #[tokio::test]
    async fn dropping_mount_closes_frame_subscribers() {
        let registry = MountRegistry::new(1);
        let handle = registry
            .register(
                Arc::from("/close"),
                MountConfig::Local {
                    description: local("close"),
                },
            )
            .unwrap();
        let mut receiver = handle.subscribe();
        drop(handle);
        drop(registry);
        assert!(matches!(
            receiver.recv().await,
            Err(crate::FrameRecvError::Closed)
        ));
    }

    #[test]
    fn queue_capacity_is_clamped() {
        let registry = MountRegistry::new(1);
        let handle = registry
            .register_with(
                Arc::from("/capacity"),
                MountConfig::Local {
                    description: local("capacity"),
                },
                MountOptions::builder()
                    .consumer_queue_capacity(usize::MAX)
                    .build(),
            )
            .unwrap();
        assert_eq!(
            handle.snapshot().consumer_queue_capacity,
            MAX_CONSUMER_QUEUE_CAPACITY
        );
    }

    #[test]
    fn oversized_frame_is_dropped_before_broadcast() {
        let registry = MountRegistry::new(1);
        let handle = registry
            .register_with(
                Arc::from("/oversized"),
                MountConfig::Local {
                    description: local("oversized"),
                },
                MountOptions::builder()
                    .max_queued_bytes_per_session(4)
                    .build(),
            )
            .unwrap();
        let publisher = handle.publisher().unwrap();
        let frame = rtflow_media::AccessUnit {
            nal_offsets: None,
            track_id: 0,
            codec: rtflow_media::Codec::H264,
            pts: std::time::Duration::ZERO,
            dts: None,
            rtp_timestamp: 0,
            is_keyframe: true,
            data: bytes::Bytes::from_static(b"12345"),
        };
        assert_eq!(publisher.try_push(frame).unwrap(), PushResult::Dropped);
        assert_eq!(handle.snapshot().stats.dropped_frames, 1);
    }

    #[test]
    fn mount_options_builder_sets_values() {
        let options = MountOptions::builder()
            .consumer_queue_capacity(32)
            .max_queued_bytes_per_session(1024)
            .timeline(rtflow_rtsp::range::TimelineMode::Absolute {
                offset: std::time::Duration::from_secs(10),
            })
            .build();
        assert_eq!(options.consumer_queue_capacity, Some(32));
        assert_eq!(options.max_queued_bytes_per_session, Some(1024));
        assert!(matches!(
            options.timeline,
            Some(rtflow_rtsp::range::TimelineMode::Absolute { .. })
        ));
    }
}

#[cfg(test)]
mod ha_gate_tests {
    use super::*;

    fn publisher_config() -> MountConfig {
        MountConfig::Publisher {
            description: rtflow_media::MediaDescription {
                session_name: "ha-test".into(),
                connection: None,
                tracks: Vec::new(),
            },
            allow_replace_after_disconnect: false,
        }
    }

    #[test]
    fn standby_gate_rejects_publisher_registration() {
        let registry = MountRegistry::new(16);
        registry.set_publish_active(false);
        let err = match registry.register("/live/x".into(), publisher_config()) {
            Ok(_) => panic!("standby registration must fail"),
            Err(error) => error,
        };
        assert!(err.to_string().contains("standby"), "gate error: {err}");
        registry.set_publish_active(true);
        let handle = registry.register("/live/x".into(), publisher_config());
        assert!(
            handle.is_ok(),
            "active registration should succeed: {:?}",
            handle.err()
        );
    }

    #[test]
    fn drain_publishers_cancels_connected_publisher_mounts() {
        let registry = MountRegistry::new(16);
        let handle = registry
            .register("/live/drain".into(), publisher_config())
            .unwrap();
        let _publisher = handle.publisher().unwrap();
        assert_eq!(registry.drain_publishers(), 1);
        assert!(handle.mount().cancel.is_cancelled());
        assert_eq!(registry.drain_publishers(), 1);
    }

    #[test]
    fn mount_lifecycle_events_pair_up() {
        use rtflow_core::observe::{EventSink, FrameworkEvent, MountEvent};
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct CountingSink {
            registered: AtomicUsize,
            unregistered: AtomicUsize,
        }
        impl EventSink for CountingSink {
            fn record(&self, event: &FrameworkEvent) {
                match event {
                    FrameworkEvent::Mount(MountEvent::Registered { .. }) => {
                        self.registered.fetch_add(1, Ordering::Relaxed);
                    }
                    FrameworkEvent::Mount(MountEvent::Unregistered { .. }) => {
                        self.unregistered.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        let sink = Arc::new(CountingSink::default());
        let registry = MountRegistry::new(16);
        registry.set_event_sink(sink.clone());
        let handle = registry
            .register("/live/lifecycle".into(), publisher_config())
            .unwrap();
        let _publisher = handle.publisher().unwrap();
        assert_eq!(sink.registered.load(Ordering::Relaxed), 1);
        assert_eq!(sink.unregistered.load(Ordering::Relaxed), 0);
        assert!(registry.unregister("/live/lifecycle").is_some());
        assert!(registry.unregister("/live/lifecycle").is_none());
        assert_eq!(sink.unregistered.load(Ordering::Relaxed), 1);
        drop(handle);
    }

    #[test]
    fn publish_fence_rejects_only_fenced_paths() {
        let registry = MountRegistry::new(16);
        registry.set_publish_fence(Arc::new(|path: &str| path == "/live/fenced"));
        match registry.register("/live/fenced".into(), publisher_config()) {
            Ok(_) => panic!("fenced registration must fail"),
            Err(error) => assert!(
                error.to_string().contains("fenced"),
                "gate error must mention fence: {error}"
            ),
        }
        assert!(registry.publish_fenced("/live/fenced"));
        assert!(!registry.publish_fenced("/live/open"));
        assert!(
            registry
                .register("/live/open".into(), publisher_config())
                .is_ok()
        );
    }
}
