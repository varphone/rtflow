use super::*;

impl ProxyService {
    pub(super) fn cache_path(&self, path: &str) -> Option<std::path::PathBuf> {
        let directory = self.cache_dir.as_ref()?;
        Some(directory.join(format!("{}.sdp", cache_file_stem(path))))
    }

    pub(super) fn load_cached(&self, path: &str) -> Option<rtflow_media::MediaDescription> {
        let contents = std::fs::read(self.cache_path(path)?).ok()?;
        rtflow_rtsp::sdp::parse(&contents).ok()
    }

    pub(super) async fn store_cached(
        &self,
        path: &str,
        description: &rtflow_media::MediaDescription,
    ) {
        let Some(path) = self.cache_path(path) else {
            return;
        };
        let text = rtflow_rtsp::sdp::encode(description);
        // The describe worker is async; keep filesystem I/O off the runtime.
        let _ = tokio::task::spawn_blocking(move || write_cache_file(&path, &text)).await;
    }
}

fn write_cache_file(path: &std::path::Path, text: &str) {
    let Some(directory) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(directory).is_err() {
        return;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(path) {
        use std::io::Write as _;
        let _ = file.write_all(text.as_bytes());
    }
}

/// Stable, collision-free cache file stem for an upstream path: a safe prefix
/// plus FNV-1a of the raw path (so `/a/b` and `/a_b` cannot share a file).
fn cache_file_stem(path: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in path.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let prefix: String = path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    format!("{prefix}-{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::cache_file_stem;

    #[test]
    fn cache_file_names_do_not_collide_on_sanitized_paths() {
        assert_ne!(cache_file_stem("/a/b"), cache_file_stem("/a_b"));
        assert_ne!(cache_file_stem("/live/cam"), cache_file_stem("/live-cam"));
        assert_eq!(cache_file_stem("/live/cam"), cache_file_stem("/live/cam"));
        assert!(!cache_file_stem("/../secret").contains(".."));
    }
}
