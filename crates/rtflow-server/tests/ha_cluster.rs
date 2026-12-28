//! Three-node HA chaos drill (ignored by default; run via
//! cargo xtask test ha): live relay propagation, key sync,
//! primary-loss failover, and minority-lease demotion.
#[ctor::ctor]
fn relax_admission_guard_for_tests() {
    rtflow_testkit::relax_guard_for_tests();
}

use rtflow::client::{ClientOptions, RtspClient, UpstreamTransport};
use rtflow::media::Codec;
use rtflow_server::{Config, server::ServerApp};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn node_config(root: &Path, index: usize, role: &str, node_id: &str, peer_file: &Path) -> Config {
    let mut config = Config::default();
    config.server.name = format!("chaos-{index}");
    config.server.state_dir = root.join(format!("node{index}")).join("state");
    config.rtsp.enabled = true;
    config.rtsp.listen = "127.0.0.1:0".parse().unwrap();
    config.rtmp.enabled = false;
    config.srt.enabled = false;
    config.webrtc.enabled = false;
    config.flv.enabled = false;
    config.dash.enabled = false;
    config.hls.enabled = false;
    config.recording.enabled = false;
    config.http.listen = "127.0.0.1:0".parse().unwrap();
    config.http.admin = false;
    config.http.metrics = false;
    config.http.health = true;
    config.ha.enabled = true;
    config.ha.role = role.to_string();
    config.ha.node_id = Some(node_id.to_string());
    config.ha.peer_file = Some(peer_file.to_path_buf());
    config.ha.heartbeat_interval = Some(Duration::from_millis(200));
    config.ha.failover_timeout = Some(Duration::from_millis(900));
    config
}

async fn heartbeat(client: &reqwest::Client, addr: SocketAddr) -> Option<serde_json::Value> {
    let response = client
        .get(format!("http://{addr}/ha/heartbeat"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json().await.ok()
}

async fn poll_active(
    client: &reqwest::Client,
    addr: SocketAddr,
    want: bool,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let active = heartbeat(client, addr)
            .await
            .and_then(|value| value.get("active").and_then(|a| a.as_bool()))
            .unwrap_or(false);
        if active == want {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn poll_exactly_one_active(
    client: &reqwest::Client,
    addrs: &[SocketAddr],
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let mut actives = 0usize;
        for addr in addrs {
            let active = heartbeat(client, *addr)
                .await
                .and_then(|value| value.get("active").and_then(|a| a.as_bool()))
                .unwrap_or(false);
            if active {
                actives = actives.saturating_add(1);
            }
        }
        if actives == 1 {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn poll_mount(
    client: &reqwest::Client,
    addr: SocketAddr,
    path: &str,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let found = heartbeat(client, addr).await.is_some_and(|value| {
            value
                .get("mount_list")
                .and_then(|list| list.as_array())
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(path)))
        });
        if found {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn start_node(
    root: &Path,
    index: usize,
    role: &str,
    node_id: &str,
    peer_file: &Path,
) -> rtflow_server::server::ServerHandle {
    let config = node_config(root, index, role, node_id, peer_file);
    let handle = ServerApp::start(config).await.unwrap();
    let mut text = std::fs::read_to_string(peer_file).unwrap();
    text.push_str(&format!("http://{}\n", handle.http_addr));
    std::fs::write(peer_file, text).unwrap();
    handle
}

#[tokio::test]
#[ignore = "chaos drill: run via cargo xtask test ha"]
async fn three_node_cluster_failover_and_minority_lease() {
    let root = tempfile::tempdir().unwrap();
    let peer_file: PathBuf = root.path().join("peers.txt");
    std::fs::write(&peer_file, "").unwrap();
    rtflow_server::install_crypto_provider();
    let client = reqwest::Client::new();

    let mut handles: Vec<Option<rtflow_server::server::ServerHandle>> = Vec::new();
    for (index, (role, node_id)) in [
        ("primary", "chaos-1"),
        ("standby", "chaos-2"),
        ("standby", "chaos-3"),
    ]
    .iter()
    .enumerate()
    {
        let handle = start_node(root.path(), index, role, node_id, &peer_file).await;
        handles.push(Some(handle));
    }
    let http_addrs: Vec<SocketAddr> = handles
        .iter()
        .map(|h| h.as_ref().unwrap().http_addr)
        .collect();

    assert!(
        poll_active(&client, http_addrs[0], true, Duration::from_secs(20)).await,
        "primary never became active"
    );
    assert!(poll_active(&client, http_addrs[1], false, Duration::from_secs(10)).await);
    assert!(poll_active(&client, http_addrs[2], false, Duration::from_secs(10)).await);

    let rtsp_addr = handles[0].as_ref().unwrap().rtsp_addr.unwrap();
    let url = format!("rtsp://{rtsp_addr}/live/chaos");
    let media = rtflow_testkit::description("chaos", &[Codec::H264]);
    let mut publisher = RtspClient::publish(
        &url,
        media,
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .build()
            .unwrap(),
    )
    .await
    .expect("publish to primary");
    let _ = publisher
        .push(rtflow_testkit::unit(0, Codec::H264, 0))
        .await;
    assert!(
        poll_mount(
            &client,
            http_addrs[2],
            "/live/chaos",
            Duration::from_secs(20)
        )
        .await,
        "third node never relayed the mount"
    );

    let issued = handles[0]
        .as_ref()
        .unwrap()
        .issue_key(rtflow_server::keys::KeySpec {
            name: "chaos-cam".to_string(),
            roles: vec!["publish".to_string(), "read".to_string()],
            paths: Vec::new(),
            protocols: Vec::new(),
            ttl: Duration::from_secs(3600),
            max_connections: 0,
        })
        .expect("issue key");
    let kid = issued.status.kid.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
    let mut synced = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(resp) = client
            .get(format!("http://{}/ha/keys", http_addrs[2]))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(value) = resp.json::<serde_json::Value>().await
            && value
                .get("keys")
                .and_then(|keys| keys.as_array())
                .is_some_and(|keys| {
                    keys.iter()
                        .any(|k| k.get("kid").and_then(|v| v.as_str()) == Some(kid.as_str()))
                })
        {
            synced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(synced, "key never synced to third node");

    handles[0].take().unwrap().shutdown().await;
    let _ = publisher.teardown().await;
    let survivor_addrs = [http_addrs[1], http_addrs[2]];
    assert!(
        poll_exactly_one_active(&client, &survivor_addrs, Duration::from_secs(25)).await,
        "no single survivor promoted after primary loss"
    );

    let active_idx = if heartbeat(&client, http_addrs[1])
        .await
        .and_then(|v| v.get("active").and_then(|a| a.as_bool()))
        .unwrap_or(false)
    {
        1
    } else {
        2
    };
    let idle_idx = if active_idx == 1 { 2 } else { 1 };
    handles[idle_idx].take().unwrap().shutdown().await;
    assert!(
        poll_active(
            &client,
            http_addrs[active_idx],
            false,
            Duration::from_secs(20)
        )
        .await,
        "isolated node never lease-demoted"
    );

    if let Some(handle) = handles[active_idx].take() {
        handle.shutdown().await;
    }
}
