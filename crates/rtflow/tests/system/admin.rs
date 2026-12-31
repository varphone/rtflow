//! Admin console API integration.
#![cfg(feature = "admin")]

use rtflow::{
    MountRegistry,
    admin::{Admin, AdminConfig},
    http::{HttpConfig, HttpServer},
};
use std::sync::Arc;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

async fn request(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: &str,
    headers: &[(&str, &str)],
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (key, value) in headers {
        head.push_str(&format!("{key}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let header_end = text.find("\r\n\r\n").unwrap_or(0);
    let headers = text[..header_end].to_owned();
    let body = text[header_end + 4..].to_owned();
    (status, headers, body)
}

#[tokio::test]
async fn admin_requires_login_and_accepts_csrf_protected_actions() {
    let registry = Arc::new(MountRegistry::new(4));
    let config = AdminConfig::new("admin", "secret")
        .unwrap()
        .with_api_tokens(vec!["api-token".into()]);
    let admin = Admin::new(config, registry).unwrap();
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    admin.register(&http).await;
    let addr = http.local_addr();
    tokio::spawn(async move { http.run().await });

    let (status, _, body) = request(addr, "GET", "/admin/api/v1/session", "", &[]).await;
    assert_eq!(status, 200);
    assert!(body.contains("\"authenticated\":false"), "{body}");

    let (status, _, body) = request(addr, "GET", "/admin/api/v1/streams", "", &[]).await;
    assert_eq!(status, 401, "{body}");
    let payload: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(payload["error"], "请先登录");
    assert_eq!(payload["code"], "unauthorized");
    assert!(payload.get("message").is_none(), "{body}");

    // Basic auth and static bearer tokens authorize the console API too.
    let (status, _, body) = request(
        addr,
        "GET",
        "/admin/api/v1/streams",
        "",
        &[("Authorization", "Basic YWRtaW46c2VjcmV0")],
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        addr,
        "GET",
        "/admin/api/v1/streams",
        "",
        &[("Authorization", "Bearer api-token")],
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = request(
        addr,
        "GET",
        "/admin/api/v1/streams",
        "",
        &[("Authorization", "Bearer wrong-token")],
    )
    .await;
    assert_eq!(status, 401);

    let (status, headers, body) = request(
        addr,
        "POST",
        "/admin/api/v1/login",
        r#"{"username":"admin","password":"secret"}"#,
        &[("Content-Type", "application/json")],
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        headers.to_ascii_lowercase().contains("set-cookie:"),
        "{headers}"
    );
    let cookie = headers
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("set-cookie:"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, value)| value.trim().split(';').next().unwrap_or("").to_owned())
        .expect("session cookie");
    let csrf: String = serde_json::from_str::<serde_json::Value>(&body)
        .unwrap()
        .get("csrf")
        .and_then(|value| value.as_str())
        .unwrap()
        .to_owned();

    let (status, _, body) = request(
        addr,
        "GET",
        "/admin/api/v1/streams",
        "",
        &[("Cookie", &cookie)],
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"items\""), "{body}");

    // CSRF: a write with a wrong token is forbidden; with the
    // session token it passes CSRF and reaches the handler (here
    // the control plane is absent, so 404 control plane absent).
    let (status, _, body) = request(
        addr,
        "POST",
        "/admin/api/v1/testing/stop",
        r#"{"id":"1"}"#,
        &[
            ("Cookie", &cookie),
            ("Content-Type", "application/json"),
            ("X-CSRF-Token", "wrong"),
        ],
    )
    .await;
    assert_eq!(status, 403);
    let payload: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(payload["code"], "csrf");

    // Explicit (Basic/Bearer) credentials are not ambient browser
    // credentials, so a write does not need a CSRF token; it reaches the
    // handler and returns 404 because no control plane is installed.
    let (status, _, body) = request(
        addr,
        "POST",
        "/admin/api/v1/testing/stop",
        r#"{"id":"1"}"#,
        &[
            ("Authorization", "Basic YWRtaW46c2VjcmV0"),
            ("Content-Type", "application/json"),
        ],
    )
    .await;
    assert_eq!(status, 404, "{body}");
    let payload: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(payload["code"], "control_disabled");
    let (status, _, _) = request(
        addr,
        "POST",
        "/admin/api/v1/testing/stop",
        r#"{"id":"1"}"#,
        &[
            ("Cookie", &cookie),
            ("Content-Type", "application/json"),
            ("X-CSRF-Token", &csrf),
        ],
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn system_reports_control_plane_features() {
    struct FeaturePlane;
    impl rtflow::admin::ControlPlane for FeaturePlane {
        fn features(&self) -> Vec<&'static str> {
            vec!["admin", "hls", "custom-capability"]
        }
    }
    let registry = Arc::new(MountRegistry::new(4));
    let config = AdminConfig::new("admin", "secret")
        .unwrap()
        .with_control(Arc::new(FeaturePlane));
    let admin = Admin::new(config, registry).unwrap();
    let mut http = HttpServer::bind(HttpConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    admin.register(&http).await;
    let addr = http.local_addr();
    tokio::spawn(async move { http.run().await });

    let (status, headers, body) = request(
        addr,
        "POST",
        "/admin/api/v1/login",
        r#"{"username":"admin","password":"secret"}"#,
        &[("Content-Type", "application/json")],
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let cookie = headers
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("set-cookie:"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, value)| value.trim().split(';').next().unwrap_or("").to_owned())
        .expect("session cookie");

    for path in ["/admin/api/v1/system", "/admin/api/v1/session"] {
        let (status, _, body) = request(addr, "GET", path, "", &[("Cookie", &cookie)]).await;
        assert_eq!(status, 200, "{path}: {body}");
        let payload: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            payload["features"],
            serde_json::json!(["admin", "hls", "custom-capability"]),
            "{path}: {body}"
        );
    }
}
