//! HTTP control-plane API (paths, keys, recordings, VOD, discovery).
mod ha;
mod helper;
use helper::expected_revision;
mod onvif;
mod proxy;
mod respond;
use respond::{api_json, api_open_json, api_public_json, api_write, audit};
mod srt;
mod status;
use crate::{
    audit::{AuditEvent, AuditLog},
    config::Config,
    discovery::DiscoveryService,
    keys::{KeySpec, KeyStore},
    paths::{PathSpec, PathStore},
    recording::RecordingSupervisor,
    vod::VodCatalog,
};
use base64::Engine as _;
use rtflow::{
    MountRegistry,
    http::{Handler, HttpRequest, HttpServer, Method, ResponseWriter},
};
use serde::Deserialize;
use serde_json::json;
use status::{proxy_json, srt_status_json};
use std::path::PathBuf;
use std::sync::Arc;
use subtle::ConstantTimeEq;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn register_api_routes(
    http: &HttpServer,
    config: Arc<Config>,
    discovery: Arc<DiscoveryService>,
    paths: Arc<PathStore>,
    keys: Arc<KeyStore>,
    store: Arc<crate::store::Store>,
    vod: Arc<VodCatalog>,
    recording: Arc<RecordingSupervisor>,
    mounts: Arc<MountRegistry>,
    audit_log: Option<Arc<AuditLog>>,
    admin: Option<Arc<rtflow::admin::Admin>>,
    srt_listener: Option<Arc<std::sync::RwLock<Vec<rtflow::srt::SrtConnectionStats>>>>,
    srt: Arc<crate::srt_supervisor::SrtSupervisor>,
    proxies: Arc<rtflow::server::ProxyService>,
    proxy_config: Arc<std::sync::RwLock<crate::config::ProxySection>>,
    proxy_event_sink: Arc<dyn rtflow::EventSink>,
    proxy_cancel: tokio_util::sync::CancellationToken,
    last_reload: Arc<std::sync::Mutex<Option<crate::server::ReloadReport>>>,
    config_path: Option<PathBuf>,
    ha_cluster: Option<Arc<rtflow::ha::ClusterTable>>,
    ha_term: Option<Arc<std::sync::atomic::AtomicU64>>,
    ha_identity: Option<(u64, String)>,
) {
    let state = ApiState {
        config,
        discovery,
        paths,
        keys,
        store,
        vod,
        recording,
        mounts,
        audit: audit_log,
        admin,
        srt_listener,
        srt,
        proxies,
        proxy_config,
        proxy_event_sink,
        proxy_cancel,
        last_reload,
        config_path,
        ha_cluster,
        ha_identity,
        ha_term,
        idempotency: std::sync::Mutex::new(std::collections::HashMap::new()),
    };
    let state = Arc::new(state);
    http.add_route(
        Method::Get,
        "/.well-known/rtflow",
        api_open_json(state.clone(), |state, _req| async move {
            Ok(json!({
                "name": state.config.server.name,
                "version": env!("CARGO_PKG_VERSION"),
                "protocols": {
                    "rtsp": state.config.rtsp.enabled,
                    "rtmp": state.config.rtmp.enabled,
                    "srt": state.config.srt.enabled,
                    "webrtc": state.config.webrtc.enabled,
                    "hls": state.config.hls.enabled,
                    "dash": state.config.dash.enabled,
                    "flv": state.config.flv.enabled,
                },
                "api": "/api/v1/discovery"
            }))
        }),
    )
    .await;
    if state.config.discovery.compat_mediamtx {
        http.add_route(
            Method::Get,
            "/v3/paths/list",
            api_public_json(state.clone(), |state, _req| async move {
                let paths = state.discovery.list();
                let items: Vec<serde_json::Value> = paths
                    .iter()
                    .map(|path| {
                        json!({
                            "name": path.name,
                            "confName": path.name,
                            "source": if path.publisher { "publisher" } else { "unknown" },
                            "ready": path.online,
                            "readyTime": null,
                            "tracks": path.tracks.iter().map(|track| track.codec.clone()).collect::<Vec<_>>(),
                            "bytesReceived": path.bytes,
                            "readers": path.readers,
                        })
                    })
                    .collect();
                Ok(json!({
                    "itemCount": items.len(),
                    "pageCount": 1,
                    "items": items,
                }))
            }),
        )
        .await;
        http.add_route(
            Method::Get,
            "/v3/paths/get/*",
            api_public_json(state.clone(), |state, req| async move {
                let name = req.path.strip_prefix("/v3/paths/get/").unwrap_or("");
                state
                    .discovery
                    .status(name)
                    .map(|path| {
                        json!({
                            "name": path.name,
                            "ready": path.online,
                            "source": if path.publisher { "publisher" } else { "unknown" },
                            "tracks": path.tracks.iter().map(|track| track.codec.clone()).collect::<Vec<_>>(),
                            "bytesReceived": path.bytes,
                            "readers": path.readers,
                        })
                    })
                    .ok_or((404, "path not found".into()))
            }),
        )
        .await;
    }
    http.add_route(
        Method::Get,
        "/api/v1/version",
        api_open_json(state.clone(), |_state, _req| async move {
            Ok(json!({"name": env!("CARGO_PKG_NAME"), "version": env!("CARGO_PKG_VERSION")}))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        "/api/v1/discovery",
        api_public_json(state.clone(), |state, _req| async move {
            Ok(serde_json::to_value(state.discovery.discovery()).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        "/api/v1/time",
        Arc::new(|_req, mut writer| {
            Box::pin(async move {
                let now = chrono::Utc::now()
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string();
                writer
                    .write_body(200, "text/plain; charset=utf-8", now.as_bytes())
                    .await?;
                Ok(writer)
            })
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        "/api/v1/vods",
        api_public_json(state.clone(), |state, _req| async move {
            Ok(serde_json::to_value(state.vod.list()).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        "/api/v1/srt",
        api_public_json(state.clone(), |state, _req| async move {
            Ok(srt_status_json(&state))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        "/api/v1/proxies",
        api_public_json(state.clone(), |state, _req| async move {
            Ok(serde_json::json!({ "proxies": proxy_json(&state) }))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        "/api/v1/paths",
        api_public_json(state.clone(), |state, _req| async move {
            Ok(serde_json::to_value(state.discovery.list()).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        "/api/v1/paths/*",
        api_public_json(state.clone(), |state, req| async move {
            let Some(name) = req.path.strip_prefix("/api/v1/paths/") else {
                return Err((400, "missing path".to_string()));
            };
            state
                .discovery
                .status(name)
                .map(|status| serde_json::to_value(status).unwrap_or_default())
                .ok_or((404, "path not found".into()))
        }),
    )
    .await;
    // Administrative endpoints use the console credentials (Basic) so they
    // are usable from scripts without a browser session.
    http.add_route(
        Method::Get,
        &state.admin_path("/paths"),
        api_json(state.clone(), |state, _req| async move {
            Ok(serde_json::to_value(state.discovery.list()).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/paths/config"),
        api_json(state.clone(), |state, _req| async move {
            Ok(serde_json::to_value(state.paths.list()).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/paths/*"),
        api_json(state.clone(), |state, req| async move {
            let Some(name) = req.path.strip_prefix(&state.admin_path("/paths/")) else {
                return Err((400, "missing path".to_string()));
            };
            if !state.paths.known(name) {
                return Err((404, "path not found".into()));
            }
            Ok(serde_json::to_value(state.paths.resolve(name)).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/paths"),
        api_write(state.clone(), |state, req| async move {
            let body: CreatePath = serde_json::from_slice(&req.body)
                .map_err(|error| (400, format!("invalid body: {error}")))?;
            match state.paths.create(&body.name, body.spec) {
                Ok(record) => {
                    audit(
                        &state,
                        AuditEvent::new("path.create", "ok")
                            .path(&record.name)
                            .detail(format!("source={:?}", record.source)),
                    );
                    Ok(serde_json::to_value(record).unwrap_or_default())
                }
                Err(error) => {
                    audit(
                        &state,
                        AuditEvent::new("path.create", "failed")
                            .path(&body.name)
                            .detail(error.to_string()),
                    );
                    Err((409, error.to_string()))
                }
            }
        }),
    )
    .await;
    http.add_route(
        Method::Patch,
        &state.admin_path("/paths/*"),
        api_write(state.clone(), |state, req| async move {
            let Some(name) = req.path.strip_prefix(&state.admin_path("/paths/")) else {
                return Err((400, "missing path".to_string()));
            };
            if let Some(expected) = req.header("if-match") {
                let current = state.paths.get(name);
                let Some(record) = current else {
                    return Err((404, "path not found".to_string()));
                };
                let expected = expected.trim().trim_matches('"');
                if expected != record.updated_at.to_string()
                    && expected != record.revision.to_string()
                {
                    return Err((
                        412,
                        format!(
                            "precondition failed: current revision is {}",
                            record.revision
                        ),
                    ));
                }
            }
            let patch: crate::paths::PathPatch = serde_json::from_slice(&req.body)
                .map_err(|error| (400, format!("invalid body: {error}")))?;
            match state.paths.patch(name, patch) {
                Ok(record) => {
                    audit(&state, AuditEvent::new("path.update", "ok").path(name));
                    Ok(serde_json::to_value(record).unwrap_or_default())
                }
                Err(error) => {
                    audit(
                        &state,
                        AuditEvent::new("path.update", "failed")
                            .path(name)
                            .detail(error.to_string()),
                    );
                    Err((404, error.to_string()))
                }
            }
        }),
    )
    .await;
    http.add_route(
        Method::Delete,
        &state.admin_path("/paths/*"),
        api_write(state.clone(), |state, req| async move {
            let Some(name) = req.path.strip_prefix(&state.admin_path("/paths/")) else {
                return Err((400, "missing path".to_string()));
            };
            if state.paths.get(name).is_some_and(|record| {
                record
                    .metadata
                    .get("managed_by")
                    .and_then(serde_json::Value::as_str)
                    == Some("rtsp-pull")
            }) {
                return Err((
                    409,
                    "path is managed by an RTSP pull source; delete the pull source instead".into(),
                ));
            }
            let record = match state.paths.remove(name) {
                Ok(record) => record,
                Err(error) => {
                    audit(
                        &state,
                        AuditEvent::new("path.delete", "failed")
                            .path(name)
                            .detail(error.to_string()),
                    );
                    return Err((404, error.to_string()));
                }
            };
            if let Some(mount) = state.mounts.unregister(&format!("/{name}")) {
                mount.mount().cancel.cancel();
            }
            audit(&state, AuditEvent::new("path.delete", "ok").path(name));
            Ok(serde_json::to_value(record).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/kick"),
        api_write(state.clone(), |state, req| async move {
            let Some(name) = req.query.get("path").map(String::as_str) else {
                return Err((400, "missing path".to_string()));
            };
            let Some(mount) = state.mounts.unregister(&format!("/{name}")) else {
                return Err((404, "mount is not online".to_string()));
            };
            mount.mount().cancel.cancel();
            audit(&state, AuditEvent::new("path.kick", "ok").path(name));
            Ok(json!({"ok": true}))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/vods"),
        api_json(state.clone(), |state, req| async move {
            let vod = state.vod.clone();
            // cache_size walks generated cache directories; keep it
            // off the async runtime workers.
            if let Some(raw_limit) = req.query.get("limit") {
                let limit = raw_limit.parse::<usize>().unwrap_or(24).clamp(1, 1000);
                let offset = req
                    .query
                    .get("offset")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                let sort = req.query.get("sort").cloned().unwrap_or_default();
                let cache = req.query.get("cache").cloned().unwrap_or_default();
                let query = req.query.get("q").cloned().unwrap_or_default();
                let (items, total) = tokio::task::spawn_blocking(move || {
                    vod.list_with_cache_window(offset, limit, &sort, &cache, &query)
                })
                .await
                .unwrap_or_default();
                return Ok(json!({
                    "items": items,
                    "total": total,
                    "limit": limit,
                    "offset": offset,
                }));
            }
            let list = tokio::task::spawn_blocking(move || vod.list_with_cache())
                .await
                .unwrap_or_default();
            Ok(serde_json::to_value(list).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/vods/{id}/refresh"),
        api_write(state.clone(), |state, req| async move {
            let Some(id) = req.path_params.first() else {
                return Err((400, "missing id".to_string()));
            };
            let id = id.clone();
            let vod = state.vod.clone();
            let task_id = id.clone();
            let invalidated = tokio::task::spawn_blocking(move || vod.invalidate(&task_id))
                .await
                .map_err(|error| (500, error.to_string()))?;
            match invalidated {
                Ok(true) => {
                    audit(
                        &state,
                        AuditEvent::new("vod.refresh", "ok").detail(format!("id={id}")),
                    );
                    Ok(json!({"ok": true}))
                }
                Ok(false) => Err((404, "vod not found".to_string())),
                Err(error) => Err((500, error.to_string())),
            }
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/vods/refresh"),
        api_write(state.clone(), |state, _req| async move {
            let count = state.vod.refresh();
            audit(
                &state,
                AuditEvent::new("vod.refresh", "ok").detail(format!("entries={count}")),
            );
            Ok(json!({"count": count}))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/config"),
        api_json(state.clone(), |state, _req| async move {
            let toml = state
                .config
                .redacted()
                .to_toml()
                .map_err(|error| (500, error.to_string()))?;
            let info = state
                .store
                .info()
                .map_err(|error| (500, error.to_string()))?;
            Ok(json!({
                "toml": toml,
                "storage": {
                    "schema_version": info.schema_version,
                    "bytes": info.bytes,
                },
            }))
        }),
    )
    .await;
    http.add_route(
        Method::Put,
        &state.admin_path("/config"),
        api_write(state.clone(), |state, req| async move {
            let Some(config_path) = state.config_path.clone() else {
                return Err((409, "no config file configured for this server".to_string()));
            };
            let body: ConfigWriteBody = serde_json::from_slice(&req.body)
                .map_err(|error| (400, format!("invalid config payload: {error}")))?;
            if body.toml.contains("<redacted>") {
                return Err((400, "config contains redacted secrets; replace <redacted> with real values before saving".to_string()));
            }
            let new_config = Config::from_toml(&body.toml).map_err(|error| (400, error.to_string()))?;
            new_config.validate().map_err(|error| (400, error.to_string()))?;
            write_config_atomic(&config_path, &body.toml)?;
            audit(&state, AuditEvent::new("config.write", "ok").detail(format!("path={}", config_path.display())));
            let signalled = signal_self_reload();
            Ok(json!({"written": true, "reload_signalled": signalled, "config_path": config_path.display().to_string()}))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/config-json"),
        api_json(state.clone(), |state, _req| async move {
            let mut value = serde_json::to_value(state.config.redacted()).unwrap_or_default();
            blank_redacted_secrets(&mut value);
            Ok(json!({"config": value}))
        }),
    )
    .await;
    http.add_route(
        Method::Put,
        &state.admin_path("/config-json"),
        api_write(state.clone(), |state, req| async move {
            let Some(config_path) = state.config_path.clone() else {
                return Err((409, "no config file configured for this server".to_string()));
            };
            let mut incoming: serde_json::Value = serde_json::from_slice(&req.body)
                .map_err(|error| (400, format!("invalid config payload: {error}")))?;
            // Secrets arrive blanked (null) from the form view; restore
            // them from the on-disk config so editing other fields
            // can never erase or placeholder-out credentials.
            let on_disk = std::fs::read_to_string(&config_path)
                .map_err(|error| (500, format!("cannot read current config: {error}")))?;
            let base = Config::from_toml(&on_disk).map_err(|error| (400, error.to_string()))?;
            let base_value = serde_json::to_value(&base).unwrap_or_default();
            let redacted_value = serde_json::to_value(base.redacted()).unwrap_or_default();
            restore_redacted_secrets(&mut incoming, &base_value, &redacted_value);
            let new_config: Config = serde_json::from_value(incoming)
                .map_err(|error| (400, format!("invalid config payload: {error}")))?;
            new_config.validate().map_err(|error| (400, error.to_string()))?;
            let toml = new_config
                .to_toml()
                .map_err(|error| (400, error.to_string()))?;
            write_config_atomic(&config_path, &toml)?;
            audit(
                &state,
                AuditEvent::new("config.write", "ok").detail(format!("path={}", config_path.display())),
            );
            let signalled = signal_self_reload();
            Ok(json!({"written": true, "reload_signalled": signalled, "config_path": config_path.display().to_string()}))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/config/schema"),
        api_json(state.clone(), |_state, _req| async move {
            Ok(config_schema_json())
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/config/reloads"),
        api_json(state.clone(), |state, _req| async move {
            let report = state
                .last_reload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            Ok(report
                .map(|r| serde_json::to_value(r).unwrap_or(serde_json::Value::Null))
                .unwrap_or_else(|| {
                    json!({
                        "applied": [],
                        "restart_required": [],
                        "error": null,
                        "finished_at_unix_ms": 0,
                    })
                }))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/storage"),
        api_json(state.clone(), |state, _req| async move {
            let info = state
                .store
                .info()
                .map_err(|error| (500, error.to_string()))?;
            Ok(json!({
                "schema_version": info.schema_version,
                "bytes": info.bytes,
                "path_len": info.path_len,
            }))
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/srt"),
        api_json(state.clone(), |state, _req| async move {
            Ok(srt_status_json(&state))
        }),
    )
    .await;
    proxy::register(http, state.clone()).await;
    onvif::register(http, state.clone()).await;
    srt::register(http, state.clone()).await;
    ha::register(http, state.clone()).await;
    http.add_route(
        Method::Get,
        &state.admin_path("/recordings"),
        api_json(state.clone(), |state, req| async move {
            let mut items = state.recording.status();
            if let Some(path) = req.query.get("path") {
                items.retain(|item| &item.path == path);
            }
            if let Some(q) = req.query.get("q").filter(|q| !q.is_empty()) {
                let needle = q.to_lowercase();
                items.retain(|item| item.path.to_lowercase().contains(&needle));
            }
            match req.query.get("status").map(String::as_str) {
                Some("active") => items.retain(|item| item.active),
                Some("inactive") => items.retain(|item| !item.active),
                _ => {}
            }
            match req.query.get("sort").map(String::as_str) {
                Some("segments") => items.sort_by_key(|item| item.segments),
                Some("bytes") => items.sort_by_key(|item| item.bytes),
                _ => items.sort_by(|left, right| left.path.cmp(&right.path)),
            }
            if req.query.get("dir").is_some_and(|dir| dir == "-1") {
                items.reverse();
            }
            if let Some(raw_limit) = req.query.get("limit") {
                let limit = raw_limit.parse::<usize>().unwrap_or(50).clamp(1, 1000);
                let offset = req
                    .query
                    .get("offset")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                let total = items.len();
                let window: Vec<_> = items.into_iter().skip(offset).take(limit).collect();
                return Ok(json!({
                    "items": window,
                    "total": total,
                    "limit": limit,
                    "offset": offset,
                }));
            }
            Ok(serde_json::to_value(items).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/recordings/start"),
        api_write(state.clone(), |state, req| async move {
            let Some(path) = req.query.get("path").map(String::as_str) else {
                return Err((400, "missing path".to_string()));
            };
            match state.recording.start(path).await {
                Ok(()) => {
                    audit(&state, AuditEvent::new("record.start", "ok").path(path));
                    Ok(json!({"ok": true}))
                }
                Err(error) => {
                    audit(
                        &state,
                        AuditEvent::new("record.start", "failed")
                            .path(path)
                            .detail(&error),
                    );
                    Err((409, error))
                }
            }
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/recordings/stop"),
        api_write(state.clone(), |state, req| async move {
            let Some(path) = req.query.get("path").map(String::as_str) else {
                return Err((400, "missing path".to_string()));
            };
            match state.recording.stop(path).await {
                Ok(()) => {
                    audit(&state, AuditEvent::new("record.stop", "ok").path(path));
                    Ok(json!({"ok": true}))
                }
                Err(error) => {
                    audit(
                        &state,
                        AuditEvent::new("record.stop", "failed")
                            .path(path)
                            .detail(&error),
                    );
                    Err((409, error))
                }
            }
        }),
    )
    .await;
    http.add_route(
        Method::Get,
        &state.admin_path("/keys"),
        api_json(state.clone(), |state, _req| async move {
            Ok(serde_json::to_value(state.keys.list()).unwrap_or_default())
        }),
    )
    .await;
    http.add_route(
        Method::Post,
        &state.admin_path("/keys"),
        api_write(state.clone(), |state, req| async move {
            let spec: KeySpec = serde_json::from_slice(&req.body)
                .map_err(|error| (400, format!("invalid body: {error}")))?;
            match state.keys.issue(spec) {
                Ok(issued) => {
                    audit(
                        &state,
                        AuditEvent::new("key.issue", "ok")
                            .key_id(&issued.status.kid)
                            .detail(format!("paths={:?}", issued.status.paths)),
                    );
                    Ok(json!({"key": issued.status, "secret": issued.secret}))
                }
                Err(error) => {
                    audit(
                        &state,
                        AuditEvent::new("key.issue", "failed").detail(error.to_string()),
                    );
                    Err((500, error.to_string()))
                }
            }
        }),
    )
    .await;
    http.add_route(
        Method::Delete,
        &state.admin_path("/keys/{kid}"),
        api_write(state.clone(), |state, req| async move {
            let Some(kid) = req.path_params.first() else {
                return Err((400, "missing key id".to_string()));
            };
            match state.keys.revoke(kid) {
                Ok(()) => {
                    audit(&state, AuditEvent::new("key.revoke", "ok").key_id(kid));
                    Ok(json!({"ok": true}))
                }
                Err(error) => {
                    audit(
                        &state,
                        AuditEvent::new("key.revoke", "failed")
                            .key_id(kid)
                            .detail(error.to_string()),
                    );
                    Err((404, error.to_string()))
                }
            }
        }),
    )
    .await;

    // The console's catch-all assets route must be registered after every JSON
    // API route, so all /admin endpoints are mounted by this one owner.
    if let Some(admin) = &state.admin {
        for route in admin.routes() {
            http.add_route(route.method, &route.path, route.handler)
                .await;
        }
    }
}

mod state;
use state::{ApiState, CreatePath};

mod config_admin;
use config_admin::*;
