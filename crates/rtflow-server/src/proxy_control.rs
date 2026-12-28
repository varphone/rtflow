//! Proxy startup/reload/metrics glue for the application.
use crate::config::{ProxyMount, ProxySection};
use rtflow::server::ProxyService;
use std::{path::Path, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(serde::Deserialize, serde::Serialize, Default)]
struct ProxyOverlay {
    mounts: Vec<ProxyMount>,
}

/// One-time legacy import: mounts from a pre-database
/// proxies.toml overlay, when present. The caller archives the
/// file after seeding the business database.
pub(crate) fn legacy_overlay_mounts(state_dir: &Path) -> Option<Vec<ProxyMount>> {
    let path = state_dir.join("proxies.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    match toml::from_str::<ProxyOverlay>(&text) {
        Ok(overlay) => {
            tracing::info!(path = %path.display(), "legacy proxy overlay imported for database seeding");
            Some(overlay.mounts)
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "legacy proxy overlay ignored");
            None
        }
    }
}

pub(crate) fn ensure_mount(
    config: &ProxySection,
    paths: &Arc<crate::paths::PathStore>,
    proxies: &Arc<ProxyService>,
    event_sink: &Arc<dyn rtflow::EventSink>,
    cancel: &CancellationToken,
    mount: &ProxyMount,
) -> Result<(), String> {
    if let Some(outputs) = mount.outputs {
        crate::pull_policy::apply(paths, &mount.path, &outputs)?;
    }
    let upstream = mount.upstream_config_with(config.redirect_policy)?;
    let startup_cache = upstream.startup_cache;
    let options = rtflow::mount::MountOptions::builder()
        .event_sink(event_sink.clone())
        .startup_cache_config(startup_cache)
        .cancel(cancel.child_token())
        .build();
    proxies
        .ensure(
            Arc::from(mount.path.as_str()),
            upstream,
            options,
            mount.idle_grace,
            mount.mode.is_always(),
            mount
                .description_refresh
                .or(Some(config.description_refresh)),
        )
        .map_err(|error| error.to_string())
}

pub(crate) fn register_configured(
    config: &ProxySection,
    paths: &Arc<crate::paths::PathStore>,
    proxies: &Arc<ProxyService>,
    event_sink: Arc<dyn rtflow::EventSink>,
    cancel: &CancellationToken,
) {
    if !config.enabled {
        return;
    }
    let now = chrono::Local::now();
    let mut active = proxies.statuses().len();
    for mount in &config.mounts {
        if !mount.enabled {
            continue;
        }
        if let Some(schedule) = &mount.schedule
            && !schedule.allows(now)
        {
            // Keep the managed output policy so the source is ready when its
            // window opens; the scheduler registers it later.
            if let Some(outputs) = mount.outputs
                && let Err(error) = crate::pull_policy::apply(paths, &mount.path, &outputs)
            {
                tracing::warn!(path = %mount.path, %error, "pull output policy rejected");
            }
            tracing::info!(path = %mount.path, "pull source outside schedule; deferred");
            continue;
        }
        if active >= config.max_proxies {
            tracing::warn!(path = %mount.path, max = config.max_proxies, "proxy limit reached");
            continue;
        }
        active = active.saturating_add(1);
        if let Err(error) = ensure_mount(config, paths, proxies, &event_sink, cancel, mount) {
            tracing::warn!(path = %mount.path, %error, "proxy config rejected");
        }
    }
}

pub(crate) fn apply_reload(
    old: &ProxySection,
    new: &ProxySection,
    _proxies: &Arc<ProxyService>,
    _event_sink: Arc<dyn rtflow::EventSink>,
    _cancel: &CancellationToken,
) -> bool {
    if old != new {
        tracing::warn!(
            "[[proxy.mounts]] is managed by the business database; TOML changes are ignored"
        );
    }
    false
}

pub(crate) fn spawn_metrics(
    proxies: Arc<ProxyService>,
    metrics: Arc<rtflow::core::metrics::MetricsRegistry>,
    cancel: CancellationToken,
    tasks: &mut Vec<tokio::task::JoinHandle<()>>,
) {
    tasks.push(tokio::spawn(async move {
        use std::sync::atomic::Ordering;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tick.tick() => {
                    let statuses = proxies.statuses();
                    metrics
                        .proxy_configured
                        .store(statuses.len() as i64, Ordering::Relaxed);
                    metrics.proxy_streaming.store(
                        statuses.iter().filter(|s| s.state == "streaming").count() as i64,
                        Ordering::Relaxed,
                    );
                }
            }
        }
    }));
}
