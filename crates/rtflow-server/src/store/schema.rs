pub(super) const VERSION: u32 = 1;

/// v1 baseline schema (fresh-install DDL). Pre-1.0 databases are
/// not migrated; start from an empty state directory.
pub(super) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS paths (
    name TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    publish INTEGER NOT NULL,
    read INTEGER NOT NULL,
    record INTEGER NOT NULL,
    hls INTEGER NOT NULL,
    dash INTEGER NOT NULL,
    flv INTEGER NOT NULL,
    webrtc INTEGER NOT NULL,
    max_readers INTEGER NOT NULL,
    tenant TEXT,
    labels TEXT NOT NULL DEFAULT '{}',
    metadata TEXT NOT NULL DEFAULT 'null',
    source TEXT NOT NULL CHECK (source IN ('api','dynamic')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    expires_at INTEGER,
    revision INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS paths_source ON paths(source);

CREATE TABLE IF NOT EXISTS stream_keys (
    kid TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    roles TEXT NOT NULL,
    paths TEXT NOT NULL,
    protocols TEXT NOT NULL,
    max_connections INTEGER NOT NULL,
    hash TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    enabled INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS proxy_mounts (
    path TEXT PRIMARY KEY,
    enabled INTEGER NOT NULL,
    mode TEXT NOT NULL,
    idle_grace_ms INTEGER,
    description_refresh_ms INTEGER,
    upstreams_enc BLOB NOT NULL,
    outputs TEXT,
    schedule TEXT,
    deleted INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS srt_endpoints (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    direction TEXT NOT NULL CHECK (direction IN ('pull','push')),
    enabled INTEGER NOT NULL,
    remote TEXT NOT NULL,
    stream_id TEXT,
    mount TEXT,
    passphrase_enc BLOB,
    pbkeylen INTEGER NOT NULL,
    latency_ms INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE IF NOT EXISTS idempotency_keys (
    key TEXT PRIMARY KEY,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    status INTEGER NOT NULL,
    response TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idempotency_created ON idempotency_keys(created_at);
"#;

/// Versioned schema upgrades, applied in order when a database is older
/// than `VERSION`.
///
/// Entry `i` upgrades schema version `i + 1` to `i + 2`; the v1 baseline is
/// [`SCHEMA`]. A 1.x schema change must append a migration step here, bump
/// `VERSION`, and cover the upgrade path in `store::tests`.
pub(super) const UPGRADES: &[&str] = &[];
