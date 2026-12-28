//! Application-level metrics layered on top of the framework registry.
use crate::{hooks::HookClient, recording::RecordingSupervisor};
use rtflow::{
    MountRegistry,
    core::metrics::MetricsRegistry,
    http::{Handler, ResponseWriter},
    metrics::render_prometheus,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Counters owned by the application (not the framework registry).
pub struct ServerCounters {
    pub(crate) auth_failures: AtomicU64,
    started_at: std::time::Instant,
    ha_promotions: AtomicU64,
    ha_demotions: AtomicU64,
    ha_last_failover_unix: AtomicU64,
    ha_drift: AtomicBool,
}

impl Default for ServerCounters {
    fn default() -> Self {
        Self {
            auth_failures: AtomicU64::new(0),
            started_at: std::time::Instant::now(),
            ha_promotions: AtomicU64::new(0),
            ha_demotions: AtomicU64::new(0),
            ha_last_failover_unix: AtomicU64::new(0),
            ha_drift: AtomicBool::new(false),
        }
    }
}

impl ServerCounters {
    pub fn auth_failure(&self) {
        self.auth_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_ha_promotion(&self) {
        self.ha_promotions.fetch_add(1, Ordering::Relaxed);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.ha_last_failover_unix.store(now, Ordering::Relaxed);
    }

    pub(crate) fn record_ha_demotion(&self) {
        self.ha_demotions.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn ha_config_drift(&self) -> bool {
        self.ha_drift.load(Ordering::Relaxed)
    }

    pub(crate) fn set_ha_config_drift(&self, drifted: bool) {
        self.ha_drift.store(drifted, Ordering::Relaxed);
    }
}

pub(crate) fn metrics_handler(
    registry: Arc<MetricsRegistry>,
    mounts: Arc<MountRegistry>,
    recording: Arc<RecordingSupervisor>,
    counters: Arc<ServerCounters>,
    hooks: Option<Arc<HookClient>>,
    tls_cert_path: Option<std::path::PathBuf>,
) -> Handler {
    Arc::new(move |_req, mut writer: ResponseWriter<_>| {
        let registry = registry.clone();
        let mounts = mounts.clone();
        let recording = recording.clone();
        let counters = counters.clone();
        let hooks = hooks.clone();
        let tls_cert_path = tls_cert_path.clone();
        Box::pin(async move {
            let mut body = render_prometheus(&registry);
            let total = mounts.paths().len();
            let online = mounts
                .paths()
                .iter()
                .filter(|path| {
                    mounts
                        .get_handle(path.as_str())
                        .is_some_and(|handle| handle.snapshot().publisher_connected)
                })
                .count();
            body.push_str(&format!(
                "# HELP rtflow_paths_total Registered paths\n# TYPE rtflow_paths_total gauge\nrtflow_paths_total {total}\n"
            ));
            body.push_str(&format!(
                "# HELP rtflow_paths_online Paths with an active publisher\n# TYPE rtflow_paths_online gauge\nrtflow_paths_online {online}\n"
            ));
            let recordings = recording.status();
            body.push_str(&format!(
                "# HELP rtflow_recordings_active Active recording sessions\n# TYPE rtflow_recordings_active gauge\nrtflow_recordings_active {}\n",
                recordings.iter().filter(|item| item.active).count()
            ));
            body.push_str(&format!(
                "# HELP rtflow_recording_bytes_total Bytes written by active recordings\n# TYPE rtflow_recording_bytes_total counter\nrtflow_recording_bytes_total {}\n",
                recordings.iter().map(|item| item.bytes).sum::<u64>()
            ));
            body.push_str(&format!(
                "# HELP rtflow_auth_failures_total Rejected authentication decisions\n# TYPE rtflow_auth_failures_total counter\nrtflow_auth_failures_total {}\n",
                counters.auth_failures.load(Ordering::Relaxed)
            ));
            body.push_str(&format!(
                "# HELP rtflow_hook_failures_total Authorization hook failures\n# TYPE rtflow_hook_failures_total counter\nrtflow_hook_failures_total {}\n",
                hooks.as_ref().map(|hooks| hooks.failures()).unwrap_or(0)
            ));
            body.push_str(&format!(
                "# HELP rtflow_uptime_seconds Seconds since server start\n# TYPE rtflow_uptime_seconds gauge\nrtflow_uptime_seconds {}\n",
                counters.started_at.elapsed().as_secs()
            ));

            body.push_str(&format!(
                "# HELP rtflow_ha_active 1 when this instance accepts publish registrations\n# TYPE rtflow_ha_active gauge\nrtflow_ha_active {}\n",
                u8::from(mounts.publish_active())
            ));

            body.push_str(&format!(
                "# HELP rtflow_ha_promotions_total HA self-promotions\n# TYPE rtflow_ha_promotions_total counter\nrtflow_ha_promotions_total {}\n",
                counters.ha_promotions.load(Ordering::Relaxed)
            ));
            body.push_str(&format!(
                "# HELP rtflow_ha_demotions_total HA split-brain demotions\n# TYPE rtflow_ha_demotions_total counter\nrtflow_ha_demotions_total {}\n",
                counters.ha_demotions.load(Ordering::Relaxed)
            ));
            body.push_str(&format!(
                "# HELP rtflow_ha_config_drift 1 when peer config digest differs\n# TYPE rtflow_ha_config_drift gauge\nrtflow_ha_config_drift {}\n",
                u8::from(counters.ha_config_drift())
            ));
            body.push_str(&format!(
                "# HELP rtflow_ha_last_failover_timestamp_seconds Unix time of last HA promotion\n# TYPE rtflow_ha_last_failover_timestamp_seconds gauge\nrtflow_ha_last_failover_timestamp_seconds {}\n",
                counters.ha_last_failover_unix.load(Ordering::Relaxed)
            ));
            if let Some(path) = &tls_cert_path
                && let Some(days) = rtflow::security::cert_days_remaining(path)
            {
                body.push_str(&format!(
                    "# HELP rtflow_tls_cert_expiry_days Days until HTTP TLS certificate expiry\n# TYPE rtflow_tls_cert_expiry_days gauge\nrtflow_tls_cert_expiry_days {days}\n"
                ));
            }
            writer
                .write_body(
                    200,
                    "text/plain; version=0.0.4; charset=utf-8",
                    body.as_bytes(),
                )
                .await?;
            Ok(writer)
        })
    })
}
