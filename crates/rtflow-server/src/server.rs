//! Server application lifecycle and protocol wiring.
use crate::{
    audit::AuditLog,
    auth::AppAuth,
    config::Config,
    discovery::{Discovery, DiscoveryService, PathStatus, public_rtmp, public_rtsp},
    hooks::HookClient,
    keys::{IssuedKey, KeySpec, KeyStatus, KeyStore},
    paths::{PathRecord, PathSpec, PathStore},
    recording::{RecordingStatus, RecordingSupervisor},
    vod::VodCatalog,
};
use rtflow::{
    MountRegistry,
    admin::{Admin, AdminConfig, IceServer},
    dash::vod::{DashVodConfig, DashVodManager, create_dash_vod_handler},
    hls::{
        HlsConfig,
        live::{HlsLiveManager, create_hls_live_handler},
        ll::{LlHlsConfig, LlHlsLiveManager, create_ll_hls_handler},
        vod::{HlsVodConfig, HlsVodManager, create_hls_vod_handler},
    },
    http::{HttpConfig, HttpServer, Method},
    http_flv::ws::{WsFlvConfig, WsFlvServer},
    metrics::MetricsRegistry,
    rtmp::{RtmpConfig, RtmpServer, session::RtmpSessionConfig},
    srt::{SrtConfig, SrtServer},
    webrtc::{WebRtcConfig, create_webrtc_handlers},
};
use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

mod handle;
mod wiring;

/// SRT publish authorization adapter over the shared [`AppAuth`].
struct SrtAuth {
    auth: Arc<AppAuth>,
}

impl std::fmt::Debug for SrtAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SrtAuth")
    }
}

impl rtflow::srt::PublishAuthenticator for SrtAuth {
    fn authorize(&self, stream_id: &str, peer: std::net::SocketAddr) -> bool {
        self.auth.verify_srt(stream_id, peer)
    }
}

pub struct ServerApp;

pub struct ServerHandle {
    pub rtsp_addr: Option<SocketAddr>,
    pub rtmp_addr: Option<SocketAddr>,
    pub srt_addr: Option<SocketAddr>,
    pub http_addr: SocketAddr,
    pub ws_flv_addr: Option<SocketAddr>,
    cancel: CancellationToken,
    cancels: Vec<CancellationToken>,
    tasks: Vec<JoinHandle<()>>,
    rtsp: Option<rtflow::server::RtspServer>,
    recording: Arc<RecordingSupervisor>,
    paths: Arc<PathStore>,
    keys: Arc<KeyStore>,
    discovery: Arc<DiscoveryService>,
    vod: Arc<VodCatalog>,
    proxies: Arc<rtflow::server::ProxyService>,
    proxy_event_sink: Arc<dyn rtflow::EventSink>,
    proxy_config: Arc<std::sync::RwLock<crate::config::ProxySection>>,
    config: Arc<Config>,
    testing: Arc<crate::testing::TestJobManager>,
    last_reload: Arc<std::sync::Mutex<Option<ReloadReport>>>,
    mounts: Arc<MountRegistry>,
}

/// What a SIGHUP reload applied and what still needs a restart.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct ReloadReport {
    /// Set when the reload attempt itself failed (load/validate error);
    /// `applied`/`restart_required` are then empty and nothing changed.
    pub error: Option<String>,
    pub finished_at_unix_ms: u64,
    pub applied: Vec<&'static str>,
    pub restart_required: Vec<&'static str>,
}

fn reload_finished_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl ServerApp {
    /// Start every enabled listener. The returned handle owns the tasks and
    /// shuts them down in dependency order.
    pub async fn start(
        config: Config,
    ) -> Result<ServerHandle, Box<dyn std::error::Error + Send + Sync>> {
        Self::start_with_config_path(config, None).await
    }

    /// Start with the on-disk config path recorded (enables the config
    /// write API; `None` disables it with a 409).
    pub async fn start_with_config_path(
        config: Config,
        config_path: Option<PathBuf>,
    ) -> Result<ServerHandle, Box<dyn std::error::Error + Send + Sync>> {
        crate::install_crypto_provider();
        let mut config = config;
        config.validate()?;
        let store = Arc::new(
            crate::store::Store::open(&config.storage, &config.server.state_dir)
                .map_err(|error| format!("cannot open business database: {error}"))?,
        );
        let stored_proxies = crate::store::proxies::load_all(&store)
            .map_err(|error| format!("cannot load proxy mounts: {error}"))?;
        // Seed only when the table is completely empty: a database
        // holding only tombstones must not resurrect deleted mounts
        // from the config file on restart.
        let stored_any = !crate::store::proxies::snapshot(&store)
            .map_err(|error| format!("cannot load proxy mounts: {error}"))?
            .is_empty();
        if !stored_any {
            let seed = config.proxy.mounts.clone();
            for mount in &seed {
                crate::store::proxies::insert(&store, mount)
                    .map_err(|error| format!("cannot seed proxy mounts: {error}"))?;
            }
            config.proxy.mounts = seed;
        } else {
            config.proxy.mounts = stored_proxies;
        }
        let testing = crate::testing::TestJobManager::new(crate::testing::testing_config(&config));
        let config = Arc::new(config);
        let metrics = Arc::new(MetricsRegistry::default());
        let mut mounts = MountRegistry::new(4096);
        mounts.attach_global(metrics.clone());
        if config.ha.enabled && config.ha.role == "standby" && !config.ha.sharded() {
            mounts.set_publish_active(false);
            tracing::info!("HA standby: publish registrations gated until promotion");
        }
        let mounts = Arc::new(mounts);
        let paths = Arc::new(PathStore::with_store(&config, false, store.clone())?);
        let keys = Arc::new(KeyStore::with_store(&config, store.clone())?);
        let hooks = if config.hooks.on_publish_auth.is_some()
            || config.hooks.on_play_auth.is_some()
            || config.hooks.on_publish_done.is_some()
            || config.hooks.on_play_done.is_some()
            || config.hooks.on_record_done.is_some()
        {
            Some(HookClient::new(config.hooks.clone())?)
        } else {
            None
        };
        let audit = config.audit.enabled.then(|| {
            Arc::new(AuditLog::new(
                config
                    .audit
                    .path
                    .clone()
                    .unwrap_or_else(|| config.server.state_dir.join("audit.log")),
                config.audit.max_bytes,
                config.audit.max_files,
            ))
        });
        let counters = Arc::new(crate::metrics::ServerCounters::default());
        let auth = Arc::new(
            AppAuth::new(&config, keys.clone(), paths.clone(), mounts.clone())?
                .with_hooks(hooks.clone())
                .with_audit(audit.clone())
                .with_counters(counters.clone()),
        );
        let recording =
            RecordingSupervisor::new(config.clone(), paths.clone(), mounts.clone(), hooks.clone());

        let event_sink: Arc<dyn rtflow::EventSink> = Arc::new(crate::control::AppEventSink {
            metrics: rtflow::core::metrics::MetricsEventSink::new(metrics.clone()),
            hooks: hooks.clone(),
        });

        let cancel = CancellationToken::new();
        let relay_pulling: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let ha_cluster = if config.ha.enabled {
            Some(rtflow::ha::ClusterTable::new())
        } else {
            None
        };
        let ha_identity = if config.ha.enabled {
            let epoch = rtflow::ha::persisted_boot_epoch(&config.server.state_dir);
            let node_id = config
                .ha
                .node_id
                .clone()
                .unwrap_or_else(|| rtflow::ha::persisted_node_id(&config.server.state_dir));
            Some((epoch, node_id))
        } else {
            None
        };
        if config.ha.enabled
            && config
                .ha
                .heartbeat_token
                .as_deref()
                .is_none_or(|token| token.is_empty())
        {
            tracing::warn!(
                "HA enabled without heartbeat_token: cluster control endpoints are unauthenticated and encrypted proxy sync is disabled; set [ha] heartbeat_token on all nodes"
            );
        }
        let ha_term = if config.ha.enabled {
            Some(Arc::new(std::sync::atomic::AtomicU64::new(
                rtflow::ha::persisted_term(&config.server.state_dir),
            )))
        } else {
            None
        };
        if let (Some((epoch, node_id)), Some(cluster), Some(term)) =
            (&ha_identity, &ha_cluster, &ha_term)
        {
            let cluster = cluster.clone();
            let term = term.clone();
            let epoch = *epoch;
            let node_id = node_id.clone();
            if config.ha.sharded() {
                mounts.set_publish_fence(Arc::new(move |path: &str| {
                    let alive = cluster.alive(std::time::Duration::from_secs(30));
                    if alive.is_empty() {
                        return false;
                    }
                    let mut candidates: Vec<&str> =
                        alive.iter().map(|peer| peer.node_id.as_str()).collect();
                    candidates.push(&node_id);
                    candidates.sort();
                    candidates.dedup();
                    rtflow::ha::rendezvous_owner(&candidates, path)
                        .is_some_and(|owner| owner != node_id.as_str())
                }));
            } else {
                mounts.set_publish_fence(Arc::new(move |path: &str| {
                    cluster
                        .alive(std::time::Duration::from_secs(30))
                        .iter()
                        .any(|peer| {
                            peer.status.active
                                && (peer.status.term, peer.status.epoch, &peer.node_id)
                                    > (
                                        term.load(std::sync::atomic::Ordering::Relaxed),
                                        epoch,
                                        &node_id,
                                    )
                                && peer.status.mounts.iter().any(|mount| mount == path)
                        })
                }));
            }
        }
        let proxy_supervisor = rtflow::runtime::TaskSupervisor::new(event_sink.clone());
        let proxy_config = Arc::new(std::sync::RwLock::new(config.proxy.clone()));
        let proxies = rtflow::server::ProxyService::new_with_policy_and_cache(
            mounts.clone(),
            proxy_supervisor,
            cancel.clone(),
            config.proxy.idle_grace,
            rtflow::server::ProxyPolicy {
                allow_private_networks: config.proxy.allow_private_networks,
                allowed_hosts: config.proxy.allowed_hosts.clone(),
                max_upstreams: config.proxy.max_upstreams_per_proxy,
                describe_concurrency: config.proxy.describe_concurrency,
            },
            Some(config.server.state_dir.join("proxy-descriptions")),
        );
        let mut cancels = Vec::new();
        let mut tasks = Vec::new();
        #[cfg(target_os = "linux")]
        if config.shm.enabled {
            let socket_dir = if config.shm.socket_dir.is_empty() {
                config.server.state_dir.join("shm")
            } else {
                std::path::PathBuf::from(&config.shm.socket_dir)
            };
            for mount_cfg in &config.shm.mounts {
                if !mount_cfg.enabled {
                    continue;
                }
                let description = mount_cfg.description()?;
                let handle = mounts.register(
                    Arc::from(mount_cfg.path.as_str()),
                    rtflow::MountConfig::Local {
                        description: description.clone(),
                    },
                )?;
                let sock_path =
                    rtflow::shm::protocol::socket_path_for(&socket_dir, &mount_cfg.path);
                let shm_path = mount_cfg.path.clone();
                let dynamic = mount_cfg.dynamic;
                let (slots, slot_size) = (mount_cfg.slots, mount_cfg.slot_size);
                let shm_cancel = cancel.clone();
                tasks.push(tokio::spawn(async move {
                    if let Err(error) =
                        rtflow::shm::serve_publisher(rtflow::shm::ServePublisherParams {
                            socket_path: sock_path,
                            mount_path: shm_path,
                            slots,
                            slot_size,
                            handle,
                            description,
                            dynamic,
                            cancel: shm_cancel,
                        })
                        .await
                    {
                        tracing::error!(%error, "shm ingest stopped");
                    }
                }));
                tracing::info!(path = %mount_cfg.path, "shm mount registered");
            }
        }
        #[cfg(not(target_os = "linux"))]
        if config.shm.enabled && config.shm.mounts.iter().any(|m| m.enabled) {
            tracing::warn!(
                "shm mounts configured but shared-memory ingest is Linux-only; ignoring"
            );
        }

        let srt = crate::srt_supervisor::SrtSupervisor::new(
            store.clone(),
            config.clone(),
            mounts.clone(),
            cancel.clone(),
        )?;

        let rtsp = if config.rtsp.enabled {
            let mut rtsp_config = rtflow::server::ServerConfig::new(config.rtsp.listen);
            rtsp_config.session_timeout = config.rtsp.session_timeout;
            rtsp_config.max_sessions = config.rtsp.max_sessions;
            rtsp_config.resource_limits.max_sessions_per_ip = config.rtsp.max_sessions_per_ip;
            rtsp_config.dynamic_publishers = config.rtsp.dynamic_publishers;
            rtsp_config.startup_replay = config.rtsp.startup_replay;
            rtsp_config.startup_window = config.rtsp.startup_window;
            rtsp_config.authenticator = auth.clone();
            if let Some(tls) = &config.rtsp.tls {
                rtsp_config.tls = Some(rtflow::security::TlsServerConfig::from_files(
                    &tls.certificate,
                    &tls.private_key,
                )?);
                tracing::info!(
                    cert = %tls.certificate.display(),
                    "RTSP TLS enabled"
                );
            }
            rtsp_config.event_sink = event_sink.clone();
            let server = rtflow::server::RtspServer::bind_with_proxy_service(
                rtsp_config,
                mounts.clone(),
                proxies.clone(),
            )
            .await?;
            if let (Some((epoch, node_id)), Some(cluster), Some(term)) =
                (&ha_identity, &ha_cluster, &ha_term)
            {
                let cluster = cluster.clone();
                let term = term.clone();
                let epoch = *epoch;
                let node_id = node_id.clone();
                let sharded = config.ha.sharded();
                mounts.set_publish_steering(Arc::new(move |path: &str| {
                    let ttl = std::time::Duration::from_secs(30);
                    if sharded {
                        let alive = cluster.alive(ttl);
                        let mut candidates: Vec<&str> =
                            alive.iter().map(|peer| peer.node_id.as_str()).collect();
                        candidates.push(&node_id);
                        candidates.sort();
                        candidates.dedup();
                        let owner_id =
                            rtflow::ha::rendezvous_owner(&candidates, path).map(str::to_owned);
                        drop(candidates);
                        if let Some(owner) = owner_id.as_deref()
                            && owner != node_id.as_str()
                        {
                            return alive
                                .into_iter()
                                .find(|peer| peer.node_id == owner && peer.status.rtsp_port != 0)
                                .map(|node| {
                                    format!(
                                        "rtsp://{}:{}{}",
                                        node.host, node.status.rtsp_port, path
                                    )
                                });
                        }
                        return None;
                    }
                    let target = cluster
                        .alive(ttl)
                        .into_iter()
                        .filter(|peer| {
                            peer.status.active
                                && peer.status.rtsp_port != 0
                                && (peer.status.term, peer.status.epoch, &peer.node_id)
                                    > (
                                        term.load(std::sync::atomic::Ordering::Relaxed),
                                        epoch,
                                        &node_id,
                                    )
                                && peer.status.mounts.iter().any(|mount| mount == path)
                        })
                        .min_by_key(|peer| peer.status.sessions_active)
                        .or_else(|| {
                            cluster
                                .select_active(ttl)
                                .filter(|node| node.status.rtsp_port != 0)
                        });
                    target.map(|node| {
                        format!("rtsp://{}:{}{}", node.host, node.status.rtsp_port, path)
                    })
                }));
            }
            Some(server)
        } else {
            None
        };

        let (rtmp_addr, rtmp_cancel) = if config.rtmp.enabled {
            let session = {
                let mut cfg = RtmpSessionConfig::default();
                cfg.authenticator = Some(auth.clone());
                cfg.async_authenticator = Some(auth.clone());
                cfg
            };
            let rtmp_tls = match &config.rtmp.tls {
                Some(tls) => {
                    tracing::info!(cert = %tls.certificate.display(), "RTMPS enabled");
                    Some(Arc::new(rtflow::security::TlsServerConfig::from_files(
                        &tls.certificate,
                        &tls.private_key,
                    )?))
                }
                None => None,
            };
            #[allow(clippy::needless_update)] // `metrics` only exists with the feature
            let rtmp_config = RtmpConfig {
                bind_addr: config.rtmp.listen,
                session,
                max_connections: config.rtmp.max_connections,
                metrics: Some(metrics.clone()),
                tls: rtmp_tls,
                ..RtmpConfig::default()
            };
            let server = RtmpServer::with_config(rtmp_config, mounts.clone()).await?;
            let addr = server.local_addr()?;
            let token = server.cancellation_token();
            let task = tokio::spawn(async move {
                if let Err(error) = server.run().await {
                    tracing::error!(%error, "RTMP server stopped");
                }
            });
            tasks.push(task);
            cancels.push(token.clone());
            (Some(addr), Some(token))
        } else {
            (None, None)
        };

        let mut srt_listener_stats: Option<
            Arc<std::sync::RwLock<Vec<rtflow::srt::SrtConnectionStats>>>,
        > = None;
        let (srt_addr, srt_cancel) = if config.srt.enabled {
            let srt_config = SrtConfig {
                bind_addr: config.srt.listen,
                latency_ms: config.srt.latency_ms,
                peer_idle_timeout: config.srt.peer_idle_timeout,
                tlpktdrop: config.srt.tlpktdrop,
                mtu: config.srt.mtu,
                max_connections: config.srt.max_connections,
                passphrase: config.srt.passphrase.clone(),
                pbkeylen: config.srt.pbkeylen,
                enforced_encryption: config.srt.enforced_encryption,
                allowed_stream_ids: config.srt.allowed_stream_ids.clone(),
                authenticator: Some(Arc::new(SrtAuth { auth: auth.clone() })),
                metrics: Some(metrics.clone()),
                ..SrtConfig::default()
            };
            let server = SrtServer::with_config(srt_config, mounts.clone()).await?;
            srt_listener_stats = Some(server.stats_handle());
            let addr = server.local_addr()?;
            let token = server.cancellation_token();
            let task = tokio::spawn(async move {
                if let Err(error) = server.run().await {
                    tracing::error!(%error, "SRT server stopped");
                }
            });
            tasks.push(task);
            cancels.push(token.clone());
            (Some(addr), Some(token))
        } else {
            (None, None)
        };

        let hls = Arc::new(HlsLiveManager::new(
            mounts.clone(),
            HlsConfig {
                segment_duration: config.hls.segment_duration,
                segment_count: config.hls.window,
                live: true,
            },
        ));
        let ll_hls = Arc::new(LlHlsLiveManager::new(mounts.clone(), {
            let mut cfg = LlHlsConfig::default();
            cfg.segment_duration = config.hls.segment_duration.as_secs_f64();
            cfg
        }));
        let vod_manager = Arc::new(HlsVodManager::new(
            Vec::new(),
            HlsVodConfig::new(
                config.hls.segment_duration,
                config.server.state_dir.join("vod-cache"),
            ),
        ));
        let dash_vod_manager = Arc::new(DashVodManager::new(
            Vec::new(),
            DashVodConfig::new(
                config.hls.segment_duration,
                config.server.state_dir.join("dash-vod-cache"),
            ),
        ));
        let vod = Arc::new(VodCatalog::new(
            &config,
            vod_manager.clone(),
            dash_vod_manager.clone(),
            mounts.clone(),
        ));
        vod.refresh();

        let mut http_config = HttpConfig::new(config.http.listen);
        if let Some(tls) = &config.http.tls {
            http_config = http_config.with_tls(rtflow::security::TlsServerConfig::from_files(
                &tls.certificate,
                &tls.private_key,
            )?);
            tracing::info!(cert = %tls.certificate.display(), "HTTPS enabled");
        }
        let mut http = HttpServer::bind(http_config).await?;
        let http_addr = http.local_addr();
        wiring::register_media_routes(
            &http,
            config.clone(),
            auth.clone(),
            mounts.clone(),
            wiring::MediaManagers {
                hls: hls.clone(),
                ll_hls: ll_hls.clone(),
                vod_manager: vod_manager.clone(),
                dash_vod_manager: dash_vod_manager.clone(),
                vod: vod.clone(),
            },
        )
        .await;
        wiring::register_webrtc_routes(
            &http,
            &config,
            mounts.clone(),
            auth.clone(),
            metrics.clone(),
        )
        .await;
        wiring::register_observability_routes(
            &http,
            &config,
            mounts.clone(),
            metrics.clone(),
            recording.clone(),
            counters.clone(),
            hooks.clone(),
        )
        .await;
        if config.ha.enabled {
            let rtsp_port = rtsp.as_ref().map_or_else(
                || config.rtsp.listen.port(),
                |server| server.local_addr().port(),
            );
            wiring::register_ha_routes(
                &http,
                wiring::HaRoutes {
                    config: config.clone(),
                    mounts: mounts.clone(),
                    metrics: metrics.clone(),
                    rtsp_port,
                    ha_identity: ha_identity.clone(),
                    ha_cluster: ha_cluster.clone(),
                    ha_term: ha_term.clone(),
                    relay_pulling: relay_pulling.clone(),
                    keys: keys.clone(),
                    paths: paths.clone(),
                    store: store.clone(),
                    proxies: proxies.clone(),
                    proxy_config: proxy_config.clone(),
                    event_sink: event_sink.clone(),
                    cancel: cancel.clone(),
                },
            )
            .await;
        }
        let discovery = Arc::new(DiscoveryService::new(
            config.clone(),
            paths.clone(),
            mounts.clone(),
        ));
        // Advertise the built-in TURN relay to browser previews
        // when configured with a routable address, so WebRTC
        // preview works across NAT instead of LAN-only.
        let admin_ice_servers: Vec<IceServer> = config
            .webrtc
            .turn_listen
            .and_then(|listen| {
                let addr = config.webrtc.turn_public_addr.unwrap_or(listen);
                if addr.ip().is_unspecified() {
                    return None;
                }
                Some(IceServer {
                    urls: vec![format!("stun:{addr}"), format!("turn:{addr}")],
                    username: Some(config.webrtc.turn_username.clone()),
                    credential: Some(config.webrtc.turn_password.clone()),
                })
            })
            .into_iter()
            .collect();
        let admin = if config.http.admin && !config.http.admin_password.is_empty() {
            let admin_config =
                AdminConfig::new(&config.http.admin_username, &config.http.admin_password)?
                    .with_readonly(config.http.readonly)
                    .with_api_tokens(config.http.api_tokens.clone())
                    .with_base_path(config.http.admin_base_path.clone())?
                    .with_title(format!("{} 控制台", config.server.name))
                    .with_hls_prefix("/hls")
                    .with_ll_hls_prefix("/llhls")
                    .with_rtmp_base(
                        public_rtmp(&config).unwrap_or_else(|| "rtmp://127.0.0.1:1935".into()),
                    )
                    .with_rtsp_base(
                        public_rtsp(&config).unwrap_or_else(|| "rtsp://127.0.0.1:8554".into()),
                    )
                    .with_ice_servers(admin_ice_servers)
                    .with_vod(vod_manager.clone())
                    .with_control(Arc::new(crate::control::ControlBridge {
                        audit: audit.clone(),
                        testing: testing.clone(),
                    }));
            Some(Arc::new(Admin::new(admin_config, mounts.clone())?))
        } else {
            if config.http.admin {
                tracing::warn!("admin console disabled: http.admin_password is empty");
            }
            None
        };
        let last_reload: Arc<std::sync::Mutex<Option<ReloadReport>>> =
            Arc::new(std::sync::Mutex::new(None));
        crate::api::register_api_routes(
            &http,
            config.clone(),
            discovery.clone(),
            paths.clone(),
            keys.clone(),
            store.clone(),
            vod.clone(),
            recording.clone(),
            mounts.clone(),
            audit.clone(),
            admin.clone(),
            srt_listener_stats,
            srt.clone(),
            proxies.clone(),
            proxy_config.clone(),
            event_sink.clone(),
            cancel.clone(),
            last_reload.clone(),
            config_path.clone(),
            ha_cluster.clone(),
            ha_term.clone(),
            ha_identity.clone(),
        )
        .await;
        // The console's catch-all assets route must be registered after the
        // JSON API, otherwise `/admin/api/v1/...` would be served the SPA.
        if let Some(admin) = &admin {
            admin.register(&http).await;
        }

        cancels.push(http.cancellation_token());
        let task = tokio::spawn(async move {
            if let Err(error) = http.run().await {
                tracing::error!(%error, "HTTP server stopped");
            }
        });
        tasks.push(task);

        let ws_flv_addr = if config.flv.enabled {
            let server = WsFlvServer::bind(
                {
                    let mut cfg = WsFlvConfig::default();
                    cfg.bind_addr = config.flv.ws_listen;
                    cfg
                },
                mounts.clone(),
            )
            .await?;
            let addr = server.local_addr();
            tasks.push(tokio::spawn(async move {
                if let Err(error) = server.run().await {
                    tracing::error!(%error, "WS-FLV server stopped");
                }
            }));
            Some(addr)
        } else {
            None
        };

        tasks.push(recording.spawn_maintenance(
            vod.clone(),
            config.recording.retention,
            config.recording.enabled,
        ));

        crate::proxy_control::register_configured(
            &config.proxy,
            &paths,
            &proxies,
            event_sink.clone(),
            &cancel,
        );
        crate::rtmp_pull::spawn(&config, mounts.clone(), cancel.clone(), &mut tasks);
        crate::transcode::spawn(&config, cancel.clone(), &mut tasks);
        crate::rtmp_push::spawn(&config, mounts.clone(), cancel.clone(), &mut tasks);
        crate::pull_schedule::spawn(
            proxy_config.clone(),
            paths.clone(),
            proxies.clone(),
            event_sink.clone(),
            cancel.clone(),
            &mut tasks,
        );

        crate::proxy_control::spawn_metrics(
            proxies.clone(),
            metrics.clone(),
            cancel.clone(),
            &mut tasks,
        );

        let rtsp_addr = rtsp.as_ref().map(|server| server.local_addr());
        tracing::info!(
            rtsp = ?rtsp_addr,
            rtmp = ?rtmp_addr,
            srt = ?srt_addr,
            http = %http_addr,
            ws_flv = ?ws_flv_addr,
            "rtflow-server started"
        );
        let _ = (rtmp_cancel, srt_cancel);
        Ok(ServerHandle {
            rtsp_addr,
            rtmp_addr,
            srt_addr,
            http_addr,
            ws_flv_addr,
            cancel,
            cancels,
            tasks,
            rtsp,
            recording,
            paths,
            keys,
            discovery,
            vod,
            proxies,
            proxy_event_sink: event_sink,
            proxy_config,
            config,
            testing,
            last_reload,
            mounts,
        })
    }
}
