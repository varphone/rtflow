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

mod sections;
pub use sections::*;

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
