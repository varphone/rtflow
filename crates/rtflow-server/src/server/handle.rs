use super::*;

impl ServerHandle {
    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        for cancel in &self.cancels {
            cancel.cancel();
        }
        self.recording.shutdown().await;
        self.testing.shutdown();
        self.proxies.shutdown();
        if let Some(rtsp) = self.rtsp.take()
            && let Err(error) = rtsp.shutdown().await
        {
            tracing::warn!(%error, "RTSP shutdown failed");
        }
        for task in self.tasks.drain(..) {
            task.abort();
        }
        // Give tasks a chance to observe cancellation before the runtime
        // drops them; recording and RTSP already drained above.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    /// Reload the mutable parts of the configuration (SIGHUP).
    ///
    /// Applies path rules, recording policy, discovery/publication metadata and
    /// the effective log level (the caller re-installs the filter). Listener
    /// addresses, enabled protocols and the auth mode are reported as
    /// `restart_required` instead of being half-applied.
    pub fn reload(&self, config: Config) -> Result<ReloadReport, String> {
        config.validate().map_err(|error| error.to_string())?;
        let mut report = ReloadReport::default();
        self.paths.set_rules(config.paths.clone());
        report.applied.push("paths");
        self.recording.set_policy(config.recording.clone());
        report.applied.push("recording");
        self.discovery.reload(Arc::new(config.clone()));
        report.applied.push("discovery");

        let old_proxy = &self.config.proxy;
        let new_proxy = &config.proxy;
        if crate::proxy_control::apply_reload(
            old_proxy,
            new_proxy,
            &self.proxies,
            self.proxy_event_sink.clone(),
            &self.cancel,
        ) {
            report.applied.push("proxy");
        }
        *self
            .proxy_config
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = config.proxy.clone();
        crate::proxy_control::save_overlay(&self.config.server.state_dir, &config.proxy);

        let old = &self.config;
        self.vod.set_recording_root(config.recording.root.clone());
        self.vod.set_directories(if config.vod.enabled {
            config.vod.directories.clone()
        } else {
            Vec::new()
        });
        if old.vod != config.vod {
            report.applied.push("vod");
        }
        if old.rtsp.listen != config.rtsp.listen || old.rtsp.enabled != config.rtsp.enabled {
            report.restart_required.push("rtsp listen/enabled");
        }
        if old.rtmp.listen != config.rtmp.listen || old.rtmp.enabled != config.rtmp.enabled {
            report.restart_required.push("rtmp listen/enabled");
        }
        if old.srt.listen != config.srt.listen || old.srt.enabled != config.srt.enabled {
            report.restart_required.push("srt listen/enabled");
        }
        if old.http.listen != config.http.listen {
            report.restart_required.push("http listen");
        }
        if old.flv.ws_listen != config.flv.ws_listen {
            report.restart_required.push("flv ws_listen");
        }
        if old.auth.mode != config.auth.mode
            || old.auth.users.len() != config.auth.users.len()
            || old.auth.token_secrets != config.auth.token_secrets
        {
            report.restart_required.push("auth credentials");
        }
        if old.hooks.on_publish_auth != config.hooks.on_publish_auth
            || old.hooks.on_play_auth != config.hooks.on_play_auth
        {
            report.restart_required.push("auth hooks");
        }
        if old.http.admin_password != config.http.admin_password
            || old.http.admin_username != config.http.admin_username
        {
            report.restart_required.push("admin credentials");
        }
        report.finished_at_unix_ms = reload_finished_now_ms();
        *self
            .last_reload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report.clone());
        Ok(report)
    }

    pub async fn wait_for_signal(self, config_path: Option<PathBuf>) {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            match (
                signal(SignalKind::terminate()),
                signal(SignalKind::hangup()),
            ) {
                (Ok(mut term), Ok(mut hup)) => loop {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => break,
                        _ = term.recv() => break,
                        _ = hup.recv() => {
                            let Some(path) = config_path.as_deref() else {
                                tracing::warn!("SIGHUP ignored: no config file");
                                continue;
                            };
                            match Config::load(path) {
                                Ok(config) => match self.reload(config) {
                                    Ok(report) => {
                                        tracing::info!(
                                            applied = ?report.applied,
                                            restart_required = ?report.restart_required,
                                            "configuration reloaded"
                                        );
                                    }
                                    Err(error) => {
                                        *self
                                            .last_reload
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                            Some(ReloadReport {
                                                error: Some(error.clone()),
                                                finished_at_unix_ms: reload_finished_now_ms(),
                                                ..Default::default()
                                            });
                                        tracing::warn!(%error, "configuration reload failed");
                                    }
                                },
                                Err(error) => {
                                    *self
                                        .last_reload
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                        Some(ReloadReport {
                                            error: Some(error.to_string()),
                                            finished_at_unix_ms: reload_finished_now_ms(),
                                            ..Default::default()
                                        });
                                    tracing::warn!(%error, path = %path.display(), "configuration reload failed");
                                }
                            }
                        }
                    }
                },
                (Err(e), _) | (_, Err(e)) => {
                    tracing::warn!(%e, "signal handler registration failed; falling back to Ctrl-C");
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = config_path;
            let _ = tokio::signal::ctrl_c().await;
        }
        if self.config.ha.enabled && self.mounts.publish_active() {
            tracing::warn!("HA graceful shutdown: demoting and draining publishers before exit");
            self.mounts.set_publish_active(false);
            let drained = self.mounts.drain_publishers();
            if drained > 0 {
                tracing::warn!(drained, "HA graceful shutdown: publisher mounts drained");
            }
        }
        self.shutdown().await;
    }

    pub fn discovery(&self) -> Discovery {
        self.discovery.discovery()
    }

    pub fn paths(&self) -> Vec<PathStatus> {
        self.discovery.list()
    }

    pub fn path(&self, name: &str) -> Option<PathStatus> {
        self.discovery.status(name)
    }

    pub fn create_path(&self, name: &str, spec: PathSpec) -> Result<PathRecord, String> {
        self.paths
            .create(name, spec)
            .map_err(|error| error.to_string())
    }

    pub fn update_path(&self, name: &str, spec: PathSpec) -> Result<PathRecord, String> {
        self.paths
            .update(name, spec)
            .map_err(|error| error.to_string())
    }

    pub fn delete_path(&self, name: &str) -> Result<PathRecord, String> {
        self.paths.remove(name).map_err(|error| error.to_string())
    }

    pub fn keys(&self) -> Vec<KeyStatus> {
        self.keys.list()
    }

    pub fn issue_key(&self, spec: KeySpec) -> Result<IssuedKey, String> {
        self.keys.issue(spec).map_err(|error| error.to_string())
    }

    pub fn revoke_key(&self, kid: &str) -> Result<(), String> {
        self.keys.revoke(kid).map_err(|error| error.to_string())
    }

    pub fn recordings(&self) -> Vec<RecordingStatus> {
        self.recording.status()
    }

    pub async fn start_recording(&self, path: &str) -> Result<(), String> {
        self.recording.start(path).await
    }

    pub async fn stop_recording(&self, path: &str) -> Result<(), String> {
        self.recording.stop(path).await
    }

    pub fn vods(&self) -> Vec<crate::vod::VodStatus> {
        self.vod.list()
    }

    pub fn refresh_vods(&self) -> usize {
        self.vod.refresh()
    }
}
