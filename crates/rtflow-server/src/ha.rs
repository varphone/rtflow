//! Two-instance HA (primary/standby): a publish gate on the mount
//! registry plus a peer heartbeat watchdog. The standby keeps its
//! listeners bound but refuses new Publisher mount registrations;
//! when the peer heartbeat is lost for failover_timeout it promotes
//! itself. A primary that finds the peer active demotes itself, so
//! a returning old primary cannot split-brain with the promoted
//! peer. In-flight sessions on the old instance are not migrated:
//! publishers reconnect via their own retry loops.

use std::sync::Arc;
use std::time::Duration;

use rtflow::http::{Handler, ResponseWriter};
use rtflow::MountRegistry;

/// GET /ha/heartbeat: reports whether this instance accepts publishes.
pub(crate) fn heartbeat_handler(mounts: Arc<MountRegistry>) -> Handler {
    Arc::new(move |_req, mut writer: ResponseWriter<_>| {
        let mounts = mounts.clone();
        Box::pin(async move {
            let body = format!(
                "{{\"active\":{},\"mounts\":{}}}",
                mounts.publish_active(),
                mounts.paths().len()
            );
            writer
                .write_body(200, "application/json", body.as_bytes())
                .await?;
            Ok(writer)
        })
    })
}

/// Spawn the heartbeat watchdog for a peer base URL such as
/// http://10.0.0.2:13080 (heartbeat path appended).
pub(crate) fn spawn_watchdog(
    mounts: Arc<MountRegistry>,
    peer_url: String,
    interval: Duration,
    failover_timeout: Duration,
) {
    tokio::spawn(async move {
        let base = peer_url.trim_end_matches('/').to_string();
        watch_loop(
            move || {
                let base = base.clone();
                async move {
                    probe_peer(&base, interval.min(Duration::from_secs(2))).await
                }
            },
            mounts,
            interval,
            failover_timeout,
        )
        .await;
    });
}

async fn watch_loop<F, Fut>(
    mut probe: F,
    mounts: Arc<MountRegistry>,
    interval: Duration,
    failover_timeout: Duration,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<bool>>,
{
    let mut misses = Duration::ZERO;
    loop {
        tokio::time::sleep(interval).await;
        let peer = probe().await;
        let mine = mounts.publish_active();
        match (mine, peer) {
            (true, Some(true)) => {
                tracing::warn!("HA split-brain: peer also active; demoting self to standby");
                mounts.set_publish_active(false);
                misses = Duration::ZERO;
            }
            (false, Some(true)) => {
                misses = Duration::ZERO;
            }
            (true, _) => {
                misses = Duration::ZERO;
            }
            (false, _) => {
                misses = misses.saturating_add(interval);
                if misses >= failover_timeout {
                    tracing::warn!("HA failover: peer inactive or unreachable; promoting self");
                    mounts.set_publish_active(true);
                    misses = Duration::ZERO;
                }
            }
        }
    }
}

async fn probe_peer(base_url: &str, timeout: Duration) -> Option<bool> {
    let rest = base_url.strip_prefix("http://")?;
    let (authority, base_path) = match rest.find('/') {
        Some(index) => rest.split_at(index),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return None;
    }
    let mut stream =
        tokio::time::timeout(timeout, tokio::net::TcpStream::connect(authority))
            .await
            .ok()?
            .ok()?;
    let path = format!("{base_path}/ha/heartbeat");
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    );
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
            if raw.len() > 8192 {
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
    let at = text.find("active")?;
    let rest = text.get(at..)?;
    if rest.contains("true") {
        Some(true)
    } else if rest.contains("false") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn watchdog_promotes_after_misses_and_demotes_on_conflict() {
        let mounts = Arc::new(MountRegistry::new(16));
        mounts.set_publish_active(false);
        // Probe script: alive, 5 misses (promotes on the 4th),
        // then peer active again (demotes on the 7th probe).
        let script: Arc<std::sync::Mutex<std::collections::VecDeque<Option<bool>>>> =
            Arc::new(std::sync::Mutex::new(
                [
                    Some(true),
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(true),
                    Some(true),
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
            )
            .await;
        });
        // Probes 1-2 (alive, first miss): still standby.
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(!mounts.publish_active());
        // Probes 3-6 (misses reach the timeout): promoted.
        tokio::time::sleep(Duration::from_millis(45)).await;
        assert!(mounts.publish_active());
        // Probe 7 reports the peer active again: demoted.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!mounts.publish_active());
        handle.abort();
    }
}
