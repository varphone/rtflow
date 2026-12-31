//! Admin console: session/authentication endpoints, console views and the
//! static single-page application.
//!
//! This crate provides the console-facing JSON API (`{base}/api/v1/session`,
//! `overview`, `streams`, `system`, `testing`, `audit`, plus login/logout)
//! and serves the SPA. It depends on `rtflow-http`, `rtflow-mount`,
//! `rtflow-hls` (VOD view data), `rtflow-media` and `rtflow-security`.
//!
//! [`Admin::routes`] returns the complete console route table in registration
//! order. The official application (`rtflow-server`) mounts both this table
//! and the control-plane CRUD routes (paths, keys, proxies, SRT, recordings,
//! VOD, config, storage, HA, ONVIF) from its single `register_api_routes`
//! entry point. A standalone host can use [`Admin::register`] to mount the
//! console subset; it must add its own control-plane routes separately.
//!
//! Console endpoints and the server's control-plane endpoints accept the same
//! credentials: a session cookie (writes then also need the per-session CSRF
//! token), Basic auth, or a static bearer/API token. Writes are rejected in
//! read-only mode. `base_path` selects the prefix for this crate's routes and
//! the SPA; `rtflow-server` passes its `[http] admin_base_path` here and mounts
//! all control-plane routes under the same prefix.
//!
//! Enable with the `admin` feature of the umbrella crate; the default `full`
//! build does not include it.
#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod api;
mod auth;

use auth::{PasswordDigest, Sessions};
use rtflow_http::{Handler, Method};
use rtflow_mount::MountRegistry;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Admin console configuration.
#[derive(Clone)]
#[non_exhaustive]
pub struct AdminConfig {
    /// URL prefix, e.g. `/admin`.
    pub base_path: String,
    /// Shown in the browser title and login page.
    pub title: String,
    /// Operator account name.
    pub username: String,
    pub(crate) password: PasswordDigest,
    /// Session lifetime (also cookie Max-Age).
    pub session_ttl: Duration,
    /// Mark the session cookie `Secure` when served behind TLS.
    pub secure_cookies: bool,
    /// Read-only mode: the console hides write entry points and the server
    /// rejects mutating API calls (admin-session writes return 403).
    pub readonly: bool,
    /// Static bearer tokens accepted by the console JSON endpoints (same
    /// semantics as `[http] api_tokens` on the control-plane API).
    pub api_tokens: Vec<String>,
    /// Prefix where HLS live playlists are served, e.g. `/hls`.
    pub hls_prefix: String,
    /// Prefix where LL-HLS live playlists are served, e.g. `/llhls`.
    pub ll_hls_prefix: String,
    /// Public RTMP base used for ingest hints, e.g. `rtmp://host:1935`.
    pub rtmp_base: Option<String>,
    /// Public RTSP base used for playback hints, e.g. `rtsp://host:8554`.
    pub rtsp_base: Option<String>,
    pub(crate) vod: Option<Arc<rtflow_hls::vod::HlsVodManager>>,
    pub(crate) control: Option<Arc<dyn ControlPlane>>,
    /// ICE servers (STUN/TURN) advertised to browser previews so
    /// WebRTC playback works across NAT when TURN is configured.
    pub ice_servers: Vec<IceServer>,
}

/// One ICE server entry for browser `RTCPeerConnection` setup.
#[derive(Clone, Debug, Default)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

/// Optional control plane exposed by the admin console: audit
/// history and synthetic test-source jobs.
///
/// The console renders the data and forwards operator intent; the
/// application (`rtflow-server`) owns persistence, policy and
/// audit. Values are JSON so this crate does not depend on the
/// application types. Path/key/proxy/recording management lives
/// in the server crate own /admin/api/v1 handlers, not here.
pub trait ControlPlane: Send + Sync + 'static {
    /// Capability labels shown by the console's build-features panel.
    /// Host applications override this with the capability set they actually
    /// compile in; the default matches a minimal admin + hls host.
    fn features(&self) -> Vec<&'static str> {
        vec!["admin", "hls"]
    }

    /// Recent control-plane/auth audit events, newest first.
    fn audit_query(
        &self,
        limit: usize,
        offset: usize,
        _text: Option<&str>,
        _kind: Option<&str>,
        _category: Option<&str>,
    ) -> serde_json::Value {
        serde_json::json!({ "events": [], "total": 0, "limit": limit, "offset": offset })
    }

    /// Synthetic test-source status. Implementations that do not support
    /// testing return the disabled view.
    fn testing(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": false,
            "ffmpeg": {
                "available": false,
                "version": null,
                "error": "testing is not supported by this build"
            },
            "max_jobs": 0,
            "default_duration_secs": 0,
            "max_duration_secs": 0,
            "jobs": []
        })
    }
    fn start_test(&self, _body: serde_json::Value) -> Result<serde_json::Value, String> {
        Err("testing is not supported by this build".into())
    }
    fn stop_test(&self, _id: &str) -> Result<(), String> {
        Err("testing is not supported by this build".into())
    }
}

impl AdminConfig {
    /// Create a config with a salted password digest. The plaintext password
    /// is not retained in the config.
    pub fn new(username: impl Into<String>, password: &str) -> rtflow_core::error::Result<Self> {
        let base_path = "/admin".to_owned();
        let config = Self {
            base_path,
            title: "rtflow 管理控制台".to_owned(),
            username: username.into(),
            password: PasswordDigest::new(password)?,
            session_ttl: Duration::from_secs(8 * 60 * 60),
            secure_cookies: false,
            readonly: false,
            api_tokens: Vec::new(),
            hls_prefix: "/hls".to_owned(),
            ll_hls_prefix: "/llhls".to_owned(),
            rtmp_base: None,
            rtsp_base: None,
            vod: None,
            control: None,
            ice_servers: Vec::new(),
        };
        config.validate()?;
        Ok(config)
    }

    pub fn with_base_path(
        mut self,
        base_path: impl Into<String>,
    ) -> rtflow_core::error::Result<Self> {
        self.base_path = base_path.into();
        self.validate()?;
        Ok(self)
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    pub fn with_readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    pub fn with_api_tokens(mut self, tokens: Vec<String>) -> Self {
        self.api_tokens = tokens;
        self
    }

    pub fn with_secure_cookies(mut self, secure: bool) -> Self {
        self.secure_cookies = secure;
        self
    }

    pub fn with_hls_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.hls_prefix = prefix.into();
        self
    }

    pub fn with_ll_hls_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.ll_hls_prefix = prefix.into();
        self
    }

    pub fn with_rtsp_base(mut self, base: impl Into<String>) -> Self {
        self.rtsp_base = Some(base.into());
        self
    }

    pub fn with_rtmp_base(mut self, base: impl Into<String>) -> Self {
        self.rtmp_base = Some(base.into());
        self
    }
    pub fn with_ice_servers(mut self, ice_servers: Vec<IceServer>) -> Self {
        self.ice_servers = ice_servers;
        self
    }

    pub fn with_vod(mut self, vod: Arc<rtflow_hls::vod::HlsVodManager>) -> Self {
        self.vod = Some(vod);
        self
    }

    /// Enable the path/key/recording control pages and API.
    pub fn with_control(mut self, control: Arc<dyn ControlPlane>) -> Self {
        self.control = Some(control);
        self
    }

    fn validate(&self) -> rtflow_core::error::Result<()> {
        if !self.base_path.starts_with('/') || self.base_path.ends_with('/') {
            return Err(rtflow_core::error::Error::InvalidConfig(
                "admin base_path must start with '/' and have no trailing '/'".into(),
            ));
        }
        if !self
            .base_path
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '_' | '.'))
        {
            return Err(rtflow_core::error::Error::InvalidConfig(
                "admin base_path contains unsupported characters".into(),
            ));
        }
        if self.username.is_empty() {
            return Err(rtflow_core::error::Error::InvalidConfig(
                "admin username is empty".into(),
            ));
        }
        if self.session_ttl.is_zero() {
            return Err(rtflow_core::error::Error::InvalidConfig(
                "admin session_ttl is zero".into(),
            ));
        }
        Ok(())
    }
}

pub(crate) struct AdminState {
    pub(crate) config: AdminConfig,
    pub(crate) mounts: Arc<MountRegistry>,
    pub(crate) sessions: Sessions,
    pub(crate) started: Instant,
}

/// One console HTTP route returned by [`Admin::routes`].
#[derive(Clone)]
pub struct AdminRoute {
    pub method: Method,
    pub path: String,
    pub handler: Handler,
}

/// Admin console handle. Register it on an [`rtflow_http::HttpServer`].
pub struct Admin {
    state: Arc<AdminState>,
}

impl Admin {
    pub fn new(
        config: AdminConfig,
        mounts: Arc<MountRegistry>,
    ) -> rtflow_core::error::Result<Self> {
        config.validate()?;
        Ok(Self {
            state: Arc::new(AdminState {
                sessions: Sessions::new(config.session_ttl),
                config,
                mounts,
                started: Instant::now(),
            }),
        })
    }

    /// Complete console route table (SPA, login/session/views and the final
    /// `GET {base}/*` fallback) in mounting order.
    pub fn routes(&self) -> Vec<AdminRoute> {
        api::routes(self.state.clone())
    }

    /// Register the login page, SPA assets and JSON API.
    pub async fn register(&self, http: &rtflow_http::HttpServer) {
        for route in self.routes() {
            http.add_route(route.method, &route.path, route.handler)
                .await;
        }
    }

    pub fn config(&self) -> &AdminConfig {
        &self.state.config
    }

    /// True when the request carries a valid console session cookie.
    ///
    /// Applications that mount their own API on the same HTTP server can use
    /// this to accept the browser session alongside other credentials.
    pub fn is_authenticated(&self, request: &rtflow_http::HttpRequest) -> bool {
        api::session_valid(&self.state, request)
    }

    /// CSRF token bound to the caller's session cookie, when the
    /// request carries a valid admin session. Server-side write
    /// handlers use this to require the token on cookie-
    /// authenticated mutations.
    pub fn csrf_for_request(&self, request: &rtflow_http::HttpRequest) -> Option<String> {
        api::session_csrf(&self.state, request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_cover_console_api_and_spa_fallback_last() {
        let admin = Admin::new(
            AdminConfig::new("admin", "secret").unwrap(),
            Arc::new(MountRegistry::new(4)),
        )
        .unwrap();
        let routes = admin.routes();
        assert_eq!(routes.first().map(|r| r.path.as_str()), Some("/admin"));
        assert_eq!(
            routes.last().map(|r| (r.method.clone(), r.path.as_str())),
            Some((Method::Get, "/admin/*"))
        );
        for expected in [
            "/admin/api/v1/login",
            "/admin/api/v1/session",
            "/admin/api/v1/overview",
            "/admin/api/v1/streams",
            "/admin/api/v1/system",
            "/admin/api/v1/testing",
            "/admin/api/v1/audit",
        ] {
            assert!(
                routes.iter().any(|route| route.path == expected),
                "missing route {expected}"
            );
        }
    }
}
