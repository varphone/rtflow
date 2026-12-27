use super::*;
use rtflow_rtsp::range::TimelineMode;

#[derive(Clone)]
#[non_exhaustive]
pub struct ServerConfig {
    pub listen: SocketAddr,
    pub session_timeout: Duration,
    pub max_rtsp_header_bytes: usize,
    pub max_rtsp_body_bytes: usize,
    pub max_sessions: usize,
    pub udp_port_range: Option<RangeInclusive<u16>>,
    /// Receive buffer per UDP RTP/RTCP socket (bytes). The kernel may round
    /// this up (Linux doubles it); embedded deployments should lower it.
    pub udp_recv_buffer: usize,
    /// Startup keyframe cache policy applied to non-proxy mounts.
    pub startup_cache: StartupCacheConfig,
    /// Replay the cached GOP to a new RTSP player. `false` matches the C
    /// firmware's low-latency PLAY: start from the next live IDR instead of
    /// showing frames from a stale snapshot.
    pub startup_replay: bool,
    /// Maximum media time replayed to a new player when [`Self::startup_replay`]
    /// is enabled. Defaults to [`rtflow_mount::STARTUP_WINDOW`] (500 ms); zero
    /// keeps only a keyframe at the live edge, which normally means waiting
    /// for the next IDR. Larger windows trade start-up latency for a longer
    /// decodable replay.
    pub startup_window: Duration,
    /// NPT origin for live PLAY responses.
    pub timeline: TimelineMode,
    pub consumer_queue_capacity: usize,
    /// Interval between RTCP sender/receiver reports on a playing session.
    pub rtcp_report_interval: Duration,
    /// Advertise and use RFC 4588 RTX for video tracks.
    pub rtx: bool,
    pub no_subscriber_grace: Duration,
    pub shutdown_grace: Duration,
    /// Allow ANNOUNCE to create a Publisher mount for an unregistered path.
    /// Off by default so existing deployments keep a closed path allowlist.
    pub dynamic_publishers: bool,
    pub authenticator: Arc<dyn Authenticator>,
    pub resource_limits: ResourceLimits,
    pub event_sink: Arc<dyn EventSink>,
    pub security: SecurityConfig,
    #[cfg(feature = "tls")]
    pub tls: Option<TlsServerConfig>,
    /// Correction from the device clock to UTC, in seconds east of UTC.
    ///
    /// Embedded boards have no tzdata and keep *local* time in the system
    /// clock (`settimeofday(utc + offset)`), while RFC 2326 `Date` headers
    /// and RTCP sender reports must be UTC. Every generated timestamp has
    /// this offset subtracted. 0 keeps the system clock as UTC, which is
    /// what a host build does.
    ///
    /// This is only the **initial** value: [`RtspServer::bind`] publishes it
    /// through [`rtflow_rtsp::set_utc_offset_secs`], and runtime timestamps
    /// (Date, sender-report anchors, `TimelineMode::Unix`) read that
    /// process-wide value when they are produced. An application that lets
    /// the user change the timezone at runtime calls
    /// [`rtflow_rtsp::set_utc_offset_secs`] again — no rebind needed.
    pub utc_offset_secs: i64,
}
impl std::fmt::Debug for ServerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("ServerConfig");
        debug
            .field("listen", &self.listen)
            .field("session_timeout", &self.session_timeout)
            .field("max_rtsp_header_bytes", &self.max_rtsp_header_bytes)
            .field("max_rtsp_body_bytes", &self.max_rtsp_body_bytes)
            .field("max_sessions", &self.max_sessions)
            .field("udp_port_range", &self.udp_port_range)
            .field("udp_recv_buffer", &self.udp_recv_buffer)
            .field("startup_cache", &self.startup_cache)
            .field("startup_replay", &self.startup_replay)
            .field("startup_window", &self.startup_window)
            .field("timeline", &self.timeline)
            .field("consumer_queue_capacity", &self.consumer_queue_capacity)
            .field("rtcp_report_interval", &self.rtcp_report_interval)
            .field("rtx", &self.rtx)
            .field("no_subscriber_grace", &self.no_subscriber_grace)
            .field("shutdown_grace", &self.shutdown_grace)
            .field("dynamic_publishers", &self.dynamic_publishers)
            .field("authenticator", &"<authenticator>")
            .field("resource_limits", &self.resource_limits)
            .field("event_sink", &"<sink>")
            .field("security", &self.security);
        debug.field("utc_offset_secs", &self.utc_offset_secs);
        #[cfg(feature = "tls")]
        debug.field("tls", &self.tls.is_some());
        debug.finish()
    }
}

impl ServerConfig {
    pub fn new(listen: SocketAddr) -> Self {
        Self {
            listen,
            session_timeout: Duration::from_secs(60),
            max_rtsp_header_bytes: 16 * 1024,
            max_rtsp_body_bytes: 256 * 1024,
            max_sessions: 256,
            udp_port_range: None,
            udp_recv_buffer: 4 * 1024 * 1024,
            startup_cache: StartupCacheConfig::default(),
            startup_replay: true,
            startup_window: rtflow_mount::STARTUP_WINDOW,
            timeline: TimelineMode::Relative,
            consumer_queue_capacity: 256,
            // 2 秒一次 SR（原来是 5 秒）：客户端更快建立 NTP↔RTP 映射，
            // VLC 不必长期维持保守缓冲；与 C 版（已改 2 秒）一致。
            rtcp_report_interval: Duration::from_secs(2),
            rtx: false,
            no_subscriber_grace: Duration::from_secs(5),
            shutdown_grace: Duration::from_secs(5),
            dynamic_publishers: false,
            authenticator: Arc::new(AllowAll),
            resource_limits: ResourceLimits::default(),
            event_sink: Arc::new(NoopEventSink),
            security: SecurityConfig::default(),
            utc_offset_secs: 0,
            #[cfg(feature = "tls")]
            tls: None,
        }
    }

    /// Memory-constrained embedded preset: small UDP socket buffers, fewer
    /// sessions/tracks and a 512 KiB startup-cache budget per mount.
    pub fn embedded(listen: SocketAddr) -> Self {
        let mut config = Self::new(listen);
        config.udp_recv_buffer = 256 * 1024;
        config.max_sessions = 32;
        config.consumer_queue_capacity = 64;
        config.no_subscriber_grace = Duration::from_secs(2);
        config.resource_limits.max_sessions_per_ip = 8;
        config.resource_limits.max_tracks_per_session = 8;
        config.startup_cache.max_bytes = 512 * 1024;
        config.startup_cache.max_bytes_total = 512 * 1024;
        config.startup_cache.max_frames_per_track = 64;
        config
    }

    pub fn builder(listen: SocketAddr) -> ServerConfigBuilder {
        ServerConfigBuilder {
            config: Self::new(listen),
        }
    }

    pub fn validate(&self) -> std::result::Result<(), ConfigError> {
        let positive = [
            (self.max_rtsp_header_bytes, "RTSP header bytes"),
            (self.max_rtsp_body_bytes, "RTSP body bytes"),
            (self.max_sessions, "RTSP sessions"),
            (self.udp_recv_buffer, "UDP receive buffer"),
            (self.consumer_queue_capacity, "consumer queue capacity"),
            (self.resource_limits.max_sessions_per_ip, "sessions per IP"),
            (self.resource_limits.max_mounts, "mounts"),
            (
                self.resource_limits.max_tracks_per_session,
                "tracks per session",
            ),
            (
                self.resource_limits.max_interleaved_frame_bytes,
                "interleaved frame bytes",
            ),
            (
                self.resource_limits.max_queued_bytes_per_session,
                "queued bytes per session",
            ),
        ];
        if let Some((_, name)) = positive.into_iter().find(|(value, _)| *value == 0) {
            return Err(ConfigError::Zero(name));
        }
        if self.session_timeout == Duration::ZERO {
            return Err(ConfigError::Zero("session timeout"));
        }
        if self.shutdown_grace == Duration::ZERO {
            return Err(ConfigError::Zero("shutdown grace"));
        }
        if self.rtcp_report_interval == Duration::ZERO {
            return Err(ConfigError::Zero("RTCP report interval"));
        }
        if self
            .udp_port_range
            .as_ref()
            .is_some_and(|range| range.start() >= range.end())
        {
            return Err(ConfigError::Invalid(
                "UDP port range must contain an RTP/RTCP pair",
            ));
        }
        if let Some(rate_limit) = self.security.connection_rate_limit {
            rate_limit
                .validate()
                .map_err(|_| ConfigError::Invalid("invalid connection rate limit"))?;
        }
        #[cfg(feature = "tls")]
        if self
            .tls
            .as_ref()
            .is_some_and(|tls| tls.handshake_timeout == Duration::ZERO)
        {
            return Err(ConfigError::Zero("TLS handshake timeout"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ResourceLimits {
    pub max_sessions_per_ip: usize,
    pub max_mounts: usize,
    pub max_tracks_per_session: usize,
    pub max_interleaved_frame_bytes: usize,
    pub max_queued_bytes_per_session: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_sessions_per_ip: 32,
            max_mounts: 1_024,
            max_tracks_per_session: 16,
            max_interleaved_frame_bytes: 65_536,
            max_queued_bytes_per_session: rtflow_mount::DEFAULT_MAX_QUEUED_BYTES_PER_SESSION,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ConfigError {
    Zero(&'static str),
    Invalid(&'static str),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Zero(name) => write!(formatter, "{name} must be greater than zero"),
            Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<ConfigError> for Error {
    fn from(error: ConfigError) -> Self {
        match error {
            ConfigError::Zero(name) => Self::Limit(name),
            ConfigError::Invalid(message) => Self::Rtsp(message.into()),
        }
    }
}

pub struct ServerConfigBuilder {
    config: ServerConfig,
}

impl ServerConfigBuilder {
    pub fn session_timeout(mut self, value: Duration) -> Self {
        self.config.session_timeout = value;
        self
    }

    pub fn max_sessions(mut self, value: usize) -> Self {
        self.config.max_sessions = value;
        self
    }

    pub fn consumer_queue_capacity(mut self, value: usize) -> Self {
        self.config.consumer_queue_capacity = value;
        self
    }

    pub fn udp_port_range(mut self, value: RangeInclusive<u16>) -> Self {
        self.config.udp_port_range = Some(value);
        self
    }

    /// Set the per-socket UDP receive buffer (bytes).
    pub fn udp_recv_buffer(mut self, value: usize) -> Self {
        self.config.udp_recv_buffer = value;
        self
    }

    /// Set how live PLAY reports Normal Play Time.
    pub fn timeline(mut self, value: TimelineMode) -> Self {
        self.config.timeline = value;
        self
    }

    /// Set the startup cache policy for non-proxy mounts.
    pub fn startup_cache(mut self, value: StartupCacheConfig) -> Self {
        self.config.startup_cache = value;
        self
    }

    /// Whether a new RTSP player replays the mount's startup keyframe cache.
    pub fn startup_replay(mut self, value: bool) -> Self {
        self.config.startup_replay = value;
        self
    }

    /// Set the maximum media time replayed to a new RTSP player.
    pub fn startup_window(mut self, value: Duration) -> Self {
        self.config.startup_window = value;
        self
    }

    /// Low-latency playback profile: new players start at the next live
    /// keyframe instead of replaying up to a startup window of cached media.
    pub fn low_latency(mut self) -> Self {
        self.config.startup_replay = false;
        self.config.startup_window = Duration::ZERO;
        self
    }

    /// Bound the maximum RTSP request header size (bytes).
    pub fn max_rtsp_header_bytes(mut self, value: usize) -> Self {
        self.config.max_rtsp_header_bytes = value;
        self
    }

    /// Bound the maximum RTSP request body size (bytes).
    pub fn max_rtsp_body_bytes(mut self, value: usize) -> Self {
        self.config.max_rtsp_body_bytes = value;
        self
    }

    pub fn rtcp_report_interval(mut self, value: Duration) -> Self {
        self.config.rtcp_report_interval = value;
        self
    }

    pub fn rtx(mut self, value: bool) -> Self {
        self.config.rtx = value;
        self
    }

    pub fn no_subscriber_grace(mut self, value: Duration) -> Self {
        self.config.no_subscriber_grace = value;
        self
    }

    pub fn shutdown_grace(mut self, value: Duration) -> Self {
        self.config.shutdown_grace = value;
        self
    }

    /// Allow ANNOUNCE to register a Publisher mount for an unknown path.
    pub fn dynamic_publishers(mut self, value: bool) -> Self {
        self.config.dynamic_publishers = value;
        self
    }

    pub fn authenticator(mut self, value: Arc<dyn Authenticator>) -> Self {
        self.config.authenticator = value;
        self
    }

    pub fn resource_limits(mut self, value: ResourceLimits) -> Self {
        self.config.resource_limits = value;
        self
    }

    pub fn event_sink(mut self, value: Arc<dyn EventSink>) -> Self {
        self.config.event_sink = value;
        self
    }

    pub fn security(mut self, value: SecurityConfig) -> Self {
        self.config.security = value;
        self
    }

    /// Initial local-to-UTC correction for RTSP `Date` headers and RTCP
    /// sender reports (seconds east of UTC). Change it at runtime with
    /// [`rtflow_rtsp::set_utc_offset_secs`] instead of rebinding.
    pub fn utc_offset_secs(mut self, value: i64) -> Self {
        self.config.utc_offset_secs = value;
        self
    }

    #[cfg(feature = "tls")]
    pub fn tls(mut self, value: TlsServerConfig) -> Self {
        self.config.tls = Some(value);
        self
    }

    pub fn build(self) -> std::result::Result<ServerConfig, ConfigError> {
        self.config.validate()?;
        Ok(self.config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_rejects_zero_rtcp_report_interval() {
        let config = ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .rtcp_report_interval(Duration::ZERO)
            .build();
        assert!(config.is_err());
    }

    #[test]
    fn builder_sets_dynamic_publishers() {
        let config = ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .dynamic_publishers(true)
            .build()
            .unwrap();
        assert!(config.dynamic_publishers);
    }

    #[test]
    fn builder_sets_rtcp_report_interval() {
        let config = ServerConfig::builder("127.0.0.1:0".parse().unwrap())
            .rtcp_report_interval(Duration::from_secs(2))
            .build()
            .unwrap();
        assert_eq!(config.rtcp_report_interval, Duration::from_secs(2));
    }
}
