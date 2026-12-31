//! JSON API, authentication and SPA asset handlers.
mod testing;
mod views;

use super::{
    AdminRoute, AdminState,
    auth::{clear_cookie, constant_time_eq, session_cookie},
};
use base64::Engine as _;
use login::login_handler;
use rtflow_http::{Handler, HttpRequest, Method, ResponseWriter};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use testing::{testing_handler, testing_start_handler, testing_stop_handler};
use views::{Overview, streams, vods};

const COOKIE: &str = "rtflow_admin";
mod assets;
mod audit;
mod login;

struct Auth {
    token: String,
    csrf: String,
}

/// Validate the console session cookie (used by host applications).
pub(super) fn session_valid(state: &AdminState, req: &HttpRequest) -> bool {
    auth(state, req).is_some()
}

pub(super) fn session_csrf(state: &AdminState, req: &HttpRequest) -> Option<String> {
    auth(state, req).map(|auth| auth.csrf)
}

fn auth(state: &AdminState, req: &HttpRequest) -> Option<Auth> {
    let token = session_cookie(req, COOKIE)?;
    let csrf = state.sessions.get(&token)?;
    Some(Auth { token, csrf })
}

/// How a caller proved its identity. Console sessions are ambient browser
/// credentials (CSRF applies to writes); API tokens and Basic auth are
/// explicit credentials like the control-plane endpoints accept.
enum Principal {
    Session(Auth),
    Api,
}

async fn authorize(state: &AdminState, req: &HttpRequest) -> Option<Principal> {
    if let Some(auth) = auth(state, req) {
        return Some(Principal::Session(auth));
    }
    if let Some(provided) = req
        .header("authorization")
        .and_then(|header| header.strip_prefix("Bearer ").map(str::trim))
        .or_else(|| req.query.get("token").map(String::as_str))
        && state
            .config
            .api_tokens
            .iter()
            .any(|token| constant_time_eq(provided, token))
    {
        return Some(Principal::Api);
    }
    let header = req.header("authorization")?;
    let encoded = header.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (username, password) = text.split_once(':')?;
    if !constant_time_eq(username, &state.config.username) {
        return None;
    }
    let verified = state
        .config
        .password
        .verify_login(req.peer, &state.config.username, password)
        .await;
    verified.then_some(Principal::Api)
}

fn error_body(code: &str, message: &str) -> serde_json::Value {
    json!({"error": message, "code": code})
}

async fn respond_json<W: tokio::io::AsyncWrite + Unpin>(
    mut writer: ResponseWriter<W>,
    status: u16,
    value: &impl Serialize,
    cookie: Option<String>,
) -> rtflow_core::error::Result<ResponseWriter<W>> {
    let body = serde_json::to_vec(value)
        .map_err(|error| rtflow_core::error::Error::Http(format!("admin json: {error}")))?;
    let length = body.len().to_string();
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Content-Length", length.as_str()),
        ("Cache-Control", "no-store"),
        ("Connection", "close"),
    ];
    if let Some(cookie) = cookie.as_deref() {
        headers.push(("Set-Cookie", cookie));
    }
    writer.write_headers(status, &headers).await?;
    writer.write_raw(&body).await?;
    writer.flush().await?;
    Ok(writer)
}

async fn unauthorized<W: tokio::io::AsyncWrite + Unpin>(
    writer: ResponseWriter<W>,
) -> rtflow_core::error::Result<ResponseWriter<W>> {
    respond_json(writer, 401, &error_body("unauthorized", "请先登录"), None).await
}

async fn forbidden<W: tokio::io::AsyncWrite + Unpin>(
    writer: ResponseWriter<W>,
    code: &str,
    message: &str,
) -> rtflow_core::error::Result<ResponseWriter<W>> {
    respond_json(writer, 403, &error_body(code, message), None).await
}

#[derive(Serialize)]
struct SessionView {
    authenticated: bool,
    title: String,
    username: String,
    csrf: String,
    readonly: bool,
    version: &'static str,
    features: Vec<&'static str>,
}

/// Capability labels reported to the SPA. The host's `ControlPlane` knows
/// which protocols were compiled; without a control plane the console can
/// only advertise its own console + HLS panel support.
fn features(state: &AdminState) -> Vec<&'static str> {
    state
        .config
        .control
        .as_ref()
        .map_or_else(|| vec!["admin", "hls"], |control| control.features())
}

fn session_view(state: &AdminState, auth: Option<&Auth>) -> SessionView {
    SessionView {
        authenticated: auth.is_some(),
        title: state.config.title.clone(),
        username: if auth.is_some() {
            state.config.username.clone()
        } else {
            String::new()
        },
        csrf: auth.map(|auth| auth.csrf.clone()).unwrap_or_default(),
        readonly: state.config.readonly,
        version: env!("CARGO_PKG_VERSION"),
        features: features(state),
    }
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn index_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |_req, mut writer: ResponseWriter<_>| {
        let body = assets::INDEX_HTML
            .replace("__BASE__", &state.config.base_path)
            .replace("__TITLE__", &html_escape(&state.config.title));
        Box::pin(async move {
            let length = body.len().to_string();
            writer
                .write_headers(
                    200,
                    &[
                        ("Content-Type", "text/html; charset=utf-8"),
                        ("Content-Length", length.as_str()),
                        ("Cache-Control", "no-store"),
                        ("X-Content-Type-Options", "nosniff"),
                        ("X-Frame-Options", "DENY"),
                        ("Referrer-Policy", "no-referrer"),
                        ("Content-Security-Policy", "frame-ancestors 'none'"),
                        ("Connection", "close"),
                    ],
                )
                .await?;
            writer.write_raw(body.as_bytes()).await?;
            writer.flush().await?;
            Ok(writer)
        })
    })
}

fn session_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |req, writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            let auth = auth(&state, &req);
            let view = session_view(&state, auth.as_ref());
            respond_json(writer, 200, &view, None).await
        })
    })
}

fn logout_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |req, writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            if let Some(auth) = auth(&state, &req) {
                state.sessions.remove(&auth.token);
            }
            let clear = clear_cookie(COOKIE, &state.config.base_path);
            respond_json(writer, 200, &json!({"ok":true}), Some(clear)).await
        })
    })
}

fn streams_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |req, writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            if authorize(&state, &req).await.is_none() {
                return unauthorized(writer).await;
            }
            let mut items = streams(&state);
            if let Some(path) = req.query.get("path") {
                items.retain(|item| &item.path == path);
            }
            if let Some(q) = req.query.get("q").filter(|q| !q.is_empty()) {
                let needle = q.to_lowercase();
                items.retain(|item| {
                    item.name.to_lowercase().contains(&needle)
                        || item.path.to_lowercase().contains(&needle)
                        || item
                            .video
                            .as_ref()
                            .is_some_and(|video| video.codec.to_lowercase().contains(&needle))
                });
            }
            match req.query.get("status").map(String::as_str) {
                Some("live") => items.retain(|item| item.publisher),
                Some("idle") => items.retain(|item| !item.publisher),
                _ => {}
            }
            match req.query.get("sort").map(String::as_str) {
                Some("status") => items.sort_by_key(|item| !item.publisher),
                Some("subscribers") => items.sort_by_key(|item| item.subscribers),
                Some("frames") => items.sort_by_key(|item| item.accepted_frames),
                _ => items.sort_by(|left, right| {
                    left.name.to_lowercase().cmp(&right.name.to_lowercase())
                }),
            }
            if req.query.get("dir").is_some_and(|dir| dir == "-1") {
                items.reverse();
            }
            let live_total = items.iter().filter(|item| item.publisher).count();
            let total = items.len();
            if let Some(raw_limit) = req.query.get("limit") {
                let limit = raw_limit.parse::<usize>().unwrap_or(50).clamp(1, 1000);
                let offset = req
                    .query
                    .get("offset")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                let window: Vec<_> = items.into_iter().skip(offset).take(limit).collect();
                respond_json(
                    writer,
                    200,
                    &json!({"items":window,"total":total,"live_total":live_total,"limit":limit,"offset":offset}),
                    None,
                )
                .await
            } else {
                respond_json(
                    writer,
                    200,
                    &json!({"items":items,"total":total,"live_total":live_total}),
                    None,
                )
                .await
            }
        })
    })
}

fn overview_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |req, writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            if authorize(&state, &req).await.is_none() {
                return unauthorized(writer).await;
            }
            let items = streams(&state);
            let overview = Overview {
                uptime_seconds: state.started.elapsed().as_secs(),
                mounts: items.len(),
                publishers: items.iter().filter(|item| item.publisher).count(),
                subscribers: items.iter().map(|item| item.subscribers).sum(),
                accepted_frames: items.iter().map(|item| item.accepted_frames).sum(),
                dropped_frames: items.iter().map(|item| item.dropped_frames).sum(),
                rtp_packets: items.iter().map(|item| item.rtp_packets).sum(),
                rtp_octets: items.iter().map(|item| item.rtp_octets).sum(),
                vods: vods(&state).await.len(),
            };
            respond_json(writer, 200, &overview, None).await
        })
    })
}

fn system_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |req, writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move {
            if authorize(&state, &req).await.is_none() {
                return unauthorized(writer).await;
            }
            let body = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "title": state.config.title,
                "readonly": state.config.readonly,
                "uptime_seconds": state.started.elapsed().as_secs(),
                "features": features(&state),
                "mounts": state.mounts.paths().len(),
                "base_path": state.config.base_path,
                "hls_prefix": state.config.hls_prefix,
                "rtmp_base": state.config.rtmp_base,
                "rtsp_base": state.config.rtsp_base,
            });
            respond_json(writer, 200, &body, None).await
        })
    })
}

fn control(state: &AdminState) -> Option<&Arc<dyn super::ControlPlane>> {
    state.config.control.as_ref()
}

fn csrf_token_matches(req: &HttpRequest, auth: &Auth) -> bool {
    req.header("x-csrf-token")
        .is_some_and(|value| constant_time_eq(value, &auth.csrf))
}

pub(super) fn routes(state: Arc<AdminState>) -> Vec<AdminRoute> {
    let base = state.config.base_path.clone();
    let mut routes = Vec::new();
    let index = index_handler(state.clone());
    routes.push(AdminRoute {
        method: Method::Get,
        path: base.clone(),
        handler: index.clone(),
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/"),
        handler: index,
    });

    for asset in assets::ASSETS {
        routes.push(AdminRoute {
            method: Method::Get,
            path: format!("{base}/assets/{}", asset.path),
            handler: assets::handler(asset.bytes, asset.content_type, "no-cache"),
        });
    }
    routes.push(AdminRoute {
        method: Method::Post,
        path: format!("{base}/api/v1/login"),
        handler: login_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Post,
        path: format!("{base}/api/v1/logout"),
        handler: logout_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/api/v1/session"),
        handler: session_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/api/v1/overview"),
        handler: overview_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/api/v1/streams"),
        handler: streams_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/api/v1/system"),
        handler: system_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/api/v1/testing"),
        handler: testing_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Post,
        path: format!("{base}/api/v1/testing/start"),
        handler: testing_start_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Post,
        path: format!("{base}/api/v1/testing/stop"),
        handler: testing_stop_handler(state.clone()),
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/api/v1/audit"),
        handler: audit::audit_handler(state.clone()),
    });

    // SPA fallback. Unknown /api routes stay JSON 404 instead of returning
    // index.html (which would make client-side debugging misleading).
    let fallback_state = state.clone();
    let fallback: Handler = Arc::new(move |req, mut writer: ResponseWriter<_>| {
        let state = fallback_state.clone();
        Box::pin(async move {
            if req
                .path
                .starts_with(&format!("{}/api/", state.config.base_path))
                || req
                    .path
                    .starts_with(&format!("{}/assets/", state.config.base_path))
            {
                let body = "{\"error\":\"接口不存在\",\"code\":\"not_found\"}".as_bytes();
                let length = body.len().to_string();
                writer
                    .write_headers(
                        404,
                        &[
                            ("Content-Type", "application/json"),
                            ("Content-Length", length.as_str()),
                            ("Connection", "close"),
                        ],
                    )
                    .await?;
                writer.write_raw(body).await?;
                return Ok(writer);
            }
            let body = assets::INDEX_HTML
                .replace("__BASE__", &state.config.base_path)
                .replace("__TITLE__", &html_escape(&state.config.title));
            let length = body.len().to_string();
            writer
                .write_headers(
                    200,
                    &[
                        ("Content-Type", "text/html; charset=utf-8"),
                        ("Content-Length", length.as_str()),
                        ("Cache-Control", "no-store"),
                        ("X-Content-Type-Options", "nosniff"),
                        ("X-Frame-Options", "DENY"),
                        ("Referrer-Policy", "no-referrer"),
                        ("Content-Security-Policy", "frame-ancestors 'none'"),
                        ("Connection", "close"),
                    ],
                )
                .await?;
            writer.write_raw(body.as_bytes()).await?;
            writer.flush().await?;
            Ok(writer)
        })
    });
    routes.push(AdminRoute {
        method: Method::Get,
        path: format!("{base}/*"),
        handler: fallback,
    });
    routes
}
