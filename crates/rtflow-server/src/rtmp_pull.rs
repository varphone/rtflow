//! RTMP pull sources: act as an RTMP player, publish into mounts.
use crate::config::{Config, RtmpPull};
use rtflow::{MountConfig, MountHandle, MountRegistry};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Spawn one reconnecting pull task per configured source.
pub fn spawn(
    config: &Arc<Config>,
    mounts: Arc<MountRegistry>,
    cancel: CancellationToken,
    tasks: &mut Vec<tokio::task::JoinHandle<()>>,
) {
    for pull in &config.rtmp.pull {
        let pull = pull.clone();
        let mounts = mounts.clone();
        let cancel = cancel.clone();
        tasks.push(tokio::spawn(async move {
            run_pull(pull, mounts, cancel).await;
        }));
    }
}

fn mount_path(pull: &RtmpPull) -> String {
    if let Some(mount) = &pull.mount {
        return mount.clone();
    }
    match rtflow::rtmp::client::parse_rtmp_url(&pull.url) {
        Ok(parsed) => format!("/{}", parsed.stream_key.trim_start_matches('/')),
        Err(_) => "/rtmp-pull".to_string(),
    }
}

async fn run_pull(pull: RtmpPull, mounts: Arc<MountRegistry>, cancel: CancellationToken) {
    let mut backoff = Duration::from_secs(1);
    loop {
        if cancel.is_cancelled() {
            return;
        }
        let mount_path = mount_path(&pull);
        match rtflow::rtmp::client::RtmpPullClient::connect(&pull.url).await {
            Ok(mut client) => {
                backoff = Duration::from_secs(1);
                tracing::info!(url = %pull.url, mount = %mount_path, "RTMP pull: connected");
                if let Err(error) = pump(&mut client, &mount_path, &mounts, &cancel).await {
                    tracing::warn!(%error, mount = %mount_path, "RTMP pull: stream ended");
                }
                if let Some(handle) = mounts.get_handle(&mount_path) {
                    handle.mount().cancel.cancel();
                }
                mounts.unregister(&mount_path);
            }
            Err(error) => {
                tracing::warn!(url = %pull.url, %error, "RTMP pull: connect failed");
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = backoff
            .checked_mul(2)
            .unwrap_or(Duration::from_secs(30))
            .min(Duration::from_secs(30));
    }
}

async fn pump(
    client: &mut rtflow::rtmp::client::RtmpPullClient,
    mount_path: &str,
    mounts: &Arc<MountRegistry>,
    cancel: &CancellationToken,
) -> rtflow::Result<()> {
    let mut mount: Option<MountHandle> = None;
    let mut publisher: Option<rtflow::LocalPublisher> = None;
    loop {
        let units = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            result = client.recv_units() => result?,
        };
        let Some(units) = units else {
            return Ok(());
        };
        if units.is_empty() {
            continue;
        }
        if mount.is_none() {
            let Some(description) = client.description().cloned() else {
                continue;
            };
            let config = MountConfig::Publisher {
                description,
                allow_replace_after_disconnect: true,
            };
            match mounts.register(mount_path.to_owned().into(), config) {
                Ok(handle) => {
                    tracing::info!(mount = %mount_path, "RTMP pull: mount registered");
                    publisher = handle.publisher().ok();
                    mount = Some(handle);
                }
                Err(error) => {
                    tracing::warn!(%error, mount = %mount_path, "RTMP pull: mount registration failed");
                    return Ok(());
                }
            }
        }
        if let Some(publisher) = &publisher {
            for unit in units {
                let _ = publisher.push(unit);
            }
        }
    }
}
