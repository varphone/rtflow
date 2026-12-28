//! Two-instance HA (primary/standby): a publish gate on the mount
//! registry plus a peer heartbeat watchdog. The standby keeps its
//! listeners bound but refuses new Publisher mount registrations;
//! when the peer heartbeat is lost for failover_timeout it promotes
//! itself. A primary that finds the peer active demotes itself, so
//! a returning old primary cannot split-brain with the promoted
//! peer. Heartbeats carry mount inventory, a config digest and a
//! boot epoch: promotion logs which peer mounts have no local
//! counterpart, config drift is flagged, and simultaneous-active
//! conflicts resolve deterministically to the newer epoch.
//! In-flight sessions on the old instance are not migrated:
//! publishers reconnect via their own retry loops.

use std::sync::Arc;
use std::time::Duration;

use rtflow::MountRegistry;
use rtflow::http::{Handler, ResponseWriter};

use crate::metrics::ServerCounters;

/// State served by the heartbeat endpoint.
pub(crate) struct HeartbeatState {
    pub mounts: Arc<MountRegistry>,
    pub config_digest: String,
    pub epoch: u64,
}

/// GET /ha/heartbeat: active flag, mount inventory, config digest, epoch.
pub(crate) fn heartbeat_handler(state: Arc<HeartbeatState>) -> Handler {
    Arc::new(move |_req, mut writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            let mut paths = state.mounts.paths();
            paths.sort();
            let list = paths
                .iter()
                .map(|path| format!("\"{path}\""))
                .collect::<Vec<_>>()
                .join(",");
            let body = format!(
                "{{\"active\":{},\"mounts\":{},\"mount_list\":[{list}],\"config_digest\":\"{}\",\"epoch\":{}}}",
                state.mounts.publish_active(),
                paths.len(),
                state.config_digest,
                state.epoch
            );
            writer
                .write_body(200, "application/json", body.as_bytes())
                .await?;
            Ok(writer)
        })
    })
}

/// Parsed peer heartbeat response.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PeerStatus {
    pub active: bool,
    pub mounts: Vec<String>,
    pub digest: Option<String>,
    pub epoch: u64,
}

/// Stable-ish digest of the full server config (drift detection
/// between instances; not a security hash).
pub(crate) fn config_digest(config: &crate::config::Config) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{config:?}").hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Boot epoch (unix seconds) used for split-brain tie-breaking:
/// between two simultaneously active instances the newer epoch
/// stays active.
pub(crate) fn boot_epoch() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Spawn the heartbeat watchdog for a peer base URL such as
/// http://10.0.0.2:13080 (heartbeat path appended).
pub(crate) fn spawn_watchdog(
    mounts: Arc<MountRegistry>,
    peer_url: String,
    interval: Duration,
    failover_timeout: Duration,
    counters: Arc<ServerCounters>,
    own_digest: String,
    own_epoch: u64,
) {
    tokio::spawn(async move {
        let base = peer_url.trim_end_matches('/').to_string();
        watch_loop(
            move || {
                let base = base.clone();
                async move { probe_peer(&base, interval.min(Duration::from_secs(2))).await }
            },
            mounts,
            interval,
            failover_timeout,
            counters,
            own_digest,
            own_epoch,
        )
        .await;
    });
}

async fn watch_loop<F, Fut>(
    mut probe: F,
    mounts: Arc<MountRegistry>,
    interval: Duration,
    failover_timeout: Duration,
    counters: Arc<ServerCounters>,
    own_digest: String,
    own_epoch: u64,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<PeerStatus>>,
{
    let mut misses = Duration::ZERO;
    let mut last_peer_mounts: Vec<String> = Vec::new();
    loop {
        tokio::time::sleep(interval).await;
        let peer = probe().await;
        let mine = mounts.publish_active();
        if let Some(status) = &peer {
            last_peer_mounts = status.mounts.clone();
            let drifted = status
                .digest
                .as_ref()
                .is_some_and(|digest| digest != &own_digest);
            if drifted != counters.ha_config_drift() {
                tracing::warn!(
                    peer_digest = ?status.digest,
                    own_digest = %own_digest,
                    "HA config drift detected vs peer"
                );
            }
            counters.set_ha_config_drift(drifted);
        }
        match (mine, peer) {
            (true, Some(ref status)) if status.active => {
                // Deterministic split-brain resolution: the newer
                // epoch stays active; unknown/older peer epoch demotes.
                if own_epoch <= status.epoch {
                    tracing::warn!("HA split-brain: peer also active; demoting self to standby");
                    counters.record_ha_demotion();
                    mounts.set_publish_active(false);
                    // Drain: after a grace window, cancel publisher
                    // mounts so producers reconnect to the active peer
                    // instead of splitting the data plane.
                    let drain_mounts = mounts.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        let drained = drain_mounts.drain_publishers();
                        if drained > 0 {
                            tracing::warn!(
                                drained,
                                "HA demotion drain: cancelled publisher mounts; producers will reconnect to the active peer"
                            );
                        }
                    });
                    misses = Duration::ZERO;
                }
            }
            (false, Some(ref status)) if status.active => {
                misses = Duration::ZERO;
            }
            (true, _) => {
                misses = Duration::ZERO;
            }
            (false, _) => {
                misses = misses.saturating_add(interval);
                if misses >= failover_timeout {
                    // Re-probe once after a short jitter before
                    // promoting, so a transient hiccup at the
                    // deadline does not cause a spurious failover.
                    let step = u32::from(random_bytes(1).first().copied().unwrap_or(0) % 10);
                    tokio::time::sleep(
                        interval
                            .checked_div(10)
                            .and_then(|unit| unit.checked_mul(step))
                            .unwrap_or(Duration::ZERO),
                    )
                    .await;
                    let confirm = probe().await;
                    let peer_now_active = confirm.as_ref().is_some_and(|status| status.active);
                    if !peer_now_active {
                        if let Some(status) = &confirm {
                            last_peer_mounts = status.mounts.clone();
                        }
                        let local = mounts.paths();
                        let missing: Vec<&String> = last_peer_mounts
                            .iter()
                            .filter(|path| {
                                !local.iter().any(|known| known.as_str() == path.as_str())
                            })
                            .collect();
                        if !missing.is_empty() {
                            tracing::warn!(
                                missing_mounts = ?missing,
                                "HA promotion: peer mounts without local counterpart (awaiting publisher reconnect)"
                            );
                        }
                        tracing::warn!("HA failover: peer inactive or unreachable; promoting self");
                        counters.record_ha_promotion();
                        mounts.set_publish_active(true);
                    }
                    misses = Duration::ZERO;
                }
            }
        }
    }
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut buf);
    }
    buf
}

async fn probe_peer(base_url: &str, timeout: Duration) -> Option<PeerStatus> {
    let rest = base_url.strip_prefix("http://")?;
    let (authority, base_path) = match rest.find('/') {
        Some(index) => rest.split_at(index),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return None;
    }
    let mut stream = tokio::time::timeout(timeout, tokio::net::TcpStream::connect(authority))
        .await
        .ok()?
        .ok()?;
    let path = format!("{base_path}/ha/heartbeat");
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut raw: Vec<u8> = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let read_result = tokio::time::timeout(timeout, async {
        loop {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                return Some(());
            }
            raw.extend_from_slice(chunk.get(..read)?);
            if raw.len() > 16_384 {
                return Some(());
            }
        }
    })
    .await;
    if read_result.is_err() {
        return None;
    }
    let text = std::str::from_utf8(&raw).ok()?;
    if !text.starts_with("HTTP/1.1 200") && !text.starts_with("HTTP/1.0 200") {
        return None;
    }
    parse_peer_body(text)
}

fn parse_peer_body(text: &str) -> Option<PeerStatus> {
    let at = text.find("active")?;
    let rest = text.get(at..)?;
    let active = if rest.contains("true") {
        true
    } else if rest.contains("false") {
        false
    } else {
        return None;
    };
    let mut mounts = Vec::new();
    if let Some(list_at) = text.find("mount_list") {
        let tail = text.get(list_at..)?;
        if let (Some(open), Some(close)) = (tail.find('['), tail.find(']')) {
            let list = tail.get(open.saturating_add(1)..close)?;
            for part in list.split(',') {
                let trimmed = part.trim().trim_matches('"');
                if !trimmed.is_empty() {
                    mounts.push(trimmed.to_string());
                }
            }
        }
    }
    let digest = text.find("config_digest").and_then(|at| {
        let tail = text.get(at..)?;
        let colon = tail.find(':')?;
        let rest = tail.get(colon..)?;
        let open = rest.find('"')?;
        let close = rest.get(open.saturating_add(1)..)?.find('"')?;
        let start = open.saturating_add(1);
        let value = rest.get(start..start.saturating_add(close))?;
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    });
    let epoch = text
        .find("epoch")
        .and_then(|at| text.get(at..))
        .and_then(|tail| {
            let colon = tail.find(':')?;
            let digits: String = tail
                .get(colon..)?
                .chars()
                .skip(1)
                .skip_while(|ch| ch.is_whitespace())
                .take_while(|ch| ch.is_ascii_digit())
                .collect();
            digits.parse::<u64>().ok()
        })
        .unwrap_or(0);
    Some(PeerStatus {
        active,
        mounts,
        digest,
        epoch,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(active: bool) -> Option<PeerStatus> {
        Some(PeerStatus {
            active,
            mounts: Vec::new(),
            digest: None,
            epoch: 0,
        })
    }

    #[tokio::test]
    async fn watchdog_promotes_after_misses_and_demotes_on_conflict() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        let counters = Arc::new(ServerCounters::default());
        // Probe script: alive, 5 misses (promotes on the 4th plus a
        // confirm probe), then peer active again (demotes).
        let script: Arc<std::sync::Mutex<std::collections::VecDeque<Option<PeerStatus>>>> =
            Arc::new(std::sync::Mutex::new(
                [
                    status(true),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(PeerStatus {
                        active: true,
                        mounts: Vec::new(),
                        digest: None,
                        epoch: 200,
                    }),
                    Some(PeerStatus {
                        active: true,
                        mounts: Vec::new(),
                        digest: None,
                        epoch: 200,
                    }),
                ]
                .into_iter()
                .collect(),
            ));
        let probe_mounts = mounts.clone();
        let handle = tokio::spawn(async move {
            let probe_script = script.clone();
            watch_loop(
                move || {
                    let probe_script = probe_script.clone();
                    async move {
                        probe_script
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .pop_front()
                            .unwrap_or(None)
                    }
                },
                probe_mounts,
                Duration::from_millis(10),
                Duration::from_millis(35),
                counters,
                "digest-a".to_string(),
                100,
            )
            .await;
        });
        // Probes 1-2 (alive, first miss): still standby.
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(!mounts.publish_active());
        // Probes 3-7 (misses reach timeout, confirm probe): promoted.
        tokio::time::sleep(Duration::from_millis(45)).await;
        assert!(mounts.publish_active());
        // Probe 8 reports the peer active again: demoted.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!mounts.publish_active());
        handle.abort();
    }

    #[test]
    fn parse_peer_body_extracts_fields() {
        let body = "{\"active\":true,\"mounts\":2,\"mount_list\":[\"/live/a\",\"/live/b\"],\"config_digest\":\"abc123\",\"epoch\":42}";
        let parsed = parse_peer_body(body).unwrap();
        assert!(parsed.active);
        assert_eq!(
            parsed.mounts,
            vec!["/live/a".to_string(), "/live/b".to_string()]
        );
        assert_eq!(parsed.digest.as_deref(), Some("abc123"));
        assert_eq!(parsed.epoch, 42);
        let body =
            "{\"active\":false,\"mounts\":0,\"mount_list\":[],\"config_digest\":\"\",\"epoch\":0}";
        let parsed = parse_peer_body(body).unwrap();
        assert!(!parsed.active);
        assert!(parsed.mounts.is_empty());
        assert_eq!(parsed.digest, None);
    }
}

#[cfg(test)]
mod probe_http_tests {
    use super::*;

    #[tokio::test]
    async fn probe_peer_parses_real_http_response() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf).await;
                let body = "{\"active\":true,\"mounts\":1,\"mount_list\":[\"/live/a\"],\"config_digest\":\"deadbeef\",\"epoch\":7}";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });
        let status = probe_peer(&format!("http://{addr}"), Duration::from_secs(2))
            .await
            .expect("probe parses response");
        assert!(status.active);
        assert_eq!(status.mounts, vec!["/live/a".to_string()]);
        assert_eq!(status.digest.as_deref(), Some("deadbeef"));
        assert_eq!(status.epoch, 7);
        server.abort();
        let gone = probe_peer(&format!("http://{addr}"), Duration::from_millis(300)).await;
        assert!(gone.is_none());
    }
}

