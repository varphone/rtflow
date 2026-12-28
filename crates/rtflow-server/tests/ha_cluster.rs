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
use std::process::{Child, Command, Stdio};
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

async fn start_with_config(
    config: Config,
    peer_file: &Path,
) -> rtflow_server::server::ServerHandle {
    let handle = ServerApp::start(config).await.unwrap();
    let mut text = std::fs::read_to_string(peer_file).unwrap();
    text.push_str(&format!("http://{}\n", handle.http_addr));
    std::fs::write(peer_file, text).unwrap();
    handle
}

async fn proxy_config_mounts(client: &reqwest::Client, addr: SocketAddr) -> Option<Vec<String>> {
    let response = client
        .get(format!("http://{addr}/admin/api/v1/proxies/config"))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: serde_json::Value = response.json().await.ok()?;
    let mounts = value.get("mounts")?.as_array()?;
    Some(
        mounts
            .iter()
            .filter_map(|mount| {
                mount
                    .get("path")
                    .and_then(|path| path.as_str())
                    .map(str::to_string)
            })
            .collect(),
    )
}

#[tokio::test]
#[ignore = "chaos drill: run via cargo xtask test ha"]
async fn three_node_cluster_failover_and_minority_lease() {
    let root = tempfile::tempdir().unwrap();
    let peer_file: PathBuf = root.path().join("peers.txt");
    std::fs::write(&peer_file, "").unwrap();
    rtflow_server::install_crypto_provider();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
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

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn faketime_lib() -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = std::env::var("RTFLOW_FAKETIME_LIB") {
        candidates.push(explicit);
    }
    for path in [
        "/usr/lib/x86_64-linux-gnu/libfaketime.so.1",
        "/usr/lib/libfaketime.so.1",
        "/usr/lib/faketime/libfaketime.so.1",
    ] {
        candidates.push(path.to_string());
    }
    candidates.into_iter().find(|path| Path::new(path).exists())
}

fn signal(pid: u32, sig: &str) {
    let _ = Command::new("kill").args([sig, &pid.to_string()]).status();
}

struct ExtNode {
    child: Child,
    http: SocketAddr,
}

fn spawn_ext_node(
    dir: &Path,
    index: usize,
    role: &str,
    node_id: &str,
    peer_file: &Path,
    skewed: bool,
) -> ExtNode {
    let http_port = free_port();
    let rtsp_port = free_port();
    let state_dir = dir.join(format!("ext{index}")).join("state");
    let cfg_path = dir.join(format!("ext{index}.toml"));
    let text = format!(
        "[server]\nname = \"chaos-ext-{index}\"\nstate_dir = \"{}\"\n\n[rtsp]\nenabled = true\nlisten = \"127.0.0.1:{rtsp_port}\"\ndynamic_publishers = true\n\n[rtmp]\nenabled = false\n\n[srt]\nenabled = false\n\n[webrtc]\nenabled = false\n\n[flv]\nenabled = false\n\n[hls]\nenabled = false\n\n[dash]\nenabled = false\n\n[recording]\nenabled = false\n\n[http]\nlisten = \"127.0.0.1:{http_port}\"\nadmin = false\nmetrics = false\nhealth = true\n\n[auth]\nmode = \"none\"\n\n[ha]\nenabled = true\nrole = \"{role}\"\nnode_id = \"{node_id}\"\npeer_file = \"{}\"\nheartbeat_interval = \"200ms\"\nfailover_timeout = \"900ms\"\n",
        state_dir.display(),
        peer_file.display()
    );
    std::fs::write(&cfg_path, text).unwrap();
    let log_path = dir.join(format!("ext{index}.log"));
    let log = std::fs::File::create(&log_path).unwrap();
    let log_err = log.try_clone().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rtflow-server"));
    cmd.arg("--config")
        .arg(&cfg_path)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err);
    if skewed {
        let lib = faketime_lib().expect("faketime lib");
        cmd.env("LD_PRELOAD", lib).env("FAKETIME", "+120s");
    }
    let child = cmd.spawn().unwrap();
    ExtNode {
        child,
        http: format!("127.0.0.1:{http_port}").parse().unwrap(),
    }
}

#[tokio::test]
#[ignore = "external-process chaos: run via cargo xtask test ha"]
async fn external_partition_blocks_minority_then_heals() {
    let root = tempfile::tempdir().unwrap();
    let peer_file: PathBuf = root.path().join("peers.txt");
    std::fs::write(&peer_file, "").unwrap();
    let skewed = faketime_lib().is_some();
    if !skewed {
        eprintln!("libfaketime not found: clock-skew winner assertion skipped");
    }
    let mut nodes: Vec<ExtNode> = Vec::new();
    for (index, (role, node_id)) in [
        ("primary", "chaos-ext-1"),
        ("standby", "chaos-ext-2"),
        ("standby", "chaos-ext-3"),
    ]
    .iter()
    .enumerate()
    {
        let node = spawn_ext_node(
            root.path(),
            index,
            role,
            node_id,
            &peer_file,
            skewed && index == 2,
        );
        let mut text = std::fs::read_to_string(&peer_file).unwrap();
        text.push_str(&format!("http://{}\n", node.http));
        std::fs::write(&peer_file, text).unwrap();
        nodes.push(node);
    }
    rtflow_server::install_crypto_provider();
    let client = reqwest::Client::new();
    let addrs: Vec<SocketAddr> = nodes.iter().map(|n| n.http).collect();

    assert!(
        poll_active(&client, addrs[0], true, Duration::from_secs(20)).await,
        "external primary never became active"
    );

    // Freeze node3 (SIGSTOP) and kill the primary: node2 alone is a
    // minority, so quorum must block its promotion.
    signal(nodes[2].child.id(), "-STOP");
    signal(nodes[0].child.id(), "-KILL");
    let _ = nodes[0].child.wait();
    let mut promoted_while_minority = false;
    for _ in 0..24 {
        if heartbeat(&client, addrs[1])
            .await
            .and_then(|value| value.get("active").and_then(|a| a.as_bool()))
            .unwrap_or(false)
        {
            promoted_while_minority = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        !promoted_while_minority,
        "minority node2 promoted while partitioned"
    );

    // Heal the partition: majority reachable again, exactly one wins.
    signal(nodes[2].child.id(), "-CONT");
    assert!(
        poll_exactly_one_active(&client, &addrs[1..], Duration::from_secs(25)).await,
        "no single survivor promoted after heal"
    );
    if skewed {
        // Node3 clock is +120s ahead: its advertised epoch must lead
        // node2's by roughly the skew. (Who promotes after heal is a
        // first-confirmer race; epoch ordering only decides
        // simultaneous actives, so we assert the ordering input,
        // not the winner.)
        let node2_hb = heartbeat(&client, addrs[1]).await.expect("node2 heartbeat");
        let node3_hb = heartbeat(&client, addrs[2]).await.expect("node3 heartbeat");
        let e2 = node2_hb.get("epoch").and_then(|v| v.as_u64()).unwrap_or(0);
        let e3 = node3_hb.get("epoch").and_then(|v| v.as_u64()).unwrap_or(0);
        assert!(
            e3 >= e2.saturating_add(60),
            "skewed node3 epoch {e3} should lead node2 {e2} by about 120s"
        );
    }

    for node in &mut nodes {
        signal(node.child.id(), "-KILL");
    }
    for node in &mut nodes {
        let _ = node.child.wait();
    }
}

#[tokio::test]
#[ignore = "chaos drill: run via cargo xtask test ha"]
async fn proxy_mount_syncs_encrypted_between_nodes() {
    let root = tempfile::tempdir().unwrap();
    let peer_file: PathBuf = root.path().join("peers.txt");
    std::fs::write(&peer_file, "").unwrap();
    rtflow_server::install_crypto_provider();
    let client = reqwest::Client::new();

    let mut config_a = node_config(root.path(), 0, "primary", "chaos-p1", &peer_file);
    config_a.ha.heartbeat_token = Some("chaos-proxy-token".to_string());
    config_a.http.admin = true;
    config_a.http.admin_password = "testpass".to_string();
    config_a
        .proxy
        .mounts
        .push(rtflow_server::config::ProxyMount {
            path: "/pull/chaos-cam".to_string(),
            enabled: false,
            upstreams: vec![rtflow_server::config::ProxyUpstream {
                url: "rtsp://127.0.0.1:9/unused".to_string(),
                password: Some("s3cret".to_string()),
                ..rtflow_server::config::ProxyUpstream::default()
            }],
            ..rtflow_server::config::ProxyMount::default()
        });
    let handle_a = start_with_config(config_a, &peer_file).await;

    let mut config_b = node_config(root.path(), 1, "standby", "chaos-p2", &peer_file);
    config_b.ha.heartbeat_token = Some("chaos-proxy-token".to_string());
    config_b.http.admin = true;
    config_b.http.admin_password = "testpass".to_string();
    let handle_b = start_with_config(config_b, &peer_file).await;

    // The wire form must be sealed: no plaintext password or path.
    let sealed = client
        .get(format!(
            "http://{}/ha/proxies?key=CQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            handle_a.http_addr
        ))
        .header("X-Rtflow-Heartbeat-Token", "chaos-proxy-token")
        .send()
        .await
        .expect("proxies pull");
    assert!(sealed.status().is_success());
    let sealed_text = sealed.text().await.unwrap();
    assert!(
        sealed_text.contains("ciphertext"),
        "unexpected shape: {sealed_text}"
    );
    assert!(
        !sealed_text.contains("s3cret"),
        "plaintext leaked: {sealed_text}"
    );
    assert!(
        !sealed_text.contains("chaos-cam"),
        "plaintext leaked: {sealed_text}"
    );
    // Without the token the endpoint refuses entirely.
    let refused = client
        .get(format!(
            "http://{}/ha/proxies?key=CQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            handle_a.http_addr
        ))
        .send()
        .await
        .expect("proxies pull without token");
    assert_eq!(refused.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Node B picks the mount up through encrypted control sync.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut synced = false;
    while tokio::time::Instant::now() < deadline {
        if proxy_config_mounts(&client, handle_b.http_addr)
            .await
            .is_some_and(|paths| paths.iter().any(|path| path == "/pull/chaos-cam"))
        {
            synced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(synced, "proxy mount never synced to second node");

    // Enable the mount on A against a live publisher: B must sync
    // the new revision (its proxy_config gains the new upstream,
    // which the relay path cannot write) and register it at
    // runtime until it streams.
    let rtsp_addr = handle_a.rtsp_addr.unwrap();
    let live_url = format!("rtsp://{rtsp_addr}/live/chaos-cam");
    let media = rtflow_testkit::description("chaos-cam", &[Codec::H264]);
    let mut publisher = RtspClient::publish(
        &live_url,
        media,
        ClientOptions::builder()
            .transport(UpstreamTransport::TcpInterleaved)
            .build()
            .unwrap(),
    )
    .await
    .expect("publish chaos-cam to A");
    let _ = publisher
        .push(rtflow_testkit::unit(0, Codec::H264, 0))
        .await;
    let upserted = client
        .patch(format!(
            "http://{}/admin/api/v1/proxies",
            handle_a.http_addr
        ))
        .basic_auth("admin", Some("testpass"))
        .json(&serde_json::json!({
            "path": "/pull/chaos-cam",
            "enabled": true,
            "mode": "always",
            "upstreams": [{"url": live_url, "transport": "tcp"}],
        }))
        .send()
        .await
        .expect("upsert proxy on A");
    assert!(
        upserted.status().is_success(),
        "upsert status: {}",
        upserted.text().await.unwrap()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut upstream_synced = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(response) = client
            .get(format!(
                "http://{}/admin/api/v1/proxies/config",
                handle_b.http_addr
            ))
            .basic_auth("admin", Some("testpass"))
            .send()
            .await
            && let Ok(text) = response.text().await
            && text.contains("/live/chaos-cam")
        {
            upstream_synced = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(upstream_synced, "enabled proxy revision never synced to B");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut streaming = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(response) = client
            .get(format!(
                "http://{}/admin/api/v1/proxies",
                handle_b.http_addr
            ))
            .basic_auth("admin", Some("testpass"))
            .send()
            .await
            && let Ok(body) = response.json::<serde_json::Value>().await
            && let Some(entry) = body["proxies"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["path"] == "/pull/chaos-cam"))
            && entry["state"] == "streaming"
        {
            streaming = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(streaming, "synced proxy mount never streamed on B");
    let _ = publisher.teardown().await;

    // Deleting on A propagates a tombstone to B.
    let deleted = client
        .delete(format!(
            "http://{}/admin/api/v1/proxies?path=%2Fpull%2Fchaos-cam",
            handle_a.http_addr
        ))
        .basic_auth("admin", Some("testpass"))
        .send()
        .await
        .expect("delete proxy on A");
    assert!(
        deleted.status().is_success(),
        "delete status: {}",
        deleted.status()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    let mut gone = false;
    while tokio::time::Instant::now() < deadline {
        if proxy_config_mounts(&client, handle_b.http_addr)
            .await
            .is_some_and(|paths| !paths.iter().any(|path| path == "/pull/chaos-cam"))
        {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(gone, "proxy tombstone never reached second node");

    handle_b.shutdown().await;
    handle_a.shutdown().await;
}
