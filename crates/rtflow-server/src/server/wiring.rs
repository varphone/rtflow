use super::*;

pub(super) struct MediaManagers {
    pub hls: Arc<HlsLiveManager>,
    pub ll_hls: Arc<LlHlsLiveManager>,
    pub vod_manager: Arc<HlsVodManager>,
    pub dash_vod_manager: Arc<DashVodManager>,
    pub vod: Arc<VodCatalog>,
}

pub(super) async fn register_media_routes(
    http: &HttpServer,
    config: Arc<Config>,
    auth: Arc<AppAuth>,
    mounts: Arc<MountRegistry>,
    managers: MediaManagers,
) {
    let MediaManagers {
        hls,
        ll_hls,
        vod_manager,
        dash_vod_manager,
        vod,
    } = managers;
    if config.hls.enabled {
        http.add_route(
            Method::Get,
            "/hls/*",
            crate::media::auth_guard(
                create_hls_live_handler(hls),
                auth.clone(),
                mounts.clone(),
                "/hls/",
                rtflow::auth::AccessRole::Read,
                "hls",
            ),
        )
        .await;
        if config.hls.low_latency {
            http.add_route(
                Method::Get,
                "/llhls/*",
                crate::media::auth_guard(
                    create_ll_hls_handler(ll_hls),
                    auth.clone(),
                    mounts.clone(),
                    "/llhls/",
                    rtflow::auth::AccessRole::Read,
                    "llhls",
                ),
            )
            .await;
        }
        http.add_route(
            Method::Get,
            "/vod/*",
            crate::media::vod_auth_guard(
                create_hls_vod_handler(vod_manager.clone()),
                auth.clone(),
                vod.clone(),
                "/vod/",
            ),
        )
        .await;
    }
    if config.flv.enabled {
        http.add_route(
            Method::Get,
            "/flv/*",
            crate::media::auth_guard(
                crate::media::flv_handler(mounts.clone()),
                auth.clone(),
                mounts.clone(),
                "/flv/",
                rtflow::auth::AccessRole::Read,
                "flv",
            ),
        )
        .await;
    }
    if config.dash.enabled {
        http.add_route(
            Method::Get,
            "/dash/*",
            crate::media::auth_guard(
                crate::media::dash_handler(mounts.clone(), config.clone()),
                auth.clone(),
                mounts.clone(),
                "/dash/",
                rtflow::auth::AccessRole::Read,
                "dash",
            ),
        )
        .await;
    }
    if config.dash.enabled {
        http.add_route(
            Method::Get,
            "/dash-ll/*",
            crate::media::auth_guard(
                crate::media::ll_dash_handler(mounts.clone(), config.clone()),
                auth.clone(),
                mounts.clone(),
                "/dash-ll/",
                rtflow::auth::AccessRole::Read,
                "dash-ll",
            ),
        )
        .await;
        http.add_route(
            Method::Get,
            "/dash-vod/*",
            crate::media::vod_auth_guard(
                create_dash_vod_handler(dash_vod_manager.clone()),
                auth.clone(),
                vod.clone(),
                "/dash-vod/",
            ),
        )
        .await;
    }
}

pub(super) async fn register_webrtc_routes(
    http: &HttpServer,
    config: &Config,
    mounts: Arc<MountRegistry>,
    auth: Arc<AppAuth>,
    metrics: Arc<MetricsRegistry>,
) {
    if config.webrtc.enabled {
        let mut webrtc_config = WebRtcConfig::default();
        // Built-in TURN relay: start it and advertise a turn: URL.
        let mut ice_servers = config.webrtc.ice_servers.clone();
        if let Some(listen) = config.webrtc.turn_listen {
            let turn_config = rtflow::webrtc::turn::TurnServerConfig {
                listen,
                public_addr: config.webrtc.turn_public_addr,
                realm: if config.webrtc.turn_realm.is_empty() {
                    "rtflow".to_string()
                } else {
                    config.webrtc.turn_realm.clone()
                },
                username: config.webrtc.turn_username.clone(),
                password: config.webrtc.turn_password.clone(),
            };
            match rtflow::webrtc::turn::bind_turn_server(turn_config).await {
                Ok((bound, _task)) => {
                    tracing::info!(addr = %bound, "built-in TURN relay listening");
                    let advertised = config.webrtc.turn_public_addr.unwrap_or(bound);
                    if !advertised.ip().is_unspecified() {
                        let url = format!("turn:{}:{}", advertised.ip(), advertised.port());
                        if !ice_servers.contains(&url) {
                            ice_servers.push(url);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "built-in TURN relay failed to start")
                }
            }
        }
        webrtc_config.whip.ice_servers = ice_servers.clone();
        webrtc_config.whip.ice_username = config.webrtc.ice_username.clone();
        webrtc_config.whip.ice_credential = config.webrtc.ice_credential.clone();
        webrtc_config.whip.ice_transport_policy = config.webrtc.ice_transport_policy.clone();
        webrtc_config.whep.ice_servers = ice_servers;
        webrtc_config.whep.ice_username = config.webrtc.ice_username.clone();
        webrtc_config.whep.ice_credential = config.webrtc.ice_credential.clone();
        webrtc_config.whep.ice_transport_policy = config.webrtc.ice_transport_policy.clone();
        webrtc_config.whip.max_tracks = config.webrtc.max_tracks;
        webrtc_config.whep.max_tracks = config.webrtc.max_tracks;
        webrtc_config.whip.max_frame_bytes = config.webrtc.max_frame_bytes;
        webrtc_config.whip.max_ice_candidates = config.webrtc.max_ice_candidates;
        webrtc_config.whep.max_ice_candidates = config.webrtc.max_ice_candidates;
        webrtc_config.max_sessions = config.webrtc.max_sessions;
        webrtc_config.max_sessions_per_mount = config.webrtc.max_sessions_per_mount;
        if let Some(timeout) = config.webrtc.session_timeout {
            webrtc_config.session_timeout = timeout;
        }
        if let Some(lifetime) = config.webrtc.session_max_lifetime {
            webrtc_config.session_max_lifetime = lifetime;
        }
        webrtc_config.metrics = Some(metrics.clone());
        let (whip, whep) = create_webrtc_handlers(webrtc_config, mounts.clone());
        http.add_route(
            Method::Post,
            "/whip/*",
            crate::media::auth_guard(
                whip.clone(),
                auth.clone(),
                mounts.clone(),
                "/whip/",
                rtflow::auth::AccessRole::Publish,
                "webrtc",
            ),
        )
        .await;
        http.add_route(
            Method::Patch,
            "/whip/*",
            crate::media::auth_guard(
                whip.clone(),
                auth.clone(),
                mounts.clone(),
                "/whip/",
                rtflow::auth::AccessRole::Publish,
                "webrtc",
            ),
        )
        .await;
        http.add_route(
            Method::Delete,
            "/whip/*",
            crate::media::auth_guard(
                whip.clone(),
                auth.clone(),
                mounts.clone(),
                "/whip/",
                rtflow::auth::AccessRole::Publish,
                "webrtc",
            ),
        )
        .await;
        http.add_route(Method::Options, "/whip/*", whip.clone())
            .await;
        http.add_route(
            Method::Post,
            "/whep/*",
            crate::media::auth_guard(
                whep.clone(),
                auth.clone(),
                mounts.clone(),
                "/whep/",
                rtflow::auth::AccessRole::Read,
                "webrtc",
            ),
        )
        .await;
        http.add_route(
            Method::Patch,
            "/whep/*",
            crate::media::auth_guard(
                whep.clone(),
                auth.clone(),
                mounts.clone(),
                "/whep/",
                rtflow::auth::AccessRole::Read,
                "webrtc",
            ),
        )
        .await;
        http.add_route(
            Method::Delete,
            "/whep/*",
            crate::media::auth_guard(
                whep.clone(),
                auth.clone(),
                mounts.clone(),
                "/whep/",
                rtflow::auth::AccessRole::Read,
                "webrtc",
            ),
        )
        .await;
        http.add_route(Method::Options, "/whep/*", whep.clone())
            .await;
    }
}

pub(super) struct HaRoutes {
    pub config: Arc<Config>,
    pub mounts: Arc<MountRegistry>,
    pub metrics: Arc<MetricsRegistry>,
    pub rtsp_port: u16,
    pub ha_identity: Option<(u64, String)>,
    pub ha_cluster: Option<Arc<rtflow::ha::ClusterTable>>,
    pub ha_term: Option<Arc<std::sync::atomic::AtomicU64>>,
    pub relay_pulling: Arc<std::sync::Mutex<Vec<String>>>,
    pub keys: Arc<KeyStore>,
    pub paths: Arc<PathStore>,
    pub store: Arc<crate::store::Store>,
    pub proxies: Arc<rtflow::server::ProxyService>,
    pub proxy_config: Arc<std::sync::RwLock<crate::config::ProxySection>>,
    pub event_sink: Arc<dyn rtflow::EventSink>,
    pub cancel: CancellationToken,
}

pub(super) async fn register_ha_routes(http: &HttpServer, ctx: HaRoutes) {
    let HaRoutes {
        config,
        mounts,
        metrics,
        rtsp_port,
        ha_identity,
        ha_cluster,
        ha_term,
        relay_pulling,
        keys,
        paths,
        store,
        proxies,
        proxy_config,
        event_sink,
        cancel,
    } = ctx;
    let (ha_epoch, ha_node_id) = ha_identity.clone().unwrap_or_else(|| {
        (
            rtflow::ha::persisted_boot_epoch(&config.server.state_dir),
            rtflow::ha::persisted_node_id(&config.server.state_dir),
        )
    });
    let cluster = match &ha_cluster {
        Some(cluster) => cluster.clone(),
        None => rtflow::ha::ClusterTable::new(),
    };
    let ha_members = Arc::new(std::sync::Mutex::new(config.ha.peers()));
    let ha_vote = Arc::new(std::sync::Mutex::new(rtflow::ha::persisted_vote(
        &config.server.state_dir,
    )));
    let mut ha_recording = config.recording.clone();
    ha_recording.root = std::path::PathBuf::new();
    let ha_state = Arc::new(rtflow::ha::HeartbeatState {
        mounts: mounts.clone(),
        metrics: metrics.clone(),
        // Drift digest covers only the shared surface (path
        // rules, keys policy, recording settings): node-local
        // fields (listen addrs, state_dir, peers, node_id,
        // storage, recording.root above) differ by design and
        // must not trip drift detection.
        config_digest: rtflow::ha::config_digest_of(&(&config.paths, &ha_recording, &config.keys)),
        epoch: ha_epoch,
        node_id: ha_node_id.clone(),
        rtsp_port,
        heartbeat_token: config.ha.heartbeat_token.clone(),
        members: ha_members.clone(),
        term: ha_term
            .clone()
            .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicU64::new(0))),
        pulling: relay_pulling.clone(),
        vote: ha_vote.clone(),
        state_dir: config.server.state_dir.clone(),
    });
    http.add_route(
        Method::Get,
        "/ha/heartbeat",
        rtflow::ha::heartbeat_handler(ha_state.clone()),
    )
    .await;
    http.add_route(
        Method::Post,
        "/ha/vote",
        rtflow::ha::vote_handler(ha_state.clone()),
    )
    .await;
    {
        let keys_route = keys.clone();
        let keys_token = config.ha.heartbeat_token.clone();
        http.add_route(
            Method::Get,
            "/ha/keys",
            Arc::new(move |req, mut writer: rtflow::http::ResponseWriter<_>| {
                let keys_route = keys_route.clone();
                let keys_token = keys_token.clone();
                Box::pin(async move {
                    let authorized = match keys_token.as_deref() {
                        None => true,
                        Some("") => true,
                        Some(expected) => req
                            .header("x-rtflow-heartbeat-token")
                            .is_some_and(|provided| rtflow::ha::token_eq(provided, expected)),
                    };
                    if !authorized {
                        writer
                            .write_body(401, "application/json", br#"{"error":"unauthorized"}"#)
                            .await?;
                        return Ok(writer);
                    }
                    let body =
                        serde_json::to_string(&serde_json::json!({"keys": keys_route.snapshot()}))
                            .unwrap_or_default();
                    writer
                        .write_body(200, "application/json", body.as_bytes())
                        .await?;
                    Ok(writer)
                })
            }),
        )
        .await;
    }
    {
        let paths_route = paths.clone();
        let paths_token = config.ha.heartbeat_token.clone();
        http.add_route(
            Method::Get,
            "/ha/paths",
            Arc::new(move |req, mut writer: rtflow::http::ResponseWriter<_>| {
                let paths_route = paths_route.clone();
                let paths_token = paths_token.clone();
                Box::pin(async move {
                    let authorized = match paths_token.as_deref() {
                        None => true,
                        Some("") => true,
                        Some(expected) => req
                            .header("x-rtflow-heartbeat-token")
                            .is_some_and(|provided| rtflow::ha::token_eq(provided, expected)),
                    };
                    if !authorized {
                        writer
                            .write_body(401, "application/json", br#"{"error":"unauthorized"}"#)
                            .await?;
                        return Ok(writer);
                    }
                    let body = serde_json::to_string(
                        &serde_json::json!({"paths": paths_route.snapshot_api()}),
                    )
                    .unwrap_or_default();
                    writer
                        .write_body(200, "application/json", body.as_bytes())
                        .await?;
                    Ok(writer)
                })
            }),
        )
        .await;
    }
    {
        // Proxy-mount snapshot for cluster control sync. The
        // payload carries upstream credentials, so it is
        // sealed to the puller's ephemeral X25519 key and
        // the endpoint refuses to serve without a configured
        // heartbeat token authenticating the puller.
        let proxies_store = store.clone();
        let proxies_token = config.ha.heartbeat_token.clone();
        http.add_route(
            Method::Get,
            "/ha/proxies",
            Arc::new(move |req, mut writer: rtflow::http::ResponseWriter<_>| {
                let proxies_store = proxies_store.clone();
                let proxies_token = proxies_token.clone();
                Box::pin(async move {
                    let authorized = proxies_token.as_deref().is_some_and(|expected| {
                        !expected.is_empty()
                            && req
                                .header("x-rtflow-heartbeat-token")
                                .is_some_and(|provided| rtflow::ha::token_eq(provided, expected))
                    });
                    if !authorized {
                        writer
                            .write_body(401, "application/json", br#"{"error":"unauthorized"}"#)
                            .await?;
                        return Ok(writer);
                    }
                    let Some(key) = req.query.get("key").cloned() else {
                        writer
                            .write_body(400, "application/json", br#"{"error":"missing key"}"#)
                            .await?;
                        return Ok(writer);
                    };
                    let records = match crate::store::proxies::snapshot(&proxies_store) {
                        Ok(records) => records,
                        Err(error) => {
                            tracing::warn!(%error, "ha proxies snapshot failed");
                            writer
                                .write_body(
                                    500,
                                    "application/json",
                                    br#"{"error":"snapshot failed"}"#,
                                )
                                .await?;
                            return Ok(writer);
                        }
                    };
                    let plaintext = serde_json::to_vec(&records).unwrap_or_default();
                    match crate::control_sync::seal_proxy_snapshot(&key, &plaintext) {
                        Some((source_pub, nonce, ciphertext)) => {
                            let body = serde_json::json!({
                                "source_pub": source_pub,
                                "nonce": nonce,
                                "ciphertext": ciphertext,
                            })
                            .to_string();
                            writer
                                .write_body(200, "application/json", body.as_bytes())
                                .await?;
                        }
                        None => {
                            writer
                                .write_body(400, "application/json", br#"{"error":"bad key"}"#)
                                .await?;
                        }
                    }
                    Ok(writer)
                })
            }),
        )
        .await;
    }
    rtflow::ha::spawn_watchdog(rtflow::ha::WatchdogConfig {
        mounts: mounts.clone(),
        peers: config.ha.peers(),
        own_node_id: ha_node_id.clone(),
        heartbeat_token: config.ha.heartbeat_token.clone(),
        peer_file: config.ha.peer_file.clone(),
        quorum: config.ha.quorum,
        members: ha_members.clone(),
        term: ha_term
            .clone()
            .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicU64::new(0))),
        vote: ha_vote.clone(),
        state_dir: config.server.state_dir.clone(),
        sharded: config.ha.sharded(),
        interval: config
            .ha
            .heartbeat_interval
            .unwrap_or(std::time::Duration::from_secs(2)),
        failover_timeout: config
            .ha
            .failover_timeout
            .unwrap_or(std::time::Duration::from_secs(10)),
        counters: metrics.clone(),
        own_digest: ha_state.config_digest.clone(),
        own_epoch: ha_state.epoch,
        cluster: cluster.clone(),
    });
    tracing::info!(role = %config.ha.role, peers = %config.ha.peers().join(","), "HA watchdog started");
    crate::cluster_relay::spawn_cluster_relay(
        mounts.clone(),
        proxies.clone(),
        cluster.clone(),
        relay_pulling.clone(),
        cancel.clone(),
    );
    crate::control_sync::spawn_control_sync(crate::control_sync::ControlSyncParams {
        keys: keys.clone(),
        paths: paths.clone(),
        store: store.clone(),
        proxies: proxies.clone(),
        proxy_config: proxy_config.clone(),
        event_sink: event_sink.clone(),
        cluster: cluster.clone(),
        token: config.ha.heartbeat_token.clone(),
        cancel: cancel.clone(),
    });
}

pub(super) async fn register_observability_routes(
    http: &HttpServer,
    config: &Config,
    mounts: Arc<MountRegistry>,
    metrics: Arc<MetricsRegistry>,
    recording: Arc<RecordingSupervisor>,
    counters: Arc<crate::metrics::ServerCounters>,
    hooks: Option<Arc<HookClient>>,
) {
    if config.http.health {
        http.add_route(Method::Get, "/healthz", crate::media::health_handler())
            .await;
        http.add_route(
            Method::Get,
            "/readyz",
            crate::media::ready_handler(
                mounts.clone(),
                if config.ha.enabled {
                    config.ha.role.clone()
                } else {
                    "none".to_string()
                },
            ),
        )
        .await;
        http.add_route(
            Method::Get,
            "/readyz/publish",
            crate::media::publish_ready_handler(mounts.clone()),
        )
        .await;
    }
    if config.http.metrics {
        http.add_route(
            Method::Get,
            "/metrics",
            crate::metrics::metrics_handler(
                metrics.clone(),
                mounts.clone(),
                recording.clone(),
                counters.clone(),
                hooks.clone(),
                config.http.tls.as_ref().map(|tls| tls.certificate.clone()),
            ),
        )
        .await;
    }
}
