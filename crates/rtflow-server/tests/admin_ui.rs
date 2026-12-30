//! Admin SPA (Vite + React + TypeScript) assets are embedded and served
//! with module-friendly MIME types.
// 测试进程启动时放宽**进程级**接入防护：默认策略按现场 DoS 场景配置（单 IP 8 路并发、
// 每 IP 每秒 10 次建连），而这里的用例在同一个进程里并行开多个连接（都来自 127.0.0.1），
// 会被判成攻击并收到 503「单 IP 并发连接已达上限」—— 表现为「单跑通过、整套失败」。
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
use rtflow_server::{Config, server::ServerApp};

#[tokio::test]
async fn admin_spa_assets_are_served() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.server.name = "admin-ui".into();
    config.server.state_dir = dir.path().join("state");
    config.rtsp.enabled = false;
    config.rtmp.enabled = false;
    config.srt.enabled = false;
    config.webrtc.enabled = false;
    config.flv.enabled = false;
    config.http.listen = "127.0.0.1:0".parse().unwrap();
    config.http.admin_password = "pass".into();
    let handle = ServerApp::start(config).await.unwrap();
    let base = format!("http://{}", handle.http_addr);
    let client = reqwest::Client::new();

    let index = client.get(format!("{base}/admin")).send().await.unwrap();
    assert_eq!(index.status(), 200);
    let html = index.text().await.unwrap();
    assert!(html.contains("type=\"module\""), "{html}");
    assert!(html.contains("/admin/assets/app.js"), "{html}");
    assert!(html.contains("/admin/assets/app.css"), "{html}");
    assert!(!html.contains("__BASE__"), "{html}");

    let page = client
        .get(format!("{base}/admin/assets/app.js"))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(
        page.headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/javascript; charset=utf-8")
    );
    let bundle = page.text().await.unwrap();
    assert!(bundle.len() > 100_000, "bundle too small: {}", bundle.len());
    assert!(bundle.contains("/api/v1"), "bundle missing v1 API client");

    let css = client
        .get(format!("{base}/admin/assets/app.css"))
        .send()
        .await
        .unwrap();
    assert_eq!(css.status(), 200);
    assert_eq!(
        css.headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/css; charset=utf-8")
    );

    assert_eq!(
        client
            .get(format!("{base}/admin/assets/does-not-exist.js"))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    handle.shutdown().await;
}
