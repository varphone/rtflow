use super::*;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogSection {
    pub level: String,
    pub format: LogFormat,
    pub access_log: bool,
}

impl Default for LogSection {
    fn default() -> Self {
        Self {
            level: "info".into(),
            format: LogFormat::Text,
            access_log: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct RtspSection {
    pub enabled: bool,
    pub listen: SocketAddr,
    /// Optional TLS listener files. RTSP over TLS is used by browsers and
    /// some ONVIF clients; HTTP TLS is expected to terminate at a proxy.
    pub tls: Option<TlsFiles>,
    #[serde(with = "humantime_serde")]
    pub session_timeout: Duration,
    pub max_sessions: usize,
    /// Per-source-IP RTSP session limit (proxies fanning out from one IP may
    /// need a higher value).
    pub max_sessions_per_ip: usize,
    pub dynamic_publishers: bool,
    /// Replay the mount's startup keyframe cache to a new RTSP player;
    /// `false` starts at the next live keyframe (low-latency zapping).
    pub startup_replay: bool,
    /// Maximum media time of that replay (only with `startup_replay`).
    #[serde(with = "humantime_serde")]
    pub startup_window: Duration,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TlsFiles {
    pub certificate: PathBuf,
    pub private_key: PathBuf,
}

impl Default for RtspSection {
    fn default() -> Self {
        Self {
            enabled: true,
            tls: None,
            listen: std::net::SocketAddr::from(([0, 0, 0, 0], 8554)),
            session_timeout: Duration::from_secs(60),
            max_sessions: 256,
            max_sessions_per_ip: 32,
            dynamic_publishers: true,
            startup_replay: true,
            startup_window: rtflow::mount::STARTUP_WINDOW,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct RtmpSection {
    pub enabled: bool,
    pub listen: SocketAddr,
    pub max_connections: usize,
    /// When set, serve RTMPS (TLS) instead of plaintext RTMP.
    pub tls: Option<TlsFiles>,
    /// RTMP pull sources (act as player, publish into mounts).
    pub pull: Vec<RtmpPull>,
    /// RTMP push destinations (act as publisher, forward mounts).
    pub push: Vec<RtmpPush>,
}

/// One RTMP pull source.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct RtmpPull {
    /// Remote RTMP URL, e.g. rtmp://host:1935/live/cam.
    pub url: String,
    /// Mount path override; defaults to / + stream key from the URL.
    pub mount: Option<String>,
}

/// One RTMP push destination.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct RtmpPush {
    /// Source mount, e.g. /live/cam.
    pub mount: String,
    /// Remote RTMP URL to publish to.
    pub url: String,
}

impl Default for RtmpSection {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: std::net::SocketAddr::from(([0, 0, 0, 0], 1935)),
            max_connections: 1024,
            tls: None,
            pull: Vec::new(),
            push: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct WebrtcSection {
    pub enabled: bool,
    /// STUN/TURN URLs (`stun:`/`turn:`/`turns:`).
    pub ice_servers: Vec<String>,
    /// TURN username/credential (applied to every configured server).
    pub ice_username: String,
    pub ice_credential: String,
    /// `all` (host/srflx/relay) or `relay` (TURN only).
    pub ice_transport_policy: String,
    /// Built-in TURN relay UDP listen address; when set (with
    /// turn_username/turn_password) the server relays WebRTC media
    /// for NATted clients and advertises a turn: URL automatically.
    pub turn_listen: Option<SocketAddr>,
    /// Relay address advertised to clients when turn_listen is a
    /// wildcard address.
    pub turn_public_addr: Option<SocketAddr>,
    /// Long-term credential realm for the built-in TURN relay.
    pub turn_realm: String,
    pub turn_username: String,
    pub turn_password: String,
    /// Maximum concurrent WebRTC sessions (0 = unlimited).
    pub max_sessions: usize,
    /// Maximum concurrent sessions per mount (0 = unlimited).
    pub max_sessions_per_mount: usize,
    /// Maximum tracks per session.
    pub max_tracks: usize,
    /// Maximum RTP frame size accepted by WHIP.
    pub max_frame_bytes: usize,
    /// Maximum local ICE candidates kept per answer.
    pub max_ice_candidates: usize,
    /// Idle session timeout.
    #[serde(default, with = "humantime_serde")]
    pub session_timeout: Option<Duration>,
    /// Maximum lifetime of an active session.
    #[serde(default, with = "humantime_serde")]
    pub session_max_lifetime: Option<Duration>,
}

impl Default for WebrtcSection {
    fn default() -> Self {
        Self {
            enabled: true,
            ice_servers: Vec::new(),
            ice_username: String::new(),
            ice_credential: String::new(),
            ice_transport_policy: "all".into(),
            turn_listen: None,
            turn_public_addr: None,
            turn_realm: "rtflow".into(),
            turn_username: String::new(),
            turn_password: String::new(),
            max_sessions: 64,
            max_sessions_per_mount: 16,
            max_tracks: 2,
            max_frame_bytes: 4 * 1024 * 1024,
            max_ice_candidates: 64,
            session_timeout: None,
            session_max_lifetime: None,
        }
    }
}

/// Two-instance HA (primary/standby) for publish failover.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct HaSection {
    pub enabled: bool,
    /// "primary" or "standby" (empty/other is treated as primary).
    pub role: String,
    /// Peer base URL, e.g. http://10.0.0.2:13080 (heartbeat at /ha/heartbeat).
    pub peer_url: String,
    /// Additional peer base URLs for multi-node probing (mesh).
    /// When non-empty, takes precedence over peer_url.
    #[serde(default)]
    pub peer_urls: Vec<String>,
    /// Optional file with one peer base URL per line (blank lines
    /// and #-comments ignored), re-read every probe round and
    /// merged with peer_urls (deduplicated).
    #[serde(default)]
    pub peer_file: Option<PathBuf>,
    /// Majority discipline for promotion and lease renewal.
    /// None (default) auto-enables at 3+ members, Some(true)
    /// forces it on, Some(false) disables it entirely.
    #[serde(default)]
    pub quorum: Option<bool>,
    /// HA mode: empty / "primary-standby" (single active, default)
    /// or "sharded" (multi-active: each path is owned by one node
    /// via rendezvous hashing over cluster membership).
    #[serde(default)]
    pub mode: String,
    /// Stable node identity advertised in heartbeats
    /// (default: `node-<boot epoch>`).
    pub node_id: Option<String>,
    /// Shared token required on heartbeat requests (header
    /// X-Rtflow-Heartbeat-Token). Unset/empty disables the check;
    /// set it whenever heartbeats cross an untrusted network.
    #[serde(default)]
    pub heartbeat_token: Option<String>,
    #[serde(default, with = "humantime_serde")]
    pub heartbeat_interval: Option<Duration>,
    #[serde(default, with = "humantime_serde")]
    pub failover_timeout: Option<Duration>,
}
impl HaSection {
    /// Whether multi-active sharded publishing is configured.
    pub fn sharded(&self) -> bool {
        self.mode == "sharded"
    }

    /// Effective peer base URLs: the explicit list wins, else the
    /// single peer_url, else empty.
    pub fn peers(&self) -> Vec<String> {
        if !self.peer_urls.is_empty() {
            self.peer_urls.clone()
        } else if self.peer_url.is_empty() {
            Vec::new()
        } else {
            vec![self.peer_url.clone()]
        }
    }
}

/// One transcoded source: one input mount, N rendition outputs.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct TranscodeSource {
    /// Output naming: renditions land at `/transcoded/<name>/<height>p`.
    pub name: String,
    /// Source mount path pulled over RTSP loopback, e.g. /live/camera1.
    pub source: String,
    /// ffmpeg binary path (default: ffmpeg from PATH).
    pub ffmpeg: Option<String>,
    pub renditions: Vec<TranscodeRendition>,
}

/// One rendition rung of a transcode source.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct TranscodeRendition {
    pub height: u32,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: Option<u32>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpSection {
    pub listen: SocketAddr,
    /// Optional HTTPS listener files. Without them the server speaks plain
    /// HTTP and TLS is expected to terminate at a proxy.
    pub tls: Option<TlsFiles>,
    pub admin: bool,
    pub metrics: bool,
    pub health: bool,
    pub admin_username: String,
    /// Empty disables the console (no insecure default password).
    pub admin_password: String,
    /// Read-only console/API mode: browser sessions can inspect but not mutate.
    pub readonly: bool,
    /// URL prefix of the admin console, its JSON API and the control-plane
    /// admin API (default `/admin`). Must start with `/`, have no trailing
    /// `/`, and use URL-safe characters.
    pub admin_base_path: String,
    /// Static bearer tokens accepted by the control API (`Authorization:
    /// Bearer ...` or `?token=`), in addition to Basic/session.
    pub api_tokens: Vec<String>,
}

impl Default for HttpSection {
    fn default() -> Self {
        Self {
            listen: std::net::SocketAddr::from(([0, 0, 0, 0], 3000)),
            tls: None,
            admin: true,
            metrics: true,
            health: true,
            admin_username: "admin".into(),
            admin_password: String::new(),
            readonly: false,
            admin_base_path: "/admin".into(),
            api_tokens: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct HlsSection {
    pub enabled: bool,
    #[serde(with = "humantime_serde")]
    pub segment_duration: Duration,
    pub window: usize,
    pub low_latency: bool,
}

impl Default for HlsSection {
    fn default() -> Self {
        Self {
            enabled: true,
            segment_duration: Duration::from_secs(1),
            window: 7,
            low_latency: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct DashSection {
    pub enabled: bool,
    /// Segment duration; defaults to `[hls].segment_duration`.
    #[serde(default, with = "humantime_serde")]
    pub segment_duration: Option<Duration>,
    /// Sliding window size; defaults to `[hls].window`.
    pub window: Option<usize>,
    #[serde(with = "humantime_serde")]
    pub min_buffer_time: Duration,
    /// Time-shift buffer; defaults to segment duration × window.
    #[serde(default, with = "humantime_serde")]
    pub time_shift_buffer_depth: Option<Duration>,
    /// Live-edge delay; defaults to 3 × segment duration.
    #[serde(default, with = "humantime_serde")]
    pub suggested_presentation_delay: Option<Duration>,
    /// LL-DASH chunk duration; defaults to 200ms.
    #[serde(default, with = "humantime_serde")]
    pub ll_chunk_duration: Option<Duration>,
    /// LL-DASH target latency; defaults to 2s.
    #[serde(default, with = "humantime_serde")]
    pub ll_latency_target: Option<Duration>,
    /// LL-DASH time-shift buffer; defaults to 6 × DASH segment duration.
    #[serde(default, with = "humantime_serde")]
    pub ll_time_shift: Option<Duration>,
}

impl DashSection {
    pub(super) fn validate(&self) -> Result<(), ConfigError> {
        if self
            .segment_duration
            .is_some_and(|duration| duration.is_zero())
        {
            return Err(ConfigError::Invalid("dash.segment_duration is zero".into()));
        }
        if self.window == Some(0) {
            return Err(ConfigError::Invalid("dash.window is zero".into()));
        }
        if self.min_buffer_time.is_zero() {
            return Err(ConfigError::Invalid("dash.min_buffer_time is zero".into()));
        }
        if self
            .time_shift_buffer_depth
            .is_some_and(|duration| duration.is_zero())
        {
            return Err(ConfigError::Invalid(
                "dash.time_shift_buffer_depth is zero".into(),
            ));
        }
        if self
            .suggested_presentation_delay
            .is_some_and(|duration| duration.is_zero())
        {
            return Err(ConfigError::Invalid(
                "dash.suggested_presentation_delay is zero".into(),
            ));
        }
        if self
            .ll_chunk_duration
            .is_some_and(|duration| duration.is_zero())
        {
            return Err(ConfigError::Invalid(
                "dash.ll_chunk_duration is zero".into(),
            ));
        }
        if self
            .ll_latency_target
            .is_some_and(|duration| duration.is_zero())
        {
            return Err(ConfigError::Invalid(
                "dash.ll_latency_target is zero".into(),
            ));
        }
        if self
            .ll_time_shift
            .is_some_and(|duration| duration.is_zero())
        {
            return Err(ConfigError::Invalid("dash.ll_time_shift is zero".into()));
        }
        Ok(())
    }
}

impl Default for DashSection {
    fn default() -> Self {
        Self {
            enabled: true,
            segment_duration: None,
            window: None,
            min_buffer_time: Duration::from_secs(2),
            time_shift_buffer_depth: None,
            suggested_presentation_delay: None,
            ll_chunk_duration: None,
            ll_latency_target: None,
            ll_time_shift: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct FlvSection {
    pub enabled: bool,
    pub ws_listen: SocketAddr,
}

impl Default for FlvSection {
    fn default() -> Self {
        Self {
            enabled: true,
            ws_listen: std::net::SocketAddr::from(([0, 0, 0, 0], 8088)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RecordingFormatConfig {
    #[default]
    Native,
    Mp4,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct RecordingSection {
    pub format: RecordingFormatConfig,
    pub enabled: bool,
    pub root: PathBuf,
    #[serde(with = "humantime_serde")]
    pub segment_duration: Duration,
    #[serde(with = "humantime_serde")]
    pub retention: Duration,
    pub max_disk_bytes: u64,
    pub auto_start: bool,
}

impl Default for RecordingSection {
    fn default() -> Self {
        Self {
            format: RecordingFormatConfig::Native,
            enabled: false,
            root: PathBuf::from("./recordings"),
            segment_duration: Duration::from_secs(10),
            retention: Duration::from_secs(7 * 24 * 3600),
            max_disk_bytes: 50 * 1024 * 1024 * 1024,
            auto_start: true,
        }
    }
}

// File-directory VOD: media files under each root become addressable by
// relative path (HLS /vod/{mount}/{relative}/index.m3u8, RTSP /{mount}/{relative}).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct VodSection {
    pub enabled: bool,
    pub directories: Vec<VodDirectory>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VodDirectory {
    /// Single-segment URL prefix for this root (HLS and RTSP).
    #[serde(default = "default_vod_mount")]
    pub mount: String,
    pub root: PathBuf,
    #[serde(default = "default_true")]
    pub recursive: bool,
}

fn default_vod_mount() -> String {
    "media".to_owned()
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthSection {
    pub mode: AuthMode,
    pub realm: String,
    pub token_secrets: Vec<String>,
    pub enforce_path_rules: bool,
    pub users: Vec<UserConfig>,
}

impl Default for AuthSection {
    fn default() -> Self {
        Self {
            mode: AuthMode::None,
            realm: "rtflow".to_owned(),
            token_secrets: Vec::new(),
            enforce_path_rules: true,
            users: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    #[default]
    None,
    Basic,
    Digest,
    Token,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    pub username: String,
    /// Plaintext or `$argon2id$...` PHC string.
    pub password: String,
    #[serde(default)]
    pub roles: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct KeysSection {
    #[serde(with = "humantime_serde")]
    pub default_ttl: Duration,
    pub max_per_path: usize,
}

impl Default for KeysSection {
    fn default() -> Self {
        Self {
            default_ttl: Duration::from_secs(24 * 3600),
            max_per_path: 10,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct HooksSection {
    pub on_publish_auth: Option<String>,
    pub on_play_auth: Option<String>,
    pub on_publish_done: Option<String>,
    pub on_play_done: Option<String>,
    pub on_record_done: Option<String>,
    pub secret: Option<String>,
    #[serde(with = "humantime_serde")]
    pub timeout: Duration,
    pub fail_closed: bool,
}

impl Default for HooksSection {
    fn default() -> Self {
        Self {
            on_publish_auth: None,
            on_play_auth: None,
            on_publish_done: None,
            on_play_done: None,
            on_record_done: None,
            secret: None,
            timeout: Duration::from_secs(2),
            fail_closed: true,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuditSection {
    pub enabled: bool,
    /// Defaults to `<state_dir>/audit.log` when empty.
    pub path: Option<PathBuf>,
    pub max_bytes: u64,
    pub max_files: usize,
}

impl Default for AuditSection {
    fn default() -> Self {
        Self {
            enabled: true,
            path: None,
            max_bytes: 64 * 1024 * 1024,
            max_files: 5,
        }
    }
}
