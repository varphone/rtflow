use super::*;

#[test]
fn migrations_and_store_info() {
    let store = Store::open_in_memory().unwrap();
    let info = store.info().unwrap();
    assert_eq!(info.schema_version, 1);
    let columns: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('proxy_mounts') WHERE name IN ('outputs','schedule','deleted')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(columns, 3);
    let connection = store.connection();
    let table: String = connection
        .query_row(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='paths'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(table, "paths");
}

#[test]
fn secrets_are_bound_to_aad() {
    let store = Store::open_in_memory().unwrap();
    let sealed = store.seal("proxy:/cam:upstreams", b"secret").unwrap();
    assert_eq!(
        store.open_secret("proxy:/cam:upstreams", &sealed).unwrap(),
        b"secret"
    );
    assert!(
        store
            .open_secret("proxy:/other:upstreams", &sealed)
            .is_err()
    );
}

#[test]
fn proxy_outputs_roundtrip() {
    use crate::config::{ProxyMount, ProxyOutputs, ProxyUpstream};
    let store = Store::open_in_memory().unwrap();
    let mount = ProxyMount {
        path: "/pull/cam".into(),
        mode: crate::config::ProxyMode::Always,
        outputs: Some(ProxyOutputs {
            dash: true,
            record: true,
            max_readers: 4,
            ..ProxyOutputs::default()
        }),
        schedule: Some(crate::config::ProxySchedule {
            days: vec![
                crate::config::ScheduleDay::Mon,
                crate::config::ScheduleDay::Fri,
            ],
            start: "08:00".into(),
            end: "18:00".into(),
        }),
        upstreams: vec![ProxyUpstream {
            url: "rtsp://127.0.0.1/live".into(),
            ..ProxyUpstream::default()
        }],
        ..ProxyMount::default()
    };
    super::proxies::insert(&store, &mount).unwrap();
    let loaded = super::proxies::load_all(&store).unwrap();
    assert_eq!(loaded, vec![mount]);
}

#[test]
fn proxy_row_with_null_outputs_loads_none() {
    let store = Store::open_in_memory().unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO proxy_mounts (path, enabled, mode, idle_grace_ms,
                                       description_refresh_ms, upstreams_enc, outputs,
                                       created_at, updated_at, revision)
             VALUES ('/legacy', 1, 'always', NULL, NULL, x'00', NULL, 1, 1, 1)",
            [],
        )
        .unwrap();
    let loaded = super::proxies::load_all(&store).unwrap();
    assert_eq!(loaded.len(), 1);
    assert!(loaded[0].outputs.is_none());
}

#[test]
fn proxy_delete_tombstone_and_recreate() {
    use crate::config::{ProxyMount, ProxyUpstream};
    let store = Store::open_in_memory().unwrap();
    let mount = ProxyMount {
        path: "/pull/cam".into(),
        upstreams: vec![ProxyUpstream {
            url: "rtsp://127.0.0.1/live".into(),
            password: Some("s3cret".into()),
            ..ProxyUpstream::default()
        }],
        ..ProxyMount::default()
    };
    super::proxies::insert(&store, &mount).unwrap();
    assert_eq!(
        super::proxies::revision(&store, "/pull/cam").unwrap(),
        Some(1)
    );
    super::proxies::delete(&store, "/pull/cam").unwrap();
    assert!(super::proxies::load_all(&store).unwrap().is_empty());
    assert_eq!(
        super::proxies::revision(&store, "/pull/cam").unwrap(),
        Some(2)
    );
    let snapshot = super::proxies::snapshot(&store).unwrap();
    assert_eq!(snapshot.len(), 1);
    assert!(snapshot[0].deleted);
    assert!(snapshot[0].mount.upstreams.is_empty());
    assert!(super::proxies::delete(&store, "/pull/cam").is_err());
    super::proxies::insert(&store, &mount).unwrap();
    assert_eq!(
        super::proxies::revision(&store, "/pull/cam").unwrap(),
        Some(3)
    );
    let loaded = super::proxies::load_all(&store).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].upstreams[0].password.as_deref(), Some("s3cret"));
}

#[test]
fn proxy_apply_remote_respects_revision() {
    use super::proxies::ProxySyncRecord;
    use crate::config::{ProxyMount, ProxyUpstream};
    let store = Store::open_in_memory().unwrap();
    let mount = ProxyMount {
        path: "/pull/cam".into(),
        upstreams: vec![ProxyUpstream {
            url: "rtsp://127.0.0.1/live".into(),
            password: Some("s3cret".into()),
            ..ProxyUpstream::default()
        }],
        ..ProxyMount::default()
    };
    let record = ProxySyncRecord {
        mount: mount.clone(),
        revision: 5,
        deleted: false,
    };
    assert!(super::proxies::apply_remote(&store, &record).unwrap());
    assert_eq!(
        super::proxies::revision(&store, "/pull/cam").unwrap(),
        Some(5)
    );
    let loaded = super::proxies::load_all(&store).unwrap();
    assert_eq!(loaded[0].upstreams[0].password.as_deref(), Some("s3cret"));
    let stale = ProxySyncRecord {
        mount: ProxyMount {
            path: "/pull/cam".into(),
            ..ProxyMount::default()
        },
        revision: 3,
        deleted: true,
    };
    assert!(!super::proxies::apply_remote(&store, &stale).unwrap());
    assert_eq!(super::proxies::load_all(&store).unwrap().len(), 1);
    let tombstone = ProxySyncRecord {
        revision: 6,
        deleted: true,
        ..stale
    };
    assert!(super::proxies::apply_remote(&store, &tombstone).unwrap());
    assert!(super::proxies::load_all(&store).unwrap().is_empty());
}

#[test]
fn srt_insert_update_reject_duplicate_name_and_mount() {
    use super::srt::{SrtDirection, SrtRecord};
    let store = Store::open_in_memory().unwrap();
    let rec = |id: &str, name: &str, mount: &str| SrtRecord {
        id: id.into(),
        name: name.into(),
        enabled: true,
        direction: SrtDirection::Pull,
        remote: "192.0.2.1:9000".into(),
        stream_id: None,
        mount: Some(mount.into()),
        passphrase: None,
        pbkeylen: 0,
        latency_ms: None,
        revision: 0,
    };
    super::srt::insert(&store, &rec("a", "cam-1", "/live/a")).unwrap();
    assert!(super::srt::insert(&store, &rec("b", "cam-1", "/live/b")).is_err());
    assert!(super::srt::insert(&store, &rec("c", "cam-2", "/live/a")).is_err());
    let mut push = rec("d", "cam-1", "/live/a");
    push.direction = SrtDirection::Push;
    super::srt::insert(&store, &push).unwrap();
    super::srt::insert(&store, &rec("e", "", "/live/e")).unwrap();
    super::srt::insert(&store, &rec("f", "", "/live/f")).unwrap();
    let clash = rec("a", "cam-9", "/live/e");
    assert!(super::srt::update(&store, &clash, 1).is_err());
    let renamed = rec("a", "cam-9", "/live/a");
    super::srt::update(&store, &renamed, 1).unwrap();
    let loaded = super::srt::load_all(&store).unwrap();
    assert_eq!(
        loaded.iter().find(|record| record.id == "a").unwrap().name,
        "cam-9"
    );
}

#[test]
fn opens_v1_database_and_keeps_proxy_without_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let database = state.join("rtflow.db");
    {
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.execute_batch(super::schema::SCHEMA).unwrap();
        connection
            .execute(
                "INSERT INTO proxy_mounts (path, enabled, mode, idle_grace_ms,
                                           description_refresh_ms, upstreams_enc,
                                           created_at, updated_at, revision)
                 VALUES ('/legacy', 1, 'on-demand', NULL, NULL, x'00', 1, 1, 1)",
                [],
            )
            .unwrap();
        connection.pragma_update(None, "user_version", 1).unwrap();
    }
    let store = Store::open(&crate::config::StorageSection::default(), state).unwrap();
    assert_eq!(store.info().unwrap().schema_version, 1);
    let mounts = super::proxies::load_all(&store).unwrap();
    assert_eq!(mounts.len(), 1);
    assert_eq!(mounts[0].path, "/legacy");
    assert!(mounts[0].outputs.is_none());
}

#[test]
fn schema_upgrades_apply_versioned_steps() {
    let mut connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(super::schema::SCHEMA).unwrap();
    connection.pragma_update(None, "user_version", 1).unwrap();
    let steps = [
        "CREATE TABLE upgrade_v2 (id INTEGER PRIMARY KEY);",
        "CREATE TABLE upgrade_v3 (id INTEGER PRIMARY KEY);",
    ];
    super::migrate_with(&mut connection, 3, &steps).unwrap();
    let version: u32 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, 3);
    for table in ["upgrade_v2", "upgrade_v3"] {
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "table {table}");
    }
    // Re-running on an up-to-date database is a no-op.
    super::migrate_with(&mut connection, 3, &steps).unwrap();
    // An incomplete upgrade chain is rejected instead of half-upgrading.
    let mut stale = rusqlite::Connection::open_in_memory().unwrap();
    stale.execute_batch(super::schema::SCHEMA).unwrap();
    stale.pragma_update(None, "user_version", 1).unwrap();
    let partial = ["CREATE TABLE partial (id INTEGER);"];
    assert!(super::migrate_with(&mut stale, 3, &partial).is_err());
    let still: u32 = stale
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(still, 1);
}
