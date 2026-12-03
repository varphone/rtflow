//! HTTPS listener: a generated self-signed certificate must serve the API.
// 测试进程启动时放宽**进程级**接入防护：默认策略按现场 DoS 场景配置（单 IP 8 路并发、
// 每 IP 每秒 10 次建连），而这里的用例在同一个进程里并行开多个连接（都来自 127.0.0.1），
// 会被判成攻击并收到 503「单 IP 并发连接已达上限」—— 表现为「单跑通过、整套失败」。
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}
use rtflow_server::{Config, server::ServerApp};
use std::{fs, path::Path};

fn write_certificate(directory: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
    let certificate = directory.join("cert.pem");
    let key = directory.join("key.pem");
    fs::write(&certificate, certified.cert.pem()).unwrap();
    fs::write(&key, certified.signing_key.serialize_pem()).unwrap();
    (certificate, key)
}

#[tokio::test]
async fn https_listener_serves_health_and_api() {
    let dir = tempfile::tempdir().unwrap();
    let (certificate, key) = write_certificate(dir.path());
    let mut config = Config::default();
    config.server.state_dir = dir.path().join("state");
    config.rtsp.enabled = false;
    config.rtmp.enabled = false;
    config.srt.enabled = false;
    config.webrtc.enabled = false;
    config.flv.enabled = false;
    config.recording.enabled = false;
    config.http.listen = "127.0.0.1:0".parse().unwrap();
    config.http.admin_password = "https-pass".into();
    config.http.tls = Some(rtflow_server::config::TlsFiles {
        certificate,
        private_key: key,
    });
    let handle = ServerApp::start(config).await.unwrap();
    let base = format!("https://{}", handle.http_addr);
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()
        .unwrap();
    let health = client.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    let paths = client
        .get(format!("{base}/admin/api/v1/paths"))
        .basic_auth("admin", Some("https-pass"))
        .send()
        .await
        .unwrap();
    assert_eq!(paths.status(), 200);
    handle.shutdown().await;
}
