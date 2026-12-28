//! Cluster relay sync: mounts advertised by peer heartbeats are
//! registered locally as on-demand RTSP proxy mounts, so playback
//! for a path published on another node works on this node without
//! clients knowing the topology. Pulls stay lazy (the proxy only
//! pulls upstream while subscribers exist); registration itself
//! performs one DESCRIBE per mount.
//!
//! Chaining: when the origin node is reachable, a relay prefers
//! pulling from a peer that already pulls the path (advertised in
//! its heartbeat pulling list with a depth) over pulling directly
//! from the origin, so origin egress does not scale with viewer
//! node count. Depth is capped, and a relay only registers while
//! a live origin exists somewhere in the cluster.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rtflow::ha::{ClusterTable, NodeInfo};
use rtflow::mount::upstream::{UpstreamConfig, UpstreamTransport};
use rtflow::mount::{MountOptions, MountRegistry};
use rtflow::server::ProxyService;
use tokio_util::sync::CancellationToken;

const SYNC_INTERVAL: Duration = Duration::from_secs(2);
const NODE_TTL: Duration = Duration::from_secs(30);
const RETRY_BACKOFF: Duration = Duration::from_secs(10);
const MAX_DEPTH: u8 = 3;

fn decode_pulling(entry: &str) -> Option<(&str, u8)> {
    let (path, depth) = entry.split_once('@')?;
    Some((path, depth.parse().unwrap_or(1)))
}

/// Pick the upstream peer for a relayed path: prefer the shallowest
/// existing puller (chaining) when a live origin exists, else the
/// least-loaded origin directly. Returns (node, our depth).
fn choose_upstream<'a>(alive: &'a [NodeInfo], path: &str) -> Option<(&'a NodeInfo, u8)> {
    let advertisers: Vec<&NodeInfo> = alive
        .iter()
        .filter(|node| node.status.rtsp_port != 0 && node.status.mounts.iter().any(|m| m == path))
        .collect();
    if advertisers.is_empty() {
        return None;
    }
    let has_origin = advertisers
        .iter()
        .any(|node| node.status.origins.iter().any(|origin| origin == path));
    if has_origin {
        let mut best: Option<(&NodeInfo, u8)> = None;
        for node in &advertisers {
            for entry in &node.status.pulling {
                if let Some((pulled_path, depth)) = decode_pulling(entry)
                    && pulled_path == path
                    && depth < MAX_DEPTH
                    && best.is_none_or(|(_, current)| depth < current)
                {
                    best = Some((node, depth));
                }
            }
        }
        if let Some((node, depth)) = best {
            return Some((node, depth.saturating_add(1)));
        }
    }
    advertisers
        .iter()
        .filter(|node| node.status.origins.iter().any(|origin| origin == path))
        .min_by_key(|node| node.status.sessions_active)
        .map(|node| (*node, 1))
}

pub(crate) fn spawn_cluster_relay(
    mounts: Arc<MountRegistry>,
    proxies: Arc<ProxyService>,
    cluster: Arc<ClusterTable>,
    pulling: Arc<Mutex<Vec<String>>>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let mut owned: HashMap<String, (String, u8)> = HashMap::new();
        let mut retry_after: HashMap<String, Instant> = HashMap::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(SYNC_INTERVAL) => {}
            }
            let alive = cluster.alive(NODE_TTL);
            // Cleanup: drop relay mounts whose owner vanished or
            // stopped advertising the path, and any whose path no
            // longer has a live origin anywhere (breaks pure relay
            // cycles after the origin dies).
            let stale: Vec<String> = owned
                .iter()
                .filter(|(path, (node_id, _))| {
                    let owner_alive = alive.iter().any(|info| {
                        info.node_id == *node_id && info.status.mounts.iter().any(|m| m == *path)
                    });
                    let origin_exists = alive
                        .iter()
                        .any(|info| info.status.origins.iter().any(|origin| origin == *path));
                    !owner_alive || !origin_exists
                })
                .map(|(path, _)| path.clone())
                .collect();
            for path in stale {
                owned.remove(&path);
                retry_after.remove(&path);
                mounts.unregister(&path);
                tracing::info!(path = %path, "cluster relay: removed mount whose owner left");
            }
            let mut candidates: Vec<String> = Vec::new();
            for node in &alive {
                for path in &node.status.mounts {
                    if !candidates.contains(path) {
                        candidates.push(path.clone());
                    }
                }
            }
            for path in &candidates {
                if owned.contains_key(path) {
                    continue;
                }
                if mounts.get_handle(path).is_some() {
                    continue;
                }
                if retry_after
                    .get(path)
                    .is_some_and(|when| *when > Instant::now())
                {
                    continue;
                }
                let Some((upstream_node, depth)) = choose_upstream(&alive, path) else {
                    continue;
                };
                let url = format!(
                    "rtsp://{}:{}{}",
                    upstream_node.host, upstream_node.status.rtsp_port, path
                );
                let Ok(parsed) = url.parse() else {
                    continue;
                };
                let upstream = UpstreamConfig::new(parsed, UpstreamTransport::TcpInterleaved);
                match proxies
                    .register(path.clone().into(), upstream, MountOptions::default())
                    .await
                {
                    Ok(_) => {
                        owned.insert(path.clone(), (upstream_node.node_id.clone(), depth));
                        tracing::info!(
                            path = %path,
                            node = %upstream_node.node_id,
                            depth,
                            "cluster relay: registered proxy mount"
                        );
                    }
                    Err(error) => {
                        let until = Instant::now()
                            .checked_add(RETRY_BACKOFF)
                            .unwrap_or_else(Instant::now);
                        retry_after.insert(path.clone(), until);
                        tracing::debug!(
                            %error,
                            path = %path,
                            node = %upstream_node.node_id,
                            "cluster relay: register failed, will retry"
                        );
                    }
                }
            }
            // Advertise what we pull (with depth) for peers to chain from.
            let mut list: Vec<String> = owned
                .iter()
                .map(|(path, (_, depth))| format!("{path}@{depth}"))
                .collect();
            list.sort();
            *pulling
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = list;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtflow::ha::PeerStatus;

    fn node(
        id: &str,
        sessions: i64,
        mounts: &[&str],
        origins: &[&str],
        pulling: &[&str],
    ) -> NodeInfo {
        NodeInfo {
            node_id: id.to_string(),
            base_url: "http://127.0.0.1:13080".to_string(),
            host: "127.0.0.1".to_string(),
            status: PeerStatus {
                active: true,
                mounts: mounts.iter().map(|m| m.to_string()).collect(),
                origins: origins.iter().map(|m| m.to_string()).collect(),
                pulling: pulling.iter().map(|m| m.to_string()).collect(),
                sessions_active: sessions,
                rtsp_port: 8554,
                ..Default::default()
            },
            last_seen: Instant::now(),
        }
    }

    #[test]
    fn chooses_origin_directly_when_no_puller() {
        let alive = vec![node("a", 5, &["/live/cam"], &["/live/cam"], &[])];
        let (chosen, depth) = choose_upstream(&alive, "/live/cam").unwrap();
        assert_eq!(chosen.node_id, "a");
        assert_eq!(depth, 1);
    }

    #[test]
    fn prefers_shallow_puller_over_origin() {
        let alive = vec![
            node("origin", 0, &["/live/cam"], &["/live/cam"], &[]),
            node("relay", 9, &["/live/cam"], &[], &["/live/cam@1"]),
        ];
        let (chosen, depth) = choose_upstream(&alive, "/live/cam").unwrap();
        assert_eq!(chosen.node_id, "relay");
        assert_eq!(depth, 2);
    }

    #[test]
    fn depth_cap_falls_back_to_origin() {
        let alive = vec![
            node("origin", 0, &["/live/cam"], &["/live/cam"], &[]),
            node("deep", 0, &["/live/cam"], &[], &["/live/cam@3"]),
        ];
        let (chosen, depth) = choose_upstream(&alive, "/live/cam").unwrap();
        assert_eq!(chosen.node_id, "origin");
        assert_eq!(depth, 1);
    }

    #[test]
    fn refuses_without_any_origin() {
        let alive = vec![node("relay", 0, &["/live/cam"], &[], &["/live/cam@1"])];
        assert!(choose_upstream(&alive, "/live/cam").is_none());
        assert!(choose_upstream(&alive, "/live/other").is_none());
    }
}
