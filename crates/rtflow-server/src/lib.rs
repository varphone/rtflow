//! Out-of-the-box streaming server application.
#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
pub mod api;
pub mod audit;
pub mod auth;
pub mod cluster_sync;
pub mod config;
pub mod control;
pub mod discovery;
pub mod hooks;
pub mod keys;
pub mod media;
pub mod metrics;
pub mod paths;
pub mod proxy_control;
mod pull_policy;
mod pull_schedule;
pub mod recording;
pub mod rtmp_pull;
pub mod rtmp_push;
pub mod server;
pub mod srt_pull;
pub mod srt_push;
mod srt_supervisor;
mod store;
pub mod testing;
pub mod transcode;
pub mod vod;

pub use config::{Config, ConfigError};

/// Installs the process-wide rustls crypto provider (ring) if none is set.
///
/// The workspace links `reqwest` with its `rustls-no-provider` feature so that
/// every TLS user shares one backend (ring); a provider therefore has to be
/// selected before the first `reqwest::Client` is built. Idempotent and cheap,
/// so callers may invoke it defensively.
pub fn install_crypto_provider() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        // ring is this workspace's TLS backend (no C/cmake toolchain); the
        // deprecation only names its lack of post-quantum algorithms.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Storage metadata for CLI/diagnostics (does not start the server).
pub fn storage_info(config: &Config) -> Result<(u32, u64), String> {
    let store = store::Store::open(&config.storage, &config.server.state_dir)
        .map_err(|error| error.to_string())?;
    let info = store.info().map_err(|error| error.to_string())?;
    Ok((info.schema_version, info.bytes))
}

/// Consistent SQLite backup (`VACUUM INTO`), creating the DB if needed.
pub fn storage_backup(config: &Config, path: &std::path::Path) -> Result<(), String> {
    let store = store::Store::open(&config.storage, &config.server.state_dir)
        .map_err(|error| error.to_string())?;
    store.backup(path).map_err(|error| error.to_string())
}
