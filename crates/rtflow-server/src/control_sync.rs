//! Cluster control-plane sync: stream keys, API-created path
//! rules and proxy mounts replicate across peers. Every round
//! pulls full snapshots from each alive peer and merges by
//! id/name/path with revision last-write-wins. Key revocations,
//! path deletions and proxy-mount deletions all propagate as
//! tombstone records with bumped revisions, so stale snapshots
//! cannot resurrect them. Config-sourced path rules stay
//! authoritative from each node's configuration file.
//!
//! Proxy mounts carry upstream credentials, so their snapshot is
//! never sent in plaintext: the puller sends an ephemeral X25519
//! public key, the source seals the payload to the derived shared
//! secret (AES-256-GCM, transcript-bound key), and only the
//! puller can open it. The endpoint additionally requires the
//! heartbeat token; without one configured, proxy sync is off.

use std::{sync::Arc, time::Duration};

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rtflow::EventSink;
use rtflow::ha::ClusterTable;
use rtflow::server::ProxyService;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::config::ProxySection;
use crate::keys::{KeyRecord, KeyStore};
use crate::paths::{PathRecord, PathStore};
use crate::store::Store;
use crate::store::proxies::ProxySyncRecord;

const SYNC_INTERVAL: Duration = Duration::from_secs(10);
const NODE_TTL: Duration = Duration::from_secs(30);
const PROXY_SYNC_DOMAIN: &[u8] = b"rtflow-ha-proxy-sync-v1";

pub(crate) struct ControlSyncParams {
    pub keys: Arc<KeyStore>,
    pub paths: Arc<PathStore>,
    pub store: Arc<Store>,
    pub proxies: Arc<ProxyService>,
    pub proxy_config: Arc<std::sync::RwLock<ProxySection>>,
    pub event_sink: Arc<dyn EventSink>,
    pub cluster: Arc<ClusterTable>,
    pub token: Option<String>,
    pub cancel: CancellationToken,
}

pub(crate) fn spawn_control_sync(params: ControlSyncParams) {
    let ControlSyncParams {
        keys,
        paths,
        store,
        proxies,
        proxy_config,
        event_sink,
        cluster,
        token,
        cancel,
    } = params;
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
                    let changed = paths.apply_remote(records);
                    if changed > 0 {
                        tracing::info!(changed, node = %node.node_id, "control sync: merged remote paths");
                    }
                }
                // Proxy credentials only travel encrypted under an
                // ephemeral keypair and only when a heartbeat token
                // authenticates the puller as a cluster member.
                if token.as_deref().is_some_and(|value| !value.is_empty())
                    && let Some(records) = pull_proxy_snapshot(
                        &client,
                        &node.base_url,
                        &node.node_id,
                        token.as_deref(),
                    )
                    .await
                {
                    let mut changed: usize = 0;
                    for record in &records {
                        match crate::store::proxies::apply_remote(&store, record) {
                            Ok(true) => {
                                changed = changed.saturating_add(1);
                                reconcile_proxy_record(
                                    record,
                                    &paths,
                                    &proxies,
                                    &proxy_config,
                                    &event_sink,
                                    &cancel,
                                );
                            }
                            Ok(false) => {}
                            Err(error) => {
                                tracing::debug!(%error, path = %record.mount.path, "control sync: proxy record rejected");
                            }
                        }
                    }
                    if changed > 0 {
                        tracing::info!(changed, node = %node.node_id, "control sync: merged remote proxy mounts");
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

/// Reflect one applied proxy record into the runtime registries,
/// mirroring the admin API upsert/delete side effects.
fn reconcile_proxy_record(
    record: &ProxySyncRecord,
    paths: &Arc<PathStore>,
    proxies: &Arc<ProxyService>,
    proxy_config: &Arc<std::sync::RwLock<ProxySection>>,
    event_sink: &Arc<dyn EventSink>,
    cancel: &CancellationToken,
) {
    let mount = &record.mount;
    {
        let mut config = proxy_config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        config.mounts.retain(|entry| entry.path != mount.path);
        if !record.deleted {
            config.mounts.push(mount.clone());
        }
    }
    proxies.remove(&mount.path);
    if record.deleted {
        crate::pull_policy::remove(paths, &mount.path);
        return;
    }
    if !mount.enabled {
        return;
    }
    let section = proxy_config
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if !section.enabled {
        return;
    }
    if let Some(schedule) = &mount.schedule
        && !schedule.allows(chrono::Local::now())
    {
        if let Some(outputs) = mount.outputs
            && let Err(error) = crate::pull_policy::apply(paths, &mount.path, &outputs)
        {
            tracing::warn!(path = %mount.path, %error, "control sync: pull output policy rejected");
        }
        tracing::info!(path = %mount.path, "control sync: pull source outside schedule; deferred");
        return;
    }
    if let Err(error) =
        crate::proxy_control::ensure_mount(&section, paths, proxies, event_sink, cancel, mount)
    {
        tracing::warn!(path = %mount.path, %error, "control sync: proxy mount register failed");
    }
}

fn b64_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn b64_decode_32(text: &str) -> Option<[u8; 32]> {
    let decoded = URL_SAFE_NO_PAD.decode(text).ok()?;
    decoded.try_into().ok()
}

fn ephemeral_secret_bytes() -> Option<[u8; 32]> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes)
}

fn proxy_sync_key(shared: &[u8; 32], source_pub: &[u8; 32], puller_pub: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(PROXY_SYNC_DOMAIN);
    hasher.update(shared);
    hasher.update(source_pub);
    hasher.update(puller_pub);
    let digest = hasher.finalize();
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    key
}

fn shared_is_zero(shared: &x25519_dalek::SharedSecret) -> bool {
    shared.as_bytes().iter().all(|byte| *byte == 0)
}

/// Seal a plaintext proxy snapshot for the puller whose ephemeral
/// public key (URL-safe base64, no padding) is given. Returns the
/// source ephemeral public key, nonce and ciphertext, each
/// URL-safe base64 without padding.
pub(crate) fn seal_proxy_snapshot(
    puller_pub_b64: &str,
    plaintext: &[u8],
) -> Option<(String, String, String)> {
    let puller_pub_bytes = b64_decode_32(puller_pub_b64)?;
    let puller_pub = PublicKey::from(puller_pub_bytes);
    let source_secret = StaticSecret::from(ephemeral_secret_bytes()?);
    let source_pub = PublicKey::from(&source_secret);
    let shared = source_secret.diffie_hellman(&puller_pub);
    if shared_is_zero(&shared) {
        return None;
    }
    let key = proxy_sync_key(shared.as_bytes(), &source_pub.to_bytes(), &puller_pub_bytes);
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).ok()?;
    let ciphertext = cipher
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: PROXY_SYNC_DOMAIN,
            },
        )
        .ok()?;
    Some((
        b64_encode(&source_pub.to_bytes()),
        b64_encode(&nonce),
        b64_encode(&ciphertext),
    ))
}

/// Open a snapshot sealed by seal_proxy_snapshot, given the
/// puller-side ephemeral secret and public key bytes.
pub(crate) fn open_proxy_snapshot(
    puller_secret_bytes: &[u8; 32],
    puller_pub_bytes: &[u8; 32],
    source_pub_b64: &str,
    nonce_b64: &str,
    ciphertext_b64: &str,
) -> Option<Vec<u8>> {
    let source_pub_bytes = b64_decode_32(source_pub_b64)?;
    let nonce_decoded = URL_SAFE_NO_PAD.decode(nonce_b64).ok()?;
    if nonce_decoded.len() != 12 {
        return None;
    }
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&nonce_decoded);
    let ciphertext = URL_SAFE_NO_PAD.decode(ciphertext_b64).ok()?;
    let secret = StaticSecret::from(*puller_secret_bytes);
    let source_pub = PublicKey::from(source_pub_bytes);
    let shared = secret.diffie_hellman(&source_pub);
    if shared_is_zero(&shared) {
        return None;
    }
    let key = proxy_sync_key(shared.as_bytes(), &source_pub_bytes, puller_pub_bytes);
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    cipher
        .decrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &ciphertext,
                aad: PROXY_SYNC_DOMAIN,
            },
        )
        .ok()
}

async fn pull_proxy_snapshot(
    client: &reqwest::Client,
    base_url: &str,
    node_id: &str,
    token: Option<&str>,
) -> Option<Vec<ProxySyncRecord>> {
    let mut secret_bytes = ephemeral_secret_bytes()?;
    let secret = StaticSecret::from(secret_bytes);
    let pub_bytes = PublicKey::from(&secret).to_bytes();
    let result =
        pull_proxy_snapshot_inner(client, base_url, node_id, token, &secret_bytes, &pub_bytes)
            .await;
    secret_bytes.fill(0);
    result
}

async fn pull_proxy_snapshot_inner(
    client: &reqwest::Client,
    base_url: &str,
    node_id: &str,
    token: Option<&str>,
    secret_bytes: &[u8; 32],
    pub_bytes: &[u8; 32],
) -> Option<Vec<ProxySyncRecord>> {
    let url = format!(
        "{}/ha/proxies?key={}",
        base_url.trim_end_matches('/'),
        b64_encode(pub_bytes)
    );
    let mut request = client.get(&url);
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        request = request.header("X-Rtflow-Heartbeat-Token", token);
    }
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::debug!(%error, node = %node_id, field = "proxies", "control sync pull failed");
            return None;
        }
    };
    if !response.status().is_success() {
        tracing::debug!(status = %response.status(), node = %node_id, field = "proxies", "control sync pull refused");
        return None;
    }
    let value: serde_json::Value = match response.json().await {
        Ok(value) => value,
        Err(error) => {
            tracing::debug!(%error, node = %node_id, field = "proxies", "control sync body parse failed");
            return None;
        }
    };
    let source_pub = value.get("source_pub").and_then(|field| field.as_str())?;
    let nonce = value.get("nonce").and_then(|field| field.as_str())?;
    let ciphertext = value.get("ciphertext").and_then(|field| field.as_str())?;
    let plaintext = open_proxy_snapshot(secret_bytes, pub_bytes, source_pub, nonce, ciphertext)?;
    match serde_json::from_slice(&plaintext) {
        Ok(records) => Some(records),
        Err(error) => {
            tracing::debug!(%error, node = %node_id, field = "proxies", "control sync snapshot decode failed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_snapshot_seal_open_round_trip() {
        let secret_bytes = ephemeral_secret_bytes().expect("ephemeral secret");
        let secret = StaticSecret::from(secret_bytes);
        let pub_bytes = PublicKey::from(&secret).to_bytes();
        let pub_b64 = b64_encode(&pub_bytes);
        let plaintext = br#"[{"path":"/pull/cam","password":"hidden"}]"#;
        let (source_pub, nonce, ciphertext) =
            seal_proxy_snapshot(&pub_b64, plaintext).expect("seal succeeds");
        // The wire form must not contain the plaintext secret.
        assert!(!ciphertext.contains("hidden"));
        let opened =
            open_proxy_snapshot(&secret_bytes, &pub_bytes, &source_pub, &nonce, &ciphertext)
                .expect("open succeeds");
        assert_eq!(opened, plaintext);
    }

    #[test]
    fn proxy_snapshot_rejects_wrong_key_and_tampering() {
        let secret_bytes = ephemeral_secret_bytes().expect("ephemeral secret");
        let secret = StaticSecret::from(secret_bytes);
        let pub_bytes = PublicKey::from(&secret).to_bytes();
        let (source_pub, nonce, ciphertext) =
            seal_proxy_snapshot(&b64_encode(&pub_bytes), b"secret-payload").expect("seal");
        // A different puller keypair cannot open the payload.
        let other_bytes = ephemeral_secret_bytes().expect("ephemeral secret");
        let other_pub = PublicKey::from(&StaticSecret::from(other_bytes)).to_bytes();
        assert!(
            open_proxy_snapshot(&other_bytes, &other_pub, &source_pub, &nonce, &ciphertext)
                .is_none()
        );
        // Tampered ciphertext fails the AEAD check.
        let mut tampered = ciphertext.clone();
        tampered.push('A');
        assert!(
            open_proxy_snapshot(&secret_bytes, &pub_bytes, &source_pub, &nonce, &tampered)
                .is_none()
        );
        // Garbage public keys are refused by the sealer.
        assert!(seal_proxy_snapshot("not-base64!!", b"x").is_none());
        assert!(seal_proxy_snapshot(&b64_encode(&[0u8; 32]), b"x").is_none());
    }
}
