use super::*;

#[tokio::test]
async fn probe_peer_parses_real_http_response() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(String::new()));
    let captured_in_task = captured.clone();
    let server = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf).await;
            if let Ok(text) = std::str::from_utf8(&buf) {
                *captured_in_task
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = text.to_string();
            }
            let body = "{\"active\":true,\"mounts\":1,\"mount_list\":[\"/live/a\"],\"config_digest\":\"deadbeef\",\"epoch\":7,\"node_id\":\"node-9\",\"rtsp_port\":8554,\"sessions_active\":4,\"version\":1,\"members\":[\"http://10.0.0.5:13080\"]}";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    let status = probe_peer(
        &format!("http://{addr}"),
        Duration::from_secs(2),
        Some("secret-token"),
        None,
    )
    .await
    .expect("probe parses response");
    assert!(
        captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains("X-Rtflow-Heartbeat-Token: secret-token")
    );
    assert!(status.active);
    assert_eq!(status.mounts, vec!["/live/a".to_string()]);
    assert_eq!(status.digest.as_deref(), Some("deadbeef"));
    assert_eq!(status.epoch, 7);
    assert_eq!(status.node_id.as_deref(), Some("node-9"));
    assert_eq!(status.rtsp_port, 8554);
    assert_eq!(status.sessions_active, 4);
    assert_eq!(status.version, 1);
    assert_eq!(status.members, vec!["http://10.0.0.5:13080".to_string()]);
    server.abort();
    let gone = probe_peer(
        &format!("http://{addr}"),
        Duration::from_millis(300),
        None,
        None,
    )
    .await;
    assert!(gone.is_none());
}
#[test]
fn probe_vote_parses_granted_response() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf);
            let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"granted\":true,\"term\":7,\"voter\":\"node-9\"}";
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    let (voter, granted, voter_term) = probe_vote(
        &format!("http://{addr}"),
        7,
        "node-100",
        Some("secret-token"),
        Duration::from_secs(2),
    );
    assert!(granted);
    assert_eq!(voter, "node-9");
    assert_eq!(voter_term, 7);
    let _ = server.join();
}
