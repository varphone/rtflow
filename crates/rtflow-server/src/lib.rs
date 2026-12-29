//! Out-of-the-box streaming server application.
#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
pub mod api;
pub mod audit;
pub mod auth;
pub mod cluster_relay;
pub mod config;
pub mod control;
pub mod control_sync;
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
/// Disaster-recovery bundle: a consistent SQLite copy, the
/// configuration file (when one exists), the HA state file
/// (ha-state.toml, when one exists: node term/epoch high-water
/// marks and the persisted vote record — losing it makes a
/// restored node forget its term and cast vote) and a
/// MANIFEST.txt describing the bundle. The directory is
/// created as needed; state.sqlite keeps the 0600 permissions
/// from the store backup.
pub fn backup_bundle(
    config: &Config,
    config_path: Option<&std::path::Path>,
    dir: &std::path::Path,
) -> Result<Vec<std::path::PathBuf>, String> {
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let db_path = dir.join("state.sqlite");
    storage_backup(config, &db_path)?;
    let mut files = vec![db_path];
    if let Some(source) = config_path.filter(|path| path.exists()) {
        let name = source.file_name().map_or_else(
            || std::ffi::OsString::from("rtflow.toml"),
            std::ffi::OsStr::to_owned,
        );
        let dest = dir.join(name);
        std::fs::copy(source, &dest).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600));
        }
        files.push(dest);
    }
    let ha_state_source = config.server.state_dir.join("ha-state.toml");
    if ha_state_source.exists() {
        let dest = dir.join("ha-state.toml");
        std::fs::copy(&ha_state_source, &dest).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600));
        }
        files.push(dest);
    }
    let created_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let ha_role = if config.ha.enabled {
        config.ha.role.as_str()
    } else {
        "disabled"
    };
    let mut manifest = format!(
        "rtflow backup bundle\ncreated_unix: {created_unix}\nversion: {}\nha_enabled: {}\nha_role: {ha_role}\nfiles:\n",
        env!("CARGO_PKG_VERSION"),
        config.ha.enabled
    );
    for file in &files {
        let bytes = std::fs::metadata(file).map_or(0, |meta| meta.len());
        manifest.push_str(&format!("- {} ({} bytes)\n", file.display(), bytes));
    }
    let manifest_path = dir.join("MANIFEST.txt");
    std::fs::write(&manifest_path, manifest).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&manifest_path, std::fs::Permissions::from_mode(0o600));
    }
    files.push(manifest_path);
    Ok(files)
}

#[cfg(test)]
mod backup_bundle_tests {
    use super::*;

    #[test]
    fn backup_bundle_writes_db_config_and_manifest() {
        let root =
            std::env::temp_dir().join(format!("rtflow-backup-bundle-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp root");
        let mut config = Config::default();
        config.server.state_dir = root.join("state");
        config.ha.enabled = true;
        config.ha.role = "standby".to_string();
        let config_file = root.join("rtflow.toml");
        std::fs::write(&config_file, "[server]\nname = \"bundle-test\"\n").expect("write config");
        std::fs::create_dir_all(&config.server.state_dir).expect("create state dir");
        std::fs::write(
            config.server.state_dir.join("ha-state.toml"),
            "voted_term = 7\nvoted_for = \"node-a\"\n",
        )
        .expect("write ha state");
        let bundle = root.join("bundle");
        let files = backup_bundle(&config, Some(&config_file), &bundle).expect("bundle");
        assert_eq!(files.len(), 4);
        let db = bundle.join("state.sqlite");
        assert!(std::fs::metadata(&db).expect("db meta").len() > 0);
        assert_eq!(
            std::fs::read_to_string(bundle.join("rtflow.toml")).expect("read bundled config"),
            "[server]\nname = \"bundle-test\"\n"
        );
        let manifest = std::fs::read_to_string(bundle.join("MANIFEST.txt")).expect("read manifest");
        assert!(manifest.contains("ha_role: standby"), "{manifest}");
        assert!(manifest.contains(env!("CARGO_PKG_VERSION")), "{manifest}");
        assert!(manifest.contains("state.sqlite"), "{manifest}");
        assert!(manifest.contains("ha-state.toml"), "{manifest}");
        assert_eq!(
            std::fs::read_to_string(bundle.join("ha-state.toml")).expect("read bundled ha state"),
            "voted_term = 7\nvoted_for = \"node-a\"\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
