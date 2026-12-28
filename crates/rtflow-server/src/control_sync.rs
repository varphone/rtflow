//! Cluster control-plane sync: stream keys and API-created path
//! rules replicate across peers. Every round pulls full snapshots
//! from each alive peer's /ha/keys and /ha/paths endpoints
//! (token-protected like heartbeats) and merges by id/name with
//! revision last-write-wins. Key revocations propagate as
//! enabled=false with a bumped revision; path deletions propagate
//! via per-peer snapshot diffing. Config-sourced path rules stay
//! authoritative from each node's configuration file.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};

use rtflow::ha::ClusterTable;
use tokio_util::sync::CancellationToken;

use crate::keys::{KeyRecord, KeyStore};
use crate::paths::{PathRecord, PathStore};

const SYNC_INTERVAL: Duration = Duration::from_secs(10);
const NODE_TTL: Duration = Duration::from_secs(30);

pub(crate) fn spawn_control_sync(
    keys: Arc<KeyStore>,
    paths: Arc<PathStore>,
    cluster: Arc<ClusterTable>,
    token: Option<String>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        crate::install_crypto_provider();
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(%error, "control sync: http client unavailable; replication disabled");
                return;
            }
        };
        let mut previous_paths: HashMap<String, BTreeSet<String>> = HashMap::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(SYNC_INTERVAL) => {}
            }
            for node in cluster.alive(NODE_TTL) {
                if let Some(records) = pull_snapshot::<Vec<KeyRecord>>(
                    &client,
                    &node.base_url,
                    &node.node_id,
                    "keys",
                    token.as_deref(),
                )
                .await
                {
                    let changed = keys.apply_remote(records);
                    if changed > 0 {
                        tracing::info!(changed, node = %node.node_id, "control sync: merged remote keys");
                    }
                }
                if let Some(records) = pull_snapshot::<Vec<PathRecord>>(
                    &client,
                    &node.base_url,
                    &node.node_id,
                    "paths",
                    token.as_deref(),
                )
                .await
                {
                    let current: BTreeSet<String> =
                        records.iter().map(|record| record.name.clone()).collect();
                    let previous = previous_paths.entry(node.node_id.clone()).or_default();
                    let deleted: Vec<String> = previous.difference(&current).cloned().collect();
                    let changed = paths.apply_remote(records, &deleted);
                    *previous = current;
                    if changed > 0 {
                        tracing::info!(changed, node = %node.node_id, "control sync: merged remote paths");
                    }
                }
            }
        }
    });
}

async fn pull_snapshot<T>(
    client: &reqwest::Client,
    base_url: &str,
    node_id: &str,
    field: &str,
    token: Option<&str>,
) -> Option<T>
where
    T: serde::de::DeserializeOwned,
{
    let url = format!("{}/ha/{field}", base_url.trim_end_matches('/'));
    let mut request = client.get(&url);
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        request = request.header("X-Rtflow-Heartbeat-Token", token);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::debug!(%error, node = %node_id, field, "control sync pull failed");
            return None;
        }
    };
    if !response.status().is_success() {
        tracing::debug!(status = %response.status(), node = %node_id, field, "control sync pull refused");
        return None;
    }
    let value: serde_json::Value = match response.json().await {
        Ok(value) => value,
        Err(error) => {
            tracing::debug!(%error, node = %node_id, field, "control sync body parse failed");
            return None;
        }
    };
    match serde_json::from_value(value.get(field).cloned().unwrap_or_default()) {
        Ok(snapshot) => Some(snapshot),
        Err(error) => {
            tracing::debug!(%error, node = %node_id, field, "control sync snapshot decode failed");
            None
        }
    }
}
