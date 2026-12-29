//! Append-only JSON Lines audit log.
//!
//! Records control-plane changes and authentication decisions so operators can
//! answer "who changed what, when" without scraping text logs. Rotates by size;
//! secrets and tokens are never written (callers pass ids, not credentials).
use serde::Serialize;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Serialize)]
pub struct AuditEvent {
    pub ts: u64,
    /// Machine-readable action, e.g. `path.create`, `auth.deny`, `key.issue`.
    pub action: &'static str,
    pub result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl AuditEvent {
    pub fn new(action: &'static str, result: &'static str) -> Self {
        Self {
            ts: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            action,
            result,
            path: None,
            protocol: None,
            role: None,
            user: None,
            key_id: None,
            peer: None,
            detail: None,
        }
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn protocol(mut self, protocol: impl Into<String>) -> Self {
        self.protocol = Some(protocol.into());
        self
    }

    pub fn role(mut self, role: impl Into<String>) -> Self {
        self.role = Some(role.into());
        self
    }

    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    pub fn key_id(mut self, key_id: impl Into<String>) -> Self {
        self.key_id = Some(key_id.into());
        self
    }

    pub fn peer(mut self, peer: impl Into<String>) -> Self {
        self.peer = Some(peer.into());
        self
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

pub struct AuditLog {
    file: PathBuf,
    max_bytes: u64,
    max_files: usize,
    lock: Mutex<()>,
}

impl AuditLog {
    pub fn new(file: PathBuf, max_bytes: u64, max_files: usize) -> Self {
        Self {
            file,
            max_bytes: max_bytes.max(1024),
            max_files: max_files.max(1),
            lock: Mutex::new(()),
        }
    }

    /// Best-effort write: auditing must never fail the operation it records.
    pub fn record(&self, event: &AuditEvent) {
        let _guard = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(parent) = self.file.parent()
            && fs::create_dir_all(parent).is_err()
        {
            return;
        }
        self.rotate_if_needed();
        let Ok(line) = serde_json::to_string(event) else {
            return;
        };
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)
        else {
            return;
        };
        let _ = writeln!(file, "{line}");
    }

    fn rotate_if_needed(&self) {
        let Ok(metadata) = fs::metadata(&self.file) else {
            return;
        };
        if metadata.len() < self.max_bytes {
            return;
        }
        for index in (1..self.max_files).rev() {
            let from = rotated_path(&self.file, index);
            let to = rotated_path(&self.file, index.saturating_add(1));
            if from.exists() {
                let _ = fs::rename(&from, to);
            }
        }
        let _ = fs::rename(&self.file, rotated_path(&self.file, 1));
    }

    pub fn path(&self) -> &Path {
        &self.file
    }

    /// Newest-first audit events, reading rotated files oldest to newest.
    /// Malformed lines are skipped so one partial write cannot hide history.
    pub fn recent(&self, limit: usize) -> Vec<serde_json::Value> {
        self.query(limit.min(1000), 0, &AuditFilter::default()).0
    }

    /// Filtered, paginated query over the whole retained history.
    /// Returns the requested newest-first window plus the total
    /// number of matching events. Iteration is newest-first (current
    /// file, then rotations in descending age) and only the window
    /// is materialized, so memory stays bounded by `limit` no
    /// matter how large the rotated history grows.
    pub fn query(
        &self,
        limit: usize,
        offset: usize,
        filter: &AuditFilter<'_>,
    ) -> (Vec<serde_json::Value>, usize) {
        let needle = filter.text.map(str::to_lowercase);
        let mut paths: Vec<PathBuf> = vec![self.file.clone()];
        paths.extend(
            (1..self.max_files)
                .map(|index| rotated_path(&self.file, index))
                .filter(|path| path.is_file()),
        );
        let mut total = 0usize;
        let mut window: Vec<serde_json::Value> = Vec::new();
        for path in paths {
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            for line in text.lines().rev() {
                let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                if !audit_event_matches(&value, filter, needle.as_deref()) {
                    continue;
                }
                if total >= offset && window.len() < limit {
                    window.push(value);
                }
                total = total.saturating_add(1);
            }
        }
        (window, total)
    }
}

/// Server-side filter for audit queries, mirroring the console's
/// kind/category/text controls.
#[derive(Default)]
pub struct AuditFilter<'a> {
    pub text: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub category: Option<&'a str>,
}

fn audit_event_matches(
    event: &serde_json::Value,
    filter: &AuditFilter<'_>,
    needle: Option<&str>,
) -> bool {
    let action = event
        .get("action")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    match filter.kind {
        Some("auth") if !action.starts_with("auth.") => return false,
        Some("change") if action.starts_with("auth.") => return false,
        _ => {}
    }
    if let Some(category) = filter.category.filter(|category| *category != "all")
        && !action.starts_with(&format!("{category}."))
    {
        return false;
    }
    if let Some(needle) = needle.filter(|needle| !needle.is_empty()) {
        let field = |key: &str| {
            event
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
        };
        let haystack = format!(
            "{action}\n{}\n{}\n{}\n{}",
            field("path"),
            field("user"),
            field("detail"),
            field("peer")
        );
        if !haystack.to_lowercase().contains(needle) {
            return false;
        }
    }
    true
}

fn rotated_path(file: &Path, index: usize) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_json_lines_and_rotates() {
        let dir = std::env::temp_dir().join(format!("rtflow-audit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log = AuditLog::new(dir.join("audit.log"), 512, 3);
        for index in 0..50 {
            log.record(
                &AuditEvent::new("path.create", "ok")
                    .path(format!("live/cam{index}"))
                    .user("admin"),
            );
        }
        let text = fs::read_to_string(log.path()).unwrap();
        assert!(text.contains("\"action\":\"path.create\""));
        assert!(dir.join("audit.log.1").exists());
        let recent = log.recent(5);
        assert_eq!(recent.len(), 5);
        assert!(recent[0]["ts"].as_u64().unwrap() >= recent[4]["ts"].as_u64().unwrap());
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn query_filters_and_paginates_newest_first() {
        let dir = std::env::temp_dir().join(format!("rtflow-audit-query-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log = AuditLog::new(dir.join("audit.log"), 1 << 20, 3);
        for index in 0..10 {
            log.record(
                &AuditEvent::new("path.create", "ok")
                    .path(format!("live/cam{index}"))
                    .user("admin"),
            );
        }
        for _ in 0..3 {
            log.record(&AuditEvent::new("auth.deny", "denied").path("live/cam1"));
        }
        let (page, total) = log.query(2, 0, &AuditFilter::default());
        assert_eq!(total, 13);
        assert_eq!(page.len(), 2);
        let (page2, _) = log.query(2, 2, &AuditFilter::default());
        assert_eq!(page2.len(), 2);
        assert_eq!(page[0]["action"], "auth.deny");
        assert_eq!(page2[1]["path"], "live/cam9");
        let (auth, auth_total) = log.query(
            10,
            0,
            &AuditFilter {
                kind: Some("auth"),
                ..AuditFilter::default()
            },
        );
        assert_eq!(auth_total, 3);
        assert_eq!(auth.len(), 3);
        let (found, found_total) = log.query(
            10,
            0,
            &AuditFilter {
                text: Some("CAM1"),
                category: Some("path"),
                ..AuditFilter::default()
            },
        );
        assert_eq!(found_total, 1);
        assert_eq!(found[0]["path"], "live/cam1");
        let _ = fs::remove_dir_all(&dir);
    }
}
