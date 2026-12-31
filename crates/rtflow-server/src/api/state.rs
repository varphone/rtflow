use super::*;

#[derive(Deserialize)]
pub(super) struct CreatePath {
    pub(super) name: String,
    #[serde(flatten)]
    pub(super) spec: PathSpec,
}

pub(super) struct ApiState {
    pub(super) config: Arc<Config>,
    pub(super) discovery: Arc<DiscoveryService>,
    pub(super) paths: Arc<PathStore>,
    pub(super) keys: Arc<KeyStore>,
    pub(super) store: Arc<crate::store::Store>,
    pub(super) vod: Arc<VodCatalog>,
    pub(super) recording: Arc<RecordingSupervisor>,
    pub(super) mounts: Arc<MountRegistry>,
    pub(super) audit: Option<Arc<AuditLog>>,
    pub(super) admin: Option<Arc<rtflow::admin::Admin>>,
    pub(super) srt_listener: Option<Arc<std::sync::RwLock<Vec<rtflow::srt::SrtConnectionStats>>>>,
    pub(super) srt: Arc<crate::srt_supervisor::SrtSupervisor>,
    pub(super) proxies: Arc<rtflow::server::ProxyService>,
    pub(super) proxy_config: Arc<std::sync::RwLock<crate::config::ProxySection>>,
    pub(super) proxy_event_sink: Arc<dyn rtflow::EventSink>,
    pub(super) proxy_cancel: tokio_util::sync::CancellationToken,
    pub(super) config_path: Option<PathBuf>,
    pub(super) ha_cluster: Option<Arc<rtflow::ha::ClusterTable>>,
    pub(super) ha_term: Option<Arc<std::sync::atomic::AtomicU64>>,
    pub(super) ha_identity: Option<(u64, String)>,
    pub(super) last_reload: Arc<std::sync::Mutex<Option<crate::server::ReloadReport>>>,
    /// Replayed responses for `Idempotency-Key` POSTs.
    pub(super) idempotency: std::sync::Mutex<
        std::collections::HashMap<String, (std::time::Instant, u16, serde_json::Value)>,
    >,
}
