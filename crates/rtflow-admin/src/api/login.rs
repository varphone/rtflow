//! Console login: credential check with a rate-limited, off-runtime verify.
//!
//! The password digest is Argon2id (~30 ms per check), so it runs on the
//! blocking pool and only after the per-peer verification budget allows it.
use super::{COOKIE, respond_json};
use crate::AdminState;
use crate::auth::{constant_time_eq, cookie_header};
use rtflow_http::{Handler, HttpRequest, ResponseWriter};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
}

async fn login_error<W: tokio::io::AsyncWrite + Unpin>(
    writer: ResponseWriter<W>,
    status: u16,
    code: &str,
    message: &str,
) -> rtflow_core::error::Result<ResponseWriter<W>> {
    let body = json!({"error": code, "message": message});
    respond_json(writer, status, &body, None).await
}

async fn login<W: tokio::io::AsyncWrite + Unpin>(
    state: Arc<AdminState>,
    req: HttpRequest,
    writer: ResponseWriter<W>,
) -> rtflow_core::error::Result<ResponseWriter<W>> {
    let Ok(body) = serde_json::from_slice::<LoginRequest>(&req.body) else {
        tracing::warn!("admin login rejected: malformed JSON body");
        return login_error(writer, 400, "bad_request", "请求格式错误").await;
    };
    let password_ok = constant_time_eq(&body.username, &state.config.username)
        && state
            .config
            .password
            .verify_login(req.peer, &state.config.username, &body.password)
            .await;
    if !password_ok {
        tracing::warn!(username = %body.username, "admin login rejected: invalid credentials");
        return login_error(writer, 401, "invalid_credentials", "用户名或密码错误").await;
    }
    tracing::info!(username = %body.username, "admin login succeeded");
    let (token, csrf) = state.sessions.create()?;
    let cookie = cookie_header(
        COOKIE,
        &token,
        state.config.session_ttl,
        state.config.secure_cookies,
        &state.config.base_path,
    );
    respond_json(writer, 200, &json!({"ok":true,"csrf":csrf}), Some(cookie)).await
}

pub(super) fn login_handler(state: Arc<AdminState>) -> Handler {
    Arc::new(move |req, writer: ResponseWriter<_>| {
        let state = state.clone();
        Box::pin(async move { login(state, req, writer).await })
    })
}
