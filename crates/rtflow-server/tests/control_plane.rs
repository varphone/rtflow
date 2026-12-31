// 测试进程启动时放宽**进程级**接入防护：默认策略按现场 DoS 场景配置（单 IP 8 路并发、
// 每 IP 每秒 10 次建连），而这里的用例在同一个进程里并行开多个连接（都来自 127.0.0.1），
// 会被判成攻击并收到 503「单 IP 并发连接已达上限」—— 表现为「单跑通过、整套失败」。
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
use rtflow_server::{Config, config::PathRule, server::ServerApp};
use serde_json::json;

fn config(dir: &std::path::Path) -> Config {
    let mut config = Config::default();
    config.server.name = "test".into();
    config.server.state_dir = dir.join("state");
    config.rtsp.enabled = false;
    config.rtmp.enabled = false;
    config.srt.enabled = false;
    config.webrtc.enabled = false;
    config.flv.enabled = false;
    config.recording.enabled = false;
    config.http.listen = "127.0.0.1:0".parse().unwrap();
    config.http.admin_password = "testpass".into();
    config.discovery.public = true;
    config.paths.insert("live/*".into(), PathRule::default());
    config
}

#[tokio::test]
async fn control_plane_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let handle = ServerApp::start(config(dir.path())).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();

    let health = client.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(health.status(), 200);

    // Control API: Basic, browser session and bearer token all authorize.
    let wrong = client
        .get(format!("{base}/admin/api/v1/paths"))
        .bearer_auth("nope")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let basic = client
        .get(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(basic.status(), 200);
    let login = client
        .post(format!("{base}/admin/api/v1/login"))
        .json(&json!({"username": "admin", "password": "testpass"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let cookie = login
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::to_owned)
        .expect("login sets a session cookie");

    let discovery = client
        .get(format!("{base}/api/v1/discovery"))
        .send()
        .await
        .unwrap();
    assert_eq!(discovery.status(), 200);

    // The session cookie from the console login also authorizes the v1 API.
    let session = client
        .get(format!("{base}/admin/api/v1/paths"))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), 200);

    let create = client
        .post(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .json(&json!({"name": "live/cam", "record": true, "read": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(create.status(), 200, "{}", create.text().await.unwrap());

    let paths = client
        .get(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert!(paths.to_string().contains("live/cam"));

    let detail = client
        .get(format!("{base}/admin/api/v1/paths/live/cam"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(detail.status(), 200);

    let stale = client
        .patch(format!("{base}/admin/api/v1/paths/live/cam"))
        .basic_auth("admin", Some("testpass"))
        .header("if-match", "999999")
        .json(&json!({"read": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), 412, "stale If-Match must be rejected");

    let update = client
        .patch(format!("{base}/admin/api/v1/paths/live/cam"))
        .basic_auth("admin", Some("testpass"))
        .json(&json!({"read": false}))
        .send()
        .await
        .unwrap();
    assert_eq!(update.status(), 200);
    let updated: serde_json::Value = update.json().await.unwrap();
    let version = updated["updated_at"].to_string();
    let fresh = client
        .patch(format!("{base}/admin/api/v1/paths/live/cam"))
        .basic_auth("admin", Some("testpass"))
        .header("if-match", version.trim_matches('"'))
        .json(&json!({"record": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(fresh.status(), 200, "matching If-Match must succeed");

    // A retried POST with the same Idempotency-Key creates one resource only.
    let first = client
        .post(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .header("idempotency-key", "create-live-idem")
        .json(&json!({"name": "live/idem"}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let second = client
        .post(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .header("idempotency-key", "create-live-idem")
        .json(&json!({"name": "live/idem"}))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 200);

    let key = client
        .post(format!("{base}/admin/api/v1/keys"))
        .basic_auth("admin", Some("testpass"))
        .json(&json!({"name": "obs", "roles": ["publish"], "paths": ["live/*"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(key.status(), 200);
    let key: serde_json::Value = key.json().await.unwrap();
    assert!(key["secret"].as_str().is_some());

    handle.shutdown().await;

    // API paths and keys survive a restart.
    let handle = ServerApp::start(config(dir.path())).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let paths = client
        .get(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(paths.contains("live/cam"), "{paths}");
    let paths = client
        .get(format!("{base}/admin/api/v1/paths/live/cam"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(paths.contains("\"read\":false"), "{paths}");
    assert!(
        paths.contains("\"record\":true"),
        "PATCH must preserve omitted fields: {paths}"
    );

    let keys = client
        .get(format!("{base}/admin/api/v1/keys"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(keys.contains("rk_"), "{keys}");
    handle.shutdown().await;
}

#[tokio::test]
async fn discovery_token_gates_public_paths() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.http.admin = false;
    config.discovery.public = false;
    config.discovery.token = Some("discovery-secret".into());
    let handle = ServerApp::start(config).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .get(format!("{base}/api/v1/discovery"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        client
            .get(format!("{base}/api/v1/discovery?token=discovery-secret"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn api_token_authorizes_control_plane() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.http.api_tokens = vec!["api-secret".into()];
    let handle = ServerApp::start(config).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .get(format!("{base}/admin/api/v1/paths"))
            .bearer_auth("api-secret")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(format!("{base}/admin/api/v1/paths"))
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    handle.shutdown().await;
}

#[tokio::test]
async fn config_schema_and_reload_report_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let handle = ServerApp::start(config(dir.path())).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();

    let schema = client
        .get(format!("{base}/admin/api/v1/config/schema"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(schema.status(), 200);
    let schema: serde_json::Value = schema.json().await.unwrap();
    let sections = schema["sections"].as_array().unwrap();
    let recording = sections
        .iter()
        .find(|s| s["name"] == "recording")
        .expect("recording section");
    let format_field = recording["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "format")
        .expect("format field");
    assert_eq!(format_field["default"], "native");

    let reloads: serde_json::Value = client
        .get(format!("{base}/admin/api/v1/config/reloads"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reloads["applied"], json!([]));
    assert!(reloads["error"].is_null());

    let mut updated = config(dir.path());
    updated.recording.segment_duration = std::time::Duration::from_secs(5);
    let report = handle.reload(updated).unwrap();
    assert!(report.applied.contains(&"recording"));

    let reloads: serde_json::Value = client
        .get(format!("{base}/admin/api/v1/config/reloads"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let applied = reloads["applied"].as_array().unwrap();
    assert!(applied.iter().any(|v| v == "recording"));
    assert!(
        reloads["finished_at_unix_ms"]
            .as_u64()
            .is_some_and(|n| n > 0)
    );
    assert!(reloads["error"].is_null());
    handle.shutdown().await;
}

#[tokio::test]
async fn version_is_public_and_admin_errors_use_one_field() {
    let dir = tempfile::tempdir().unwrap();
    let handle = ServerApp::start(config(dir.path())).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();

    let version = client
        .get(format!("{base}/api/v1/version"))
        .send()
        .await
        .unwrap();
    assert_eq!(version.status(), 200);
    let version: serde_json::Value = version.json().await.unwrap();
    assert_eq!(version["version"], env!("CARGO_PKG_VERSION"));

    let unauthorized = client
        .get(format!("{base}/admin/api/v1/paths"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);
    let body: serde_json::Value = unauthorized.json().await.unwrap();
    assert_eq!(body["error"], "unauthorized");
    assert!(body.get("message").is_none(), "{body}");

    // ONVIF is part of the standard server build (rtflow's default full set).
    let onvif = client
        .get(format!("{base}/admin/api/v1/onvif/status"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(onvif.status(), 200);
    let onvif: serde_json::Value = onvif.json().await.unwrap();
    assert_eq!(onvif["enabled"], true);

    handle.shutdown().await;
}

#[tokio::test]
async fn admin_base_path_relocates_console_and_control_api() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.http.admin_base_path = "/console".into();
    let handle = ServerApp::start(config).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();

    let old = client
        .get(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(old.status(), 404);

    let login = client
        .post(format!("{base}/console/api/v1/login"))
        .json(&json!({"username": "admin", "password": "testpass"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);

    let paths = client
        .get(format!("{base}/console/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(paths.status(), 200);

    let session = client
        .get(format!("{base}/console/api/v1/session"))
        .send()
        .await
        .unwrap();
    assert_eq!(session.status(), 200);
    let system = client
        .get(format!("{base}/console/api/v1/system"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(system.status(), 200);
    let system: serde_json::Value = system.json().await.unwrap();
    assert_eq!(system["base_path"], "/console");

    let index = client.get(format!("{base}/console/")).send().await.unwrap();
    assert_eq!(index.status(), 200);
    let html = index.text().await.unwrap();
    assert!(html.contains("/console/assets/app.js"), "{html}");

    // Public discovery endpoints stay at the root.
    let public = client
        .get(format!("{base}/api/v1/time"))
        .send()
        .await
        .unwrap();
    assert_eq!(public.status(), 200);
    handle.shutdown().await;
}

#[tokio::test]
async fn readonly_rejects_writes_with_stable_code() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.http.readonly = true;
    let handle = ServerApp::start(config).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();
    let write = client
        .post(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .json(&json!({"name": "live/readonly", "read": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(write.status(), 403);
    let body: serde_json::Value = write.json().await.unwrap();
    assert_eq!(body["code"], "readonly");
    assert_eq!(body["error"], "只读模式");
    let read = client
        .get(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), 200);
    handle.shutdown().await;
}
