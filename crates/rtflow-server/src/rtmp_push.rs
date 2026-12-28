//! RTMP push destinations: forward a mount as an RTMP publisher.
use crate::config::{Config, RtmpPush};
use rtflow::rtmp::client::RtmpPublishClient;
use rtflow::{MountHandle, MountRegistry};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Spawn one reconnecting push task per configured destination.
pub fn spawn(
    config: &Arc<Config>,
    mounts: Arc<MountRegistry>,
    cancel: CancellationToken,
    tasks: &mut Vec<tokio::task::JoinHandle<()>>,
) {
    for push in &config.rtmp.push {
        let push = push.clone();
        let mounts = mounts.clone();
        let cancel = cancel.clone();
        tasks.push(tokio::spawn(async move {
            run_push(push, mounts, cancel).await;
        }));
    }
}

async fn run_push(push: RtmpPush, mounts: Arc<MountRegistry>, cancel: CancellationToken) {
    let mut backoff = Duration::from_secs(1);
    loop {
        if cancel.is_cancelled() {
            return;
        }
        let Some(handle) = mounts.get_handle(&push.mount) else {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            continue;
        };
        match RtmpPublishClient::connect(&push.url).await {
            Ok(mut client) => {
                backoff = Duration::from_secs(1);
                tracing::info!(mount = %push.mount, url = %push.url, "RTMP push: connected");
                if let Err(error) = pump(&handle, &mut client, &cancel).await {
                    tracing::warn!(%error, mount = %push.mount, "RTMP push: stream ended");
                }
                let _ = client.close().await;
            }
            Err(error) => {
                tracing::warn!(mount = %push.mount, url = %push.url, %error, "RTMP push: connect failed");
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
    handle: &MountHandle,
    client: &mut RtmpPublishClient,
    cancel: &CancellationToken,
) -> rtflow::Result<()> {
    let description = (*handle.description()).clone();
    client.send_description(&description).await?;
    let (mut receiver, startup) = handle.subscribe_with_startup();
    for unit in &startup {
        client.send_unit(unit).await?;
    }
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            result = receiver.recv() => {
                let unit = match result {
                    Ok(unit) => unit,
                    Err(rtflow::FrameRecvError::Lagged(_)) => continue,
                    Err(_) => return Ok(()),
                };
                client.send_unit(&unit).await?;
            }
        }
    }
}
