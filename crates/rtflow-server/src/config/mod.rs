//! TOML configuration for `rtflow-server`.
//!
//! Every section has a working default; a config file only overrides what an
//! operator needs. Unknown keys are rejected so a typo fails at startup
//! instead of silently disabling a feature.
use serde::{Deserialize, Serialize};

mod env;
mod paths;
mod proxy;
mod shm;
mod srt;
mod storage;
mod testing;
pub use env::expand_env;
pub use paths::DiscoverySection;
pub use paths::PathRule;
pub use paths::glob_match;
use paths::{EMPTY_RULE, specificity, validate_path_pattern};
pub use proxy::{
    ProxyMode, ProxyMount, ProxyOutputs, ProxySchedule, ProxySection, ProxyTransport,
    ProxyUpstream, ScheduleDay,
};
pub use shm::{ShmMount, ShmSection, ShmTrack};
pub use srt::{SrtPull, SrtPush, SrtSection};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
mod server;
pub use server::ServerSection;

pub use storage::StorageSection;
pub use testing::TestingSection;

/// Top-level configuration.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub server: ServerSection,
    pub log: LogSection,
    pub rtsp: RtspSection,
    pub rtmp: RtmpSection,
    pub srt: SrtSection,
    pub webrtc: WebrtcSection,
    pub ha: HaSection,
    pub transcode: Vec<TranscodeSource>,
    pub http: HttpSection,
    pub hls: HlsSection,
    pub dash: DashSection,
    pub flv: FlvSection,
    pub recording: RecordingSection,
    pub vod: VodSection,
    pub auth: AuthSection,
    pub keys: KeysSection,
    pub hooks: HooksSection,
    pub audit: AuditSection,
    pub discovery: DiscoverySection,
    pub proxy: ProxySection,
    pub shm: ShmSection,
    pub storage: StorageSection,
    pub testing: TestingSection,
    /// Static path rules. Keys are globs (`live/*`, `private/**`).
    pub paths: BTreeMap<String, PathRule>,
}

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
    fn validate(&self) -> Result<(), ConfigError> {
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

impl Config {
    /// Parse and validate a TOML file. `${ENV}` references are expanded first.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)
            .map_err(|error| ConfigError::Read(path.display().to_string(), error.to_string()))?;
        let text = expand_env(&text)?;
        let mut config: Self = toml::from_str(&text)
            .map_err(|error| ConfigError::Parse(path.display().to_string(), error.to_string()))?;
        config.apply_defaults();
        config.validate()?;
        Ok(config)
    }

    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let mut config: Self = toml::from_str(text)
            .map_err(|error| ConfigError::Parse("<inline>".into(), error.to_string()))?;
        config.apply_defaults();
        config.validate()?;
        Ok(config)
    }

    /// Copy safe to print: secrets are replaced with a placeholder so
    /// `--print-config` never leaks credentials into logs or tickets.
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        if !copy.http.admin_password.is_empty() {
            copy.http.admin_password = "<redacted>".into();
        }
        for secret in &mut copy.auth.token_secrets {
            *secret = "<redacted>".into();
        }
        for user in &mut copy.auth.users {
            user.password = "<redacted>".into();
        }
        for token in &mut copy.http.api_tokens {
            *token = "<redacted>".into();
        }
        if copy.hooks.secret.is_some() {
            copy.hooks.secret = Some("<redacted>".into());
        }
        if copy.discovery.token.is_some() {
            copy.discovery.token = Some("<redacted>".into());
        }
        if copy.ha.heartbeat_token.is_some() {
            copy.ha.heartbeat_token = Some("<redacted>".into());
        }
        if !copy.webrtc.turn_password.is_empty() {
            copy.webrtc.turn_password = "<redacted>".into();
        }
        if copy.srt.passphrase.is_some() {
            copy.srt.passphrase = Some("<redacted>".into());
        }
        for endpoint in &mut copy.srt.pull {
            if endpoint.passphrase.is_some() {
                endpoint.passphrase = Some("<redacted>".into());
            }
        }
        for endpoint in &mut copy.srt.push {
            if endpoint.passphrase.is_some() {
                endpoint.passphrase = Some("<redacted>".into());
            }
        }
        copy.proxy.redact();
        copy
    }

    pub fn to_toml(&self) -> Result<String, ConfigError> {
        toml::to_string_pretty(self).map_err(|error| ConfigError::Serialize(error.to_string()))
    }

    /// Fill runtime defaults that depend on other sections.
    fn apply_defaults(&mut self) {
        // `full` configuration defaults are applied by serde; normalize
        // env-derived admin credentials and path defaults here.
        if self.auth.realm.is_empty() {
            self.auth.realm = "rtflow".into();
        }
        if self.auth.mode == AuthMode::None {
            self.auth.enforce_path_rules = false;
        }
        if self.paths.is_empty() {
            self.paths.insert("**".into(), PathRule::default());
        }
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        {
            let mut seen_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for source in &self.transcode {
                if source.name.is_empty() || !seen_names.insert(source.name.as_str()) {
                    return Err(ConfigError::Invalid(
                        "transcode source name is empty or duplicated".into(),
                    ));
                }
                if !source.source.starts_with('/') {
                    return Err(ConfigError::Invalid(
                        "transcode source mount must start with /".into(),
                    ));
                }
                if source.renditions.is_empty() {
                    return Err(ConfigError::Invalid(
                        "transcode source has no renditions".into(),
                    ));
                }
                for rendition in &source.renditions {
                    if rendition.height == 0 || rendition.video_bitrate_kbps == 0 {
                        return Err(ConfigError::Invalid(
                            "transcode rendition height/bitrate must be positive".into(),
                        ));
                    }
                }
            }
        }
        if self.ha.enabled {
            if !matches!(self.ha.mode.as_str(), "" | "primary-standby" | "sharded") {
                return Err(ConfigError::Invalid(
                    "ha.mode must be primary-standby or sharded".into(),
                ));
            }
            if self.ha.sharded() && self.ha.quorum == Some(true) {
                return Err(ConfigError::Invalid(
                    "ha.quorum is not applicable in sharded mode".into(),
                ));
            }
            if self.ha.peers().is_empty() && self.ha.peer_file.is_none() {
                return Err(ConfigError::Invalid(
                    "ha.peer_url, ha.peer_urls or ha.peer_file is required when ha.enabled".into(),
                ));
            }
            if self.ha.quorum == Some(true)
                && self.ha.peers().len() < 2
                && self.ha.peer_file.is_none()
            {
                return Err(ConfigError::Invalid(
                    "ha.quorum requires at least 2 peers (3+ nodes) or peer_file".into(),
                ));
            }
            if !self.ha.sharded() && self.ha.role != "primary" && self.ha.role != "standby" {
                return Err(ConfigError::Invalid(
                    "ha.role must be primary or standby".into(),
                ));
            }
        }
        if self.webrtc.turn_listen.is_some()
            && (self.webrtc.turn_username.is_empty() || self.webrtc.turn_password.is_empty())
        {
            return Err(ConfigError::Invalid(
                "webrtc.turn_listen requires turn_username and turn_password".into(),
            ));
        }
        if self.webrtc.max_tracks == 0 {
            return Err(ConfigError::Invalid("webrtc.max_tracks is zero".into()));
        }
        if self.webrtc.max_frame_bytes == 0 {
            return Err(ConfigError::Invalid(
                "webrtc.max_frame_bytes is zero".into(),
            ));
        }
        if self.webrtc.max_ice_candidates == 0 {
            return Err(ConfigError::Invalid(
                "webrtc.max_ice_candidates is zero".into(),
            ));
        }
        if self.webrtc.session_timeout.is_some_and(|d| d.is_zero()) {
            return Err(ConfigError::Invalid(
                "webrtc.session_timeout is zero".into(),
            ));
        }
        if self
            .webrtc
            .session_max_lifetime
            .is_some_and(|d| d.is_zero())
        {
            return Err(ConfigError::Invalid(
                "webrtc.session_max_lifetime is zero".into(),
            ));
        }
        self.testing.validate()?;
        if !matches!(self.webrtc.ice_transport_policy.as_str(), "all" | "relay") {
            return Err(ConfigError::Invalid(
                "webrtc.ice_transport_policy must be all or relay".into(),
            ));
        }
        if self.server.name.trim().is_empty() {
            return Err(ConfigError::Invalid("server.name is empty".into()));
        }
        if self.server.shutdown_grace.is_zero() {
            return Err(ConfigError::Invalid("server.shutdown_grace is zero".into()));
        }
        if self.server.worker_threads > 256 {
            return Err(ConfigError::Invalid(
                "server.worker_threads must be <= 256".into(),
            ));
        }
        self.storage.validate()?;
        self.shm.validate()?;
        for pull in &self.rtmp.pull {
            if rtflow::rtmp::client::parse_rtmp_url(&pull.url).is_err() {
                return Err(ConfigError::Invalid(format!(
                    "rtmp.pull url {:?} is not a valid rtmp:// URL with app and stream key",
                    pull.url
                )));
            }
            if pull
                .mount
                .as_deref()
                .is_some_and(|mount| !mount.starts_with('/'))
            {
                return Err(ConfigError::Invalid(
                    "rtmp.pull mount must start with '/'".into(),
                ));
            }
        }
        for push in &self.rtmp.push {
            if !push.mount.starts_with('/') {
                return Err(ConfigError::Invalid(
                    "rtmp.push mount must start with '/'".into(),
                ));
            }
            if rtflow::rtmp::client::parse_rtmp_url(&push.url).is_err() {
                return Err(ConfigError::Invalid(format!(
                    "rtmp.push url {:?} is not a valid rtmp:// URL with app and stream key",
                    push.url
                )));
            }
        }

        if self.rtsp.enabled && self.rtsp.max_sessions == 0 {
            return Err(ConfigError::Invalid("rtsp.max_sessions is zero".into()));
        }
        if self.rtsp.enabled && self.rtsp.max_sessions_per_ip == 0 {
            return Err(ConfigError::Invalid(
                "rtsp.max_sessions_per_ip is zero".into(),
            ));
        }
        if self.hls.enabled && (self.hls.window < 3 || self.hls.segment_duration.is_zero()) {
            return Err(ConfigError::Invalid(
                "hls.window must be >= 3 and segment_duration non-zero".into(),
            ));
        }
        if self.recording.enabled {
            if self.recording.segment_duration.is_zero() {
                return Err(ConfigError::Invalid(
                    "recording.segment_duration is zero".into(),
                ));
            }
            if self.recording.max_disk_bytes == 0 {
                return Err(ConfigError::Invalid(
                    "recording.max_disk_bytes is zero".into(),
                ));
            }
        }
        if self.vod.enabled {
            for (index, directory) in self.vod.directories.iter().enumerate() {
                let mount_ok = !directory.mount.is_empty()
                    && directory.mount != "."
                    && directory.mount != ".."
                    && directory
                        .mount
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
                if !mount_ok {
                    return Err(ConfigError::Invalid(format!(
                        "vod.directories[{index}].mount {:?} must be one URL-safe segment",
                        directory.mount
                    )));
                }
                if directory.root.as_os_str().is_empty() {
                    return Err(ConfigError::Invalid(format!(
                        "vod.directories[{index}].root is empty"
                    )));
                }
                for other in self.vod.directories.iter().skip(index.saturating_add(1)) {
                    if other.mount == directory.mount {
                        return Err(ConfigError::Invalid(format!(
                            "vod.directories: duplicate mount {:?}",
                            directory.mount
                        )));
                    }
                }
            }
        }
        if let Some(passphrase) = &self.srt.passphrase
            && !(10..=80).contains(&passphrase.len())
        {
            return Err(ConfigError::Invalid(
                "srt.passphrase must be 10..80 bytes".into(),
            ));
        }
        for pull in &self.srt.pull {
            if pull.remote.parse::<SocketAddr>().is_err() {
                return Err(ConfigError::Invalid(format!(
                    "srt.pull remote {:?} is not host:port",
                    pull.remote
                )));
            }
            if pull
                .mount
                .as_deref()
                .is_some_and(|mount| !mount.starts_with('/'))
            {
                return Err(ConfigError::Invalid(
                    "srt.pull mount must start with '/'".into(),
                ));
            }
            if let Some(passphrase) = &pull.passphrase
                && !(10..=80).contains(&passphrase.len())
            {
                return Err(ConfigError::Invalid(
                    "srt.pull passphrase must be 10..80 bytes".into(),
                ));
            }
            if !matches!(pull.pbkeylen, 0 | 16 | 24 | 32) {
                return Err(ConfigError::Invalid(
                    "srt.pull pbkeylen must be 0, 16, 24 or 32".into(),
                ));
            }
        }
        for push in &self.srt.push {
            if !push.mount.starts_with('/') {
                return Err(ConfigError::Invalid(
                    "srt.push mount must start with '/'".into(),
                ));
            }
            if push.remote.parse::<SocketAddr>().is_err() {
                return Err(ConfigError::Invalid(format!(
                    "srt.push remote {:?} is not host:port",
                    push.remote
                )));
            }
            if let Some(passphrase) = &push.passphrase
                && !(10..=80).contains(&passphrase.len())
            {
                return Err(ConfigError::Invalid(
                    "srt.push passphrase must be 10..80 bytes".into(),
                ));
            }
            if !matches!(push.pbkeylen, 0 | 16 | 24 | 32) {
                return Err(ConfigError::Invalid(
                    "srt.push pbkeylen must be 0, 16, 24 or 32".into(),
                ));
            }
        }
        if !matches!(self.srt.pbkeylen, 0 | 16 | 24 | 32) {
            return Err(ConfigError::Invalid(
                "srt.pbkeylen must be 0, 16, 24 or 32".into(),
            ));
        }
        self.proxy.validate()?;
        self.dash.validate()?;
        if self.hooks.timeout.is_zero() {
            return Err(ConfigError::Invalid("hooks.timeout is zero".into()));
        }
        if self.auth.mode == AuthMode::Token {
            if self.auth.token_secrets.is_empty() {
                return Err(ConfigError::Invalid(
                    "auth.token_secrets is required when auth.mode = \"token\"".into(),
                ));
            }
            if let Some(secret) = self.auth.token_secrets.iter().find(|s| s.len() < 32) {
                return Err(ConfigError::Invalid(format!(
                    "auth.token_secrets entries must be at least 32 bytes (got {})",
                    secret.len()
                )));
            }
        }
        if self.auth.mode != AuthMode::None
            && self.auth.users.is_empty()
            && self.auth.token_secrets.is_empty()
        {
            return Err(ConfigError::Invalid(
                "auth mode requires users or token_secrets".into(),
            ));
        }
        for (pattern, rule) in &self.paths {
            validate_path_pattern(pattern)?;
            if rule.max_readers > 0 && !rule.read {
                return Err(ConfigError::Invalid(format!(
                    "paths.{pattern}: max_readers set while read = false"
                )));
            }
        }
        if self.http.admin && self.http.admin_password.is_empty() {
            // Not fatal: the console is disabled with a warning. Keep the
            // server usable in a trusted LAN / behind an authenticating proxy.
        }
        if !self.http.admin_base_path.starts_with('/')
            || self.http.admin_base_path.ends_with('/')
            || !self
                .http
                .admin_base_path
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '_' | '.'))
        {
            return Err(ConfigError::Invalid(
                "http.admin_base_path must start with '/', have no trailing '/', and use URL-safe characters".into(),
            ));
        }
        Ok(())
    }

    /// Rule that applies to a mount path; the most specific pattern wins.
    pub fn path_rule<'a>(&'a self, path: &str) -> (&'a str, &'a PathRule) {
        let path = path.trim_start_matches('/');
        self.paths
            .iter()
            .filter(|(pattern, _)| glob_match(pattern, path))
            .max_by_key(|(pattern, _)| specificity(pattern))
            .map(|(pattern, rule)| (pattern.as_str(), rule))
            .unwrap_or_else(|| {
                self.paths
                    .get("**")
                    .map(|rule| ("**", rule))
                    .unwrap_or_else(|| ("", &EMPTY_RULE))
            })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config {0}: {1}")]
    Read(String, String),
    #[error("cannot parse config {0}: {1}")]
    Parse(String, String),
    #[error("cannot serialize config: {0}")]
    Serialize(String),
    #[error("invalid config: {0}")]
    Invalid(String),
}

#[cfg(test)]
mod tests;
