//! Stream-key replication across cluster peers: every round pulls
//! a full snapshot from each alive peer's /ha/keys endpoint
//! (token-protected like heartbeats) and merges by kid with
//! revision last-write-wins. Revocations propagate as
//! enabled=false with a bumped revision; keys are never hard
//! deleted, so merge-only replication is sufficient.

use std::{sync::Arc, time::Duration};

use rtflow::ha::ClusterTable;
use tokio_util::sync::CancellationToken;

use crate::keys::{KeyRecord, KeyStore};

const SYNC_INTERVAL: Duration = Duration::from_secs(10);
const NODE_TTL: Duration = Duration::from_secs(30);

pub(crate) fn spawn_key_sync(
    keys: Arc<KeyStore>,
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
                tracing::warn!(%error, "key sync: http client unavailable; replication disabled");
                return;
            }
        };
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(SYNC_INTERVAL) => {}
            }
            for node in cluster.alive(NODE_TTL) {
                let url = format!("{}/ha/keys", node.base_url.trim_end_matches('/'));
                let mut request = client.get(&url);
                if let Some(token) = token.as_deref().filter(|token| !token.is_empty()) {
                    request = request.header("X-Rtflow-Heartbeat-Token", token);
                }
                let response = match request.send().await {
                    Ok(response) => response,
                    Err(error) => {
                        tracing::debug!(%error, node = %node.node_id, "key sync pull failed");
                        continue;
                    }
                };
                if !response.status().is_success() {
                    tracing::debug!(status = %response.status(), node = %node.node_id, "key sync pull refused");
                    continue;
                }
                let value: serde_json::Value = match response.json().await {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::debug!(%error, node = %node.node_id, "key sync body parse failed");
                        continue;
                    }
                };
                let records: Vec<KeyRecord> = match serde_json::from_value(
                    value.get("keys").cloned().unwrap_or_default(),
                ) {
                    Ok(records) => records,
                    Err(error) => {
                        tracing::debug!(%error, node = %node.node_id, "key sync snapshot decode failed");
                        continue;
                    }
                };
                let changed = keys.apply_remote(records);
                if changed > 0 {
                    tracing::info!(changed, node = %node.node_id, "key sync: merged remote keys");
                }
            }
        }
    });
}
