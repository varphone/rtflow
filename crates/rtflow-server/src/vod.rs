//! Recording directories and file directories to HLS/DASH/RTSP VOD catalogs.
use crate::{
    config::{Config, VodDirectory},
    recording::recording_directories,
};
use rtflow::{
    MountConfig, MountRegistry,
    dash::vod::{DashVodEntry, DashVodManager},
    file::{FileSourceOptions, FileVodSource},
    hls::vod::{HlsVodEntry, HlsVodManager},
    storage::{RecordingCatalog, RecordingVodSource},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

#[derive(Clone, Debug, serde::Serialize)]
pub struct VodStatus {
    pub id: String,
    pub title: String,
    pub duration_seconds: f64,
    pub playlist: String,
    pub dash: String,
    /// HLS playlist requests served for this entry since registration.
    pub plays: u64,
    /// Whether generated cache files exist for this entry. Only
    /// populated by list_with_cache (admin views); the plain list
    /// keeps this false to avoid filesystem walks on hot paths.
    pub cached: bool,
    pub cache_bytes: u64,
    /// RTSP mount path for file-backed entries (`/media/sub/movie.mp4`);
    /// recording-directory entries are HLS/DASH-only and carry `None`.
    pub rtsp: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct KnownState {
    /// Watched filesystem path (recording dir or canonical media file).
    watch: PathBuf,
    fingerprint: String,
    duration: Duration,
    /// Path the entry is authorized against (`vod` tokens / read rules).
    auth_path: String,
    rtsp_mount: Option<String>,
}

pub struct VodCatalog {
    manager: Arc<HlsVodManager>,
    dash: Arc<DashVodManager>,
    mounts: Arc<MountRegistry>,
    root: RwLock<PathBuf>,
    directories: RwLock<Vec<VodDirectory>>,
    max_sample_size: usize,
    known: RwLock<HashMap<String, KnownState>>,
    /// File ids whose current fingerprint failed to open (warn once).
    failed: RwLock<HashMap<String, String>>,
    /// RTSP mount paths currently registered by this catalog.
    rtsp_mounted: RwLock<HashSet<String>>,
    prewarm_slots: Arc<tokio::sync::Semaphore>,
}

impl VodCatalog {
    pub fn new(
        config: &Config,
        manager: Arc<HlsVodManager>,
        dash: Arc<DashVodManager>,
        mounts: Arc<MountRegistry>,
    ) -> Self {
        if config.vod.enabled {
            for directory in &config.vod.directories {
                if std::fs::canonicalize(&directory.root).is_err() {
                    tracing::warn!(mount = %directory.mount, root = %directory.root.display(), "vod directory does not exist; entries appear once it is created");
                }
            }
        }
        Self {
            manager,
            dash,
            mounts,
            root: RwLock::new(config.recording.root.clone()),
            directories: RwLock::new(if config.vod.enabled {
                config.vod.directories.clone()
            } else {
                Vec::new()
            }),
            max_sample_size: 8 * 1024 * 1024,
            known: RwLock::new(HashMap::new()),
            failed: RwLock::new(HashMap::new()),
            rtsp_mounted: RwLock::new(HashSet::new()),
            prewarm_slots: Arc::new(tokio::sync::Semaphore::new(2)),
        }
    }

    pub fn manager(&self) -> &Arc<HlsVodManager> {
        &self.manager
    }

    /// Point the recording catalog at a new recording root (SIGHUP reload).
    pub fn set_recording_root(&self, root: PathBuf) {
        *self
            .root
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = root;
    }

    /// Replace the file VOD directories (SIGHUP reload); takes effect on
    /// the next refresh (at most one maintenance tick away).
    pub fn set_directories(&self, directories: Vec<VodDirectory>) {
        *self
            .directories
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = directories;
    }

    /// Kick off HLS+DASH segment generation for a fresh/changed entry so
    /// the first viewer usually hits the cache instead of waiting for a
    /// whole-file generation. Bounded to 2 concurrent generations.
    fn prewarm(&self, id: &str) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let hls_id = id.to_owned();
        let hls = self.manager.clone();
        let slots = self.prewarm_slots.clone();
        handle.spawn(async move {
            let Ok(_permit) = slots.acquire().await else {
                return;
            };
            let _ = hls.ensure(&hls_id).await;
        });
        let dash_id = id.to_owned();
        let dash = self.dash.clone();
        let slots = self.prewarm_slots.clone();
        handle.spawn(async move {
            let Ok(_permit) = slots.acquire().await else {
                return;
            };
            let _ = dash.ensure(&dash_id).await;
        });
    }

    /// Original mount path for a VOD id, so playback can be authorized
    /// against the path's read policy instead of a synthetic `vod` namespace.
    pub fn source_path(&self, id: &str) -> Option<String> {
        self.known
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|state| state.auth_path.clone())
            .filter(|auth_path| !auth_path.is_empty())
    }

    /// Drop one entry's generated cache so the next play regenerates
    /// it (admin per-entry refresh).
    pub fn invalidate(&self, id: &str) -> rtflow::core::error::Result<bool> {
        self.manager.invalidate(id)
    }

    /// list() plus per-entry generated-cache sizes. cache_size walks
    /// the cache directory, so callers on async runtimes should run
    /// this on a blocking thread.
    pub fn list_with_cache(&self) -> Vec<VodStatus> {
        let mut list = self.list();
        for entry in &mut list {
            let size = self.manager.cache_size(&entry.id).unwrap_or(0);
            entry.cache_bytes = size;
            entry.cached = size > 0;
        }
        list
    }

    fn status_of(
        &self,
        entry: &rtflow::hls::vod::HlsVodEntry,
        known: &std::collections::HashMap<String, KnownState>,
    ) -> VodStatus {
        VodStatus {
            id: entry.id.clone(),
            title: entry.title.clone(),
            duration_seconds: entry
                .duration
                .map(|duration| duration.as_secs_f64())
                .unwrap_or(0.0),
            playlist: format!("/vod/{}/index.m3u8", entry.id),
            dash: format!("/dash-vod/{}/manifest.mpd", entry.id),
            plays: self.manager.play_count(&entry.id),
            cached: false,
            cache_bytes: 0,
            rtsp: known
                .get(&entry.id)
                .and_then(|state| state.rtsp_mount.clone()),
        }
    }

    /// Paginated admin listing: filter (text/cache), sort
    /// (recent/duration/cached, mirroring the console), then only
    /// the returned window pays the cache_size directory walks
    /// unless the sort or cache filter needs sizes for every row.
    pub fn list_with_cache_window(
        &self,
        offset: usize,
        limit: usize,
        sort: &str,
        cache: &str,
        query: &str,
    ) -> (Vec<VodStatus>, usize) {
        let stamp_of = |id: &str| {
            id.rsplit('@')
                .next()
                .and_then(|suffix| suffix.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let needle = query.trim().to_lowercase();
        let mut rows: Vec<(rtflow::hls::vod::HlsVodEntry, u64)> = self
            .manager
            .entries()
            .into_iter()
            .map(|entry| {
                let stamp = stamp_of(&entry.id);
                (entry, stamp)
            })
            .collect();
        if !needle.is_empty() {
            rows.retain(|(entry, _)| {
                entry.id.to_lowercase().contains(&needle)
                    || entry.title.to_lowercase().contains(&needle)
            });
        }
        let needs_cache = sort == "cached" || cache == "cached" || cache == "uncached";
        let mut cache_sizes: std::collections::HashMap<String, u64> = Default::default();
        if needs_cache {
            for (entry, _) in &rows {
                cache_sizes.insert(
                    entry.id.clone(),
                    self.manager.cache_size(&entry.id).unwrap_or(0),
                );
            }
            if cache == "cached" || cache == "uncached" {
                rows.retain(|(entry, _)| {
                    let cached = cache_sizes.get(&entry.id).copied().unwrap_or(0) > 0;
                    cached == (cache == "cached")
                });
            }
        }
        match sort {
            "duration" => rows.sort_by_key(|left| std::cmp::Reverse(left.0.duration)),
            "cached" => rows.sort_by(|left, right| {
                let cached = |entry: &rtflow::hls::vod::HlsVodEntry| {
                    cache_sizes.get(&entry.id).copied().unwrap_or(0) > 0
                };
                cached(&right.0)
                    .cmp(&cached(&left.0))
                    .then_with(|| right.1.cmp(&left.1))
            }),
            _ => rows.sort_by_key(|left| std::cmp::Reverse(left.1)),
        }
        let total = rows.len();
        let known = self
            .known
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let window = rows
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(entry, _)| {
                let mut status = self.status_of(&entry, &known);
                let size = cache_sizes
                    .get(&entry.id)
                    .copied()
                    .unwrap_or_else(|| self.manager.cache_size(&entry.id).unwrap_or(0));
                status.cache_bytes = size;
                status.cached = size > 0;
                status
            })
            .collect();
        (window, total)
    }

    pub fn list(&self) -> Vec<VodStatus> {
        let known = self
            .known
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.manager
            .entries()
            .iter()
            .map(|entry| self.status_of(entry, &known))
            .collect()
    }

    /// Scan recordings and file directories, upsert/remove HLS/DASH entries
    /// and keep RTSP file mounts in sync. Returns entries now known.
    pub fn refresh(&self) -> usize {
        let root = self
            .root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut found: HashMap<String, PathBuf> = HashMap::new();
        for directory in recording_directories(&root) {
            let Some(id) = vod_id(&root, &directory) else {
                continue;
            };
            if found.contains_key(&id) {
                continue;
            }
            let Ok(catalog) = RecordingCatalog::scan(&directory, self.max_sample_size) else {
                continue;
            };
            let source = RecordingVodSource::open(&directory, self.max_sample_size);
            let Ok(source) = source else {
                continue;
            };
            let duration = catalog.duration();
            let title = relative_title(&root, &directory);
            let source: Arc<dyn rtflow::storage::VodSource> = Arc::new(source);
            self.dash.upsert_entry(DashVodEntry {
                id: id.clone(),
                title: title.clone(),
                duration: Some(duration),
                source: source.clone(),
            });
            let entry = HlsVodEntry {
                id: id.clone(),
                title,
                duration: Some(duration),
                source,
            };
            let state = KnownState {
                watch: directory.clone(),
                fingerprint: format!("{}:{duration:?}", catalog.segments.len()),
                duration,
                auth_path: recording_auth_path(&root, &directory).unwrap_or_default(),
                rtsp_mount: None,
            };
            let changed = self
                .known
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&id)
                .is_none_or(|previous| previous != &state);
            if changed {
                self.manager.upsert_entry(entry);
                self.known
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(id.clone(), state);
            }
            found.insert(id, directory);
        }
        let file_found = self.refresh_file_directories(&root);
        let stale: Vec<(String, Option<String>)> = {
            let known = self
                .known
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            known
                .iter()
                .filter(|(id, _)| !found.contains_key(*id) && !file_found.contains(*id))
                .map(|(id, state)| (id.clone(), state.rtsp_mount.clone()))
                .collect()
        };
        for (id, rtsp_mount) in stale {
            self.manager.remove_entry(&id);
            self.dash.remove_entry(&id);
            if let Some(mount_path) = rtsp_mount {
                self.mounts.unregister(&mount_path);
                self.rtsp_mounted
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&mount_path);
            }
        }
        let mut known = self
            .known
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        known.retain(|id, _| found.contains_key(id) || file_found.contains(id));
        drop(known);
        self.failed
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id, _| file_found.contains(id));
        self.known
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    fn refresh_file_directories(&self, recording_root: &Path) -> HashSet<String> {
        let mut found: HashSet<String> = HashSet::new();
        let directories = self
            .directories
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let recording_root_canon = std::fs::canonicalize(recording_root).ok();
        for directory in &directories {
            let Ok(root) = std::fs::canonicalize(&directory.root) else {
                tracing::debug!(root = %directory.root.display(), "vod directory missing, skipping");
                continue;
            };
            let mut files = Vec::new();
            collect_media_files(&root, directory.recursive, 0, &mut files);
            files.sort();
            for path in files {
                let Some((id, rtsp_mount, canon)) = file_vod_identity(
                    &root,
                    recording_root_canon.as_deref(),
                    &directory.mount,
                    &path,
                ) else {
                    continue;
                };
                found.insert(id.clone());
                let Ok(metadata) = std::fs::metadata(&canon) else {
                    continue;
                };
                let fingerprint = file_fingerprint(&canon, &metadata);
                let unchanged = self
                    .known
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&id)
                    .is_some_and(|state| state.watch == canon && state.fingerprint == fingerprint);
                if unchanged {
                    continue;
                }
                let already_failed = self
                    .failed
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&id)
                    .is_some_and(|failed| failed == &fingerprint);
                if already_failed {
                    continue;
                }
                let opened = FileVodSource::open(
                    &canon,
                    FileSourceOptions {
                        max_sample_size: self.max_sample_size,
                        ..Default::default()
                    },
                );
                let source = match opened {
                    Ok(source) => source,
                    Err(error) => {
                        self.failed
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(id, fingerprint);
                        tracing::warn!(path = %canon.display(), %error, "skipping unplayable VOD file");
                        continue;
                    }
                };
                let duration = source.duration();
                let source: Arc<dyn rtflow::storage::VodSource> = Arc::new(source);
                let title = rtsp_mount.trim_start_matches('/').to_owned();
                self.dash.upsert_entry(DashVodEntry {
                    id: id.clone(),
                    title: title.clone(),
                    duration,
                    source: source.clone(),
                });
                self.manager.upsert_entry(HlsVodEntry {
                    id: id.clone(),
                    title,
                    duration,
                    source: source.clone(),
                });
                self.prewarm(&id);
                if self.mounts.get(&rtsp_mount).is_some() {
                    self.mounts.unregister(&rtsp_mount);
                }
                match self
                    .mounts
                    .register(Arc::from(rtsp_mount.as_str()), MountConfig::Vod { source })
                {
                    Ok(_) => {
                        self.rtsp_mounted
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert(rtsp_mount.clone());
                    }
                    Err(error) => {
                        tracing::debug!(mount = %rtsp_mount, %error, "RTSP VOD mount register failed");
                    }
                }
                self.known
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        id.clone(),
                        KnownState {
                            watch: canon,
                            fingerprint,
                            duration: duration.unwrap_or_default(),
                            auth_path: rtsp_mount.trim_start_matches('/').to_owned(),
                            rtsp_mount: Some(rtsp_mount),
                        },
                    );
                self.failed
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
            }
        }
        found
    }

    pub fn remove(&self, id: &str) -> bool {
        self.dash.remove_entry(id);
        self.manager.remove_entry(id)
    }

    /// Prune expired recording sessions by directory mtime.
    pub fn prune(&self, retention: Duration) -> usize {
        let root = self
            .root
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        crate::recording::prune_recordings(&root, retention)
    }
}

fn vod_id(root: &Path, directory: &Path) -> Option<String> {
    let relative = directory.strip_prefix(root).ok()?;
    let parts: Vec<String> = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str().map(str::to_owned))
        .collect();
    let (timestamp, parent) = parts.split_last()?;
    if !timestamp.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let prefix = parent
        .join("_")
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    if prefix.is_empty() {
        return None;
    }
    Some(format!("{prefix}@{timestamp}"))
}

fn recording_auth_path(root: &Path, directory: &Path) -> Option<String> {
    let relative = directory.strip_prefix(root).ok()?;
    let parts: Vec<String> = relative
        .parent()?
        .components()
        .filter_map(|component| component.as_os_str().to_str().map(str::to_owned))
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn relative_title(root: &Path, directory: &Path) -> String {
    directory
        .strip_prefix(root)
        .ok()
        .map(|relative| relative.display().to_string())
        .unwrap_or_else(|| directory.display().to_string())
}

fn has_media_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "mp4"
                    | "mov"
                    | "m4v"
                    | "m4a"
                    | "mkv"
                    | "ts"
                    | "m2ts"
                    | "wav"
                    | "h264"
                    | "264"
                    | "avc"
                    | "h265"
                    | "265"
                    | "hevc"
                    | "aac"
                    | "adts"
            )
        })
}

fn collect_media_files(root: &Path, recursive: bool, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if recursive && !entry.file_name().to_string_lossy().starts_with('.') {
                collect_media_files(&path, recursive, depth.saturating_add(1), out);
            }
        } else if (file_type.is_file() || file_type.is_symlink()) && has_media_extension(&path) {
            out.push(path);
        }
    }
}

fn posix_rel(path: &Path) -> String {
    path.components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}

/// Map a candidate file to its catalog id and RTSP mount path, rejecting
/// symlinks that escape the canonical vod root.
fn file_vod_identity(
    canonical_root: &Path,
    recording_root: Option<&Path>,
    mount: &str,
    path: &Path,
) -> Option<(String, String, PathBuf)> {
    let symlink_md = std::fs::symlink_metadata(path).ok()?;
    let (canon, relative) = if symlink_md.file_type().is_symlink() {
        let canon = std::fs::canonicalize(path).ok()?;
        if !canon.starts_with(canonical_root) {
            return None;
        }
        let relative = canon.strip_prefix(canonical_root).ok()?.to_path_buf();
        (canon, relative)
    } else {
        // The walk starts at the canonical root and never recurses into
        // symlinked dirs, so plain files are already root-relative.
        let relative = path.strip_prefix(canonical_root).ok()?.to_path_buf();
        (path.to_path_buf(), relative)
    };
    if !canon.is_file() {
        return None;
    }
    if let Some(recording_root) = recording_root
        && canon.starts_with(recording_root)
    {
        return None;
    }
    if relative.as_os_str().is_empty() {
        return None;
    }
    let mut without_ext = relative.to_path_buf();
    without_ext.set_extension("");
    let id = format!("{}/{}", mount, posix_rel(&without_ext));
    let rtsp_mount = format!("/{}/{}", mount, posix_rel(&relative));
    Some((id, rtsp_mount, canon))
}

fn file_fingerprint(path: &Path, metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    format!("{}:{}:{}", metadata.len(), modified, path.display())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vod_id_is_url_safe() {
        let root = Path::new("/recordings");
        let id = vod_id(root, Path::new("/recordings/live/cam/1700000000")).unwrap();
        assert_eq!(id, "live_cam@1700000000");
        assert!(
            id.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@'))
        );
    }

    #[test]
    fn scan_registers_file_vod_and_rtsp_mount() {
        let unique = format!(
            "rtflow-vod-scan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let base = std::env::temp_dir().join(unique);
        let root = base.join("media");
        let outside = base.join("outside");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let fixture =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/h264-aac.mp4");
        std::fs::copy(&fixture, root.join("sub/movie.mp4")).unwrap();
        std::fs::copy(&fixture, outside.join("secret.mp4")).unwrap();
        std::fs::write(root.join("broken.mp4"), b"not media").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("secret.mp4"), root.join("link.mp4")).unwrap();
        let mounts = Arc::new(MountRegistry::new(1024));
        let hls = Arc::new(HlsVodManager::new(
            Vec::new(),
            rtflow::hls::vod::HlsVodConfig::new(Duration::from_secs(1), base.join("hls-cache")),
        ));
        let dash = Arc::new(DashVodManager::new(
            Vec::new(),
            rtflow::dash::vod::DashVodConfig::new(Duration::from_secs(1), base.join("dash-cache")),
        ));
        let mut config = crate::config::Config::default();
        config.vod.enabled = true;
        config.vod.directories = vec![crate::config::VodDirectory {
            mount: "media".to_owned(),
            root: root.clone(),
            recursive: true,
        }];
        let catalog = VodCatalog::new(&config, hls, dash, mounts.clone());
        assert!(catalog.refresh() >= 1);
        let list = catalog.list();
        let entry = list
            .iter()
            .find(|entry| entry.id == "media/sub/movie")
            .expect("scanned file entry");
        assert_eq!(entry.rtsp.as_deref(), Some("/media/sub/movie.mp4"));
        assert!(mounts.get("/media/sub/movie.mp4").is_some());
        assert!(!list.iter().any(|entry| entry.id.contains("broken")));
        assert!(!list.iter().any(|entry| entry.id.contains("link")));
        std::fs::remove_file(root.join("sub/movie.mp4")).unwrap();
        catalog.refresh();
        assert!(
            !catalog
                .list()
                .iter()
                .any(|entry| entry.id == "media/sub/movie")
        );
        assert!(mounts.get("/media/sub/movie.mp4").is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
