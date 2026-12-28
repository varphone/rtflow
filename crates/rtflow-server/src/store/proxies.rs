use super::{Store, StoreError, StoreResult};
use crate::config::{ProxyMode, ProxyMount};
use rusqlite::{OptionalExtension, params};

pub(crate) fn load_all(store: &Store) -> StoreResult<Vec<ProxyMount>> {
    let connection = store.connection();
    let mut statement = connection.prepare(
        "SELECT path, enabled, mode, idle_grace_ms, description_refresh_ms,
                upstreams_enc, outputs, schedule, revision FROM proxy_mounts
         WHERE deleted = 0 ORDER BY path",
    )?;
    let rows = statement.query_map([], |row| row_to_mount(store, row))?;
    let mut mounts = Vec::new();
    for row in rows {
        mounts.push(row?);
    }
    Ok(mounts)
}

pub(crate) fn insert(store: &Store, mount: &ProxyMount) -> StoreResult<()> {
    let upstreams = serde_json::to_vec(&mount.upstreams)
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let sealed = store.seal(&aad(&mount.path), &upstreams)?;
    let outputs = mount
        .outputs
        .map(|value| serde_json::to_string(&value))
        .transpose()
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let schedule = mount
        .schedule
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let now = crate::paths::unix_now() as i64;
    store.connection().execute(
        "INSERT INTO proxy_mounts (path, enabled, mode, idle_grace_ms,
                                   description_refresh_ms, upstreams_enc, outputs,
                                   schedule, deleted, created_at, updated_at, revision)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,?9,?9,1)
         ON CONFLICT(path) DO UPDATE SET
           enabled=excluded.enabled, mode=excluded.mode,
           idle_grace_ms=excluded.idle_grace_ms,
           description_refresh_ms=excluded.description_refresh_ms,
           upstreams_enc=excluded.upstreams_enc, outputs=excluded.outputs,
           schedule=excluded.schedule, deleted=0,
           updated_at=excluded.updated_at, revision=proxy_mounts.revision+1",
        params![
            mount.path,
            mount.enabled as i64,
            mode_str(mount.mode),
            mount.idle_grace.map(|value| value.as_millis() as i64),
            mount
                .description_refresh
                .map(|value| value.as_millis() as i64),
            sealed,
            outputs,
            schedule,
            now,
        ],
    )?;
    Ok(())
}

pub(crate) fn update(store: &Store, mount: &ProxyMount, expected: u64) -> StoreResult<()> {
    let upstreams = serde_json::to_vec(&mount.upstreams)
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let sealed = store.seal(&aad(&mount.path), &upstreams)?;
    let outputs = mount
        .outputs
        .map(|value| serde_json::to_string(&value))
        .transpose()
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let schedule = mount
        .schedule
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let changed = store.connection().execute(
        "UPDATE proxy_mounts SET enabled=?2, mode=?3, idle_grace_ms=?4,
                                description_refresh_ms=?5, upstreams_enc=?6,
                                outputs=?7, schedule=?8, deleted=0, updated_at=?9,
                                revision=revision+1
         WHERE path=?1 AND revision=?10 AND deleted=0",
        params![
            mount.path,
            mount.enabled as i64,
            mode_str(mount.mode),
            mount.idle_grace.map(|value| value.as_millis() as i64),
            mount
                .description_refresh
                .map(|value| value.as_millis() as i64),
            sealed,
            outputs,
            schedule,
            crate::paths::unix_now() as i64,
            expected as i64,
        ],
    )?;
    if changed == 0 {
        return Err(StoreError::Conflict(mount.path.clone()));
    }
    Ok(())
}

pub(crate) fn revision(store: &Store, path: &str) -> StoreResult<Option<u64>> {
    let connection = store.connection();
    Ok(connection
        .query_row(
            "SELECT revision FROM proxy_mounts WHERE path=?1",
            [path],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .map(|value| value as u64))
}

pub(crate) fn delete(store: &Store, path: &str) -> StoreResult<()> {
    // Soft delete: keep a tombstone row with a bumped revision so the
    // deletion propagates to cluster peers (and stale snapshots
    // cannot resurrect the mount). load_all excludes tombstones.
    let changed = store.connection().execute(
        "UPDATE proxy_mounts SET deleted=1, enabled=0, updated_at=?2,
                                revision=revision+1
         WHERE path=?1 AND deleted=0",
        params![path, crate::paths::unix_now() as i64],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(path.into()));
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn get(store: &Store, path: &str) -> StoreResult<Option<ProxyMount>> {
    let connection = store.connection();
    Ok(connection
        .query_row(
            "SELECT path, enabled, mode, idle_grace_ms, description_refresh_ms,
                    upstreams_enc, outputs, schedule, revision FROM proxy_mounts
             WHERE path=?1 AND deleted=0",
            [path],
            |row| row_to_mount(store, row),
        )
        .optional()?)
}

/// One proxy-mount record exchanged by cluster control sync
/// (encrypted in transit; see control_sync). Tombstones carry
/// deleted=true with a bumped revision and no upstreams.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ProxySyncRecord {
    #[serde(flatten)]
    pub mount: ProxyMount,
    #[serde(default = "initial_revision")]
    pub revision: u64,
    #[serde(default)]
    pub deleted: bool,
}

fn initial_revision() -> u64 {
    1
}

/// Full snapshot including tombstones, ordered by path.
pub(crate) fn snapshot(store: &Store) -> StoreResult<Vec<ProxySyncRecord>> {
    let connection = store.connection();
    let mut statement = connection.prepare(
        "SELECT path, enabled, mode, idle_grace_ms, description_refresh_ms,
                upstreams_enc, outputs, schedule, revision, deleted
         FROM proxy_mounts ORDER BY path",
    )?;
    let rows = statement.query_map([], |row| {
        let mount = row_to_mount(store, row)?;
        let revision = row.get::<_, i64>(8)? as u64;
        let deleted = row.get::<_, i64>(9)? != 0;
        Ok((mount, revision, deleted))
    })?;
    let mut records = Vec::new();
    for row in rows {
        let (mut mount, revision, deleted) = row?;
        if deleted {
            // Tombstones carry no credentials: the sealed blob
            // stays local-only and never enters a sync payload.
            mount.upstreams.clear();
        }
        records.push(ProxySyncRecord {
            mount,
            revision,
            deleted,
        });
    }
    Ok(records)
}

/// Merge a remote record: last-write-wins by revision. Returns
/// true when local state changed (including tombstone applies).
pub(crate) fn apply_remote(store: &Store, record: &ProxySyncRecord) -> StoreResult<bool> {
    let mount = &record.mount;
    if record.revision <= revision(store, &mount.path)?.unwrap_or(0) {
        return Ok(false);
    }
    let upstreams = if record.deleted {
        Vec::new()
    } else {
        mount.upstreams.clone()
    };
    let plain =
        serde_json::to_vec(&upstreams).map_err(|error| StoreError::Data(error.to_string()))?;
    let sealed = store.seal(&aad(&mount.path), &plain)?;
    let outputs = mount
        .outputs
        .map(|value| serde_json::to_string(&value))
        .transpose()
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let schedule = mount
        .schedule
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| StoreError::Data(error.to_string()))?;
    let now = crate::paths::unix_now() as i64;
    store.connection().execute(
        "INSERT INTO proxy_mounts (path, enabled, mode, idle_grace_ms,
                                   description_refresh_ms, upstreams_enc, outputs,
                                   schedule, deleted, created_at, updated_at, revision)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?10,?11)
         ON CONFLICT(path) DO UPDATE SET
           enabled=excluded.enabled, mode=excluded.mode,
           idle_grace_ms=excluded.idle_grace_ms,
           description_refresh_ms=excluded.description_refresh_ms,
           upstreams_enc=excluded.upstreams_enc, outputs=excluded.outputs,
           schedule=excluded.schedule, deleted=excluded.deleted,
           updated_at=excluded.updated_at, revision=excluded.revision",
        params![
            mount.path,
            mount.enabled as i64,
            mode_str(mount.mode),
            mount.idle_grace.map(|value| value.as_millis() as i64),
            mount
                .description_refresh
                .map(|value| value.as_millis() as i64),
            sealed,
            outputs,
            schedule,
            record.deleted as i64,
            now,
            record.revision as i64,
        ],
    )?;
    Ok(true)
}

fn row_to_mount(store: &Store, row: &rusqlite::Row<'_>) -> rusqlite::Result<ProxyMount> {
    let encrypted: Vec<u8> = row.get(5)?;
    let path: String = row.get(0)?;
    let upstreams = store
        .open_secret(&aad(&path), &encrypted)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let outputs = row
        .get::<_, Option<String>>(6)?
        .and_then(|value| serde_json::from_str(&value).ok());
    let schedule = row
        .get::<_, Option<String>>(7)?
        .and_then(|value| serde_json::from_str(&value).ok());
    Ok(ProxyMount {
        path,
        enabled: row.get::<_, i64>(1)? != 0,
        mode: if row.get::<_, String>(2)?.eq_ignore_ascii_case("always") {
            ProxyMode::Always
        } else {
            ProxyMode::OnDemand
        },
        idle_grace: row
            .get::<_, Option<i64>>(3)?
            .map(|value| std::time::Duration::from_millis(value as u64)),
        description_refresh: row
            .get::<_, Option<i64>>(4)?
            .map(|value| std::time::Duration::from_millis(value as u64)),
        outputs,
        schedule,
        upstreams,
    })
}

fn mode_str(mode: ProxyMode) -> &'static str {
    if mode.is_always() {
        "always"
    } else {
        "on-demand"
    }
}

fn aad(path: &str) -> String {
    format!("proxy:{path}:upstreams")
}
