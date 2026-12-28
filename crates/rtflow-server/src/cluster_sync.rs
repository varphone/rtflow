//! Cluster backhaul sync: mounts advertised by peer heartbeats are
//! registered locally as on-demand RTSP proxy mounts, so playback
//! for a path published on another node works on this node without
//! clients knowing the topology. Pulls stay lazy (the proxy only
//! pulls upstream while subscribers exist); registration itself
//! performs one DESCRIBE per mount.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rtflow::ha::ClusterTable;
use rtflow::mount::upstream::{UpstreamConfig, UpstreamTransport};
use rtflow::mount::{MountOptions, MountRegistry};
use rtflow::server::ProxyService;
use tokio_util::sync::CancellationToken;

const SYNC_INTERVAL: Duration = Duration::from_secs(2);
const NODE_TTL: Duration = Duration::from_secs(30);
const RETRY_BACKOFF: Duration = Duration::from_secs(10);

pub(crate) fn spawn_cluster_sync(
    mounts: Arc<MountRegistry>,
    proxies: Arc<ProxyService>,
    cluster: Arc<ClusterTable>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        let mut owned: HashMap<String, String> = HashMap::new();
        let mut retry_after: HashMap<String, Instant> = HashMap::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(SYNC_INTERVAL) => {}
            }
            let alive = cluster.alive(NODE_TTL);
            // Cleanup: drop backhaul mounts whose owner vanished or
            // stopped advertising the path.
            let stale: Vec<String> = owned
                .iter()
                .filter(|(path, node_id)| {
                    !alive.iter().any(|info| {
                        &info.node_id == *node_id && info.status.mounts.iter().any(|m| m == *path)
                    })
                })
                .map(|(path, _)| path.clone())
                .collect();
            for path in stale {
                owned.remove(&path);
                retry_after.remove(&path);
                mounts.unregister(&path);
                tracing::info!(path = %path, "cluster backhaul: removed mount whose owner left");
            }
            for node in &alive {
                if node.status.rtsp_port == 0 {
                    continue;
                }
                for path in &node.status.mounts {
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
                    let url = format!("rtsp://{}:{}{}", node.host, node.status.rtsp_port, path);
                    let Ok(parsed) = url.parse() else {
                        continue;
                    };
                    let upstream = UpstreamConfig::new(parsed, UpstreamTransport::TcpInterleaved);
                    match proxies
                        .register(path.clone().into(), upstream, MountOptions::default())
                        .await
                    {
                        Ok(_) => {
                            owned.insert(path.clone(), node.node_id.clone());
                            tracing::info!(
                                path = %path,
                                node = %node.node_id,
                                "cluster backhaul: registered proxy mount"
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
                                node = %node.node_id,
                                "cluster backhaul: register failed, will retry"
                            );
                        }
                    }
                }
            }
        }
    });
}
