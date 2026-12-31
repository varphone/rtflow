use super::*;

pub(super) fn audit(state: &ApiState, event: AuditEvent) {
    if let Some(log) = &state.audit {
        log.record(&event);
    }
}

pub(super) fn api_json<F, Fut>(state: Arc<ApiState>, handler: F) -> Handler
where
    F: Fn(Arc<ApiState>, HttpRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<serde_json::Value, (u16, String)>> + Send + 'static,
{
    let handler = Arc::new(handler);
    Arc::new(move |req, writer| {
        let state = state.clone();
        let handler = handler.clone();
        Box::pin(async move {
            if !api_authorized(&state, &req) {
                return write_api_error(writer, 401, "unauthorized").await;
            }
            match handler(state, req).await {
                Ok(value) => write_api_json(writer, 200, &value).await,
                Err((status, message)) => write_api_error(writer, status, &message).await,
            }
        })
    })
}

pub(super) fn api_open_json<F, Fut>(state: Arc<ApiState>, handler: F) -> Handler
where
    F: Fn(Arc<ApiState>, HttpRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<serde_json::Value, (u16, String)>> + Send + 'static,
{
    let handler = Arc::new(handler);
    Arc::new(move |req, writer| {
        let state = state.clone();
        let handler = handler.clone();
        Box::pin(async move {
            match handler(state, req).await {
                Ok(value) => write_api_json(writer, 200, &value).await,
                Err((status, message)) => write_api_error(writer, status, &message).await,
            }
        })
    })
}

pub(super) fn api_public_json<F, Fut>(state: Arc<ApiState>, handler: F) -> Handler
where
    F: Fn(Arc<ApiState>, HttpRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<serde_json::Value, (u16, String)>> + Send + 'static,
{
    let handler = Arc::new(handler);
    Arc::new(move |req, writer| {
        let state = state.clone();
        let handler = handler.clone();
        Box::pin(async move {
            if !public_authorized(&state, &req) {
                return write_api_error(writer, 401, "unauthorized").await;
            }
            match handler(state, req).await {
                Ok(value) => write_api_json(writer, 200, &value).await,
                Err((status, message)) => write_api_error(writer, status, &message).await,
            }
        })
    })
}

pub(super) fn public_authorized(state: &ApiState, req: &HttpRequest) -> bool {
    if api_authorized(state, req) {
        return true;
    }
    if state.config.discovery.public {
        if let Some(token) = state.config.discovery.token.as_deref() {
            return request_token(req)
                .is_some_and(|provided| provided.as_bytes().ct_eq(token.as_bytes()).into());
        }
        return true;
    }
    if let Some(token) = state.config.discovery.token.as_deref() {
        return request_token(req)
            .is_some_and(|provided| provided.as_bytes().ct_eq(token.as_bytes()).into());
    }
    false
}

pub(super) fn request_token(req: &HttpRequest) -> Option<&str> {
    if let Some(header) = req.header("authorization")
        && let Some(token) = header.strip_prefix("Bearer ")
    {
        return Some(token.trim());
    }
    req.query.get("token").map(String::as_str)
}

pub(super) fn api_write<F, Fut>(state: Arc<ApiState>, handler: F) -> Handler
where
    F: Fn(Arc<ApiState>, HttpRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<serde_json::Value, (u16, String)>> + Send + 'static,
{
    let handler = Arc::new(handler);
    Arc::new(move |req, writer| {
        let state = state.clone();
        let handler = handler.clone();
        Box::pin(async move {
            if !api_authorized(&state, &req) {
                return write_api_error(writer, 401, "unauthorized").await;
            }
            // Read-only mode rejects every mutating call server-side,
            // regardless of how the caller authenticated.
            if state.config.http.readonly && !matches!(req.method, Method::Get | Method::Head) {
                return write_api_error_code(writer, 403, "readonly", "只读模式").await;
            }
            // CSRF: cookie-session authentication is ambient, so
            // mutating requests carrying the admin session cookie
            // must present the per-session token. Bearer/basic/API
            // token callers are not ambient credentials and skip
            // this (SameSite=Strict remains as a second layer).
            if !matches!(req.method, Method::Get | Method::Head)
                && let Some(admin) = &state.admin
                && admin.is_authenticated(&req)
            {
                let csrf_ok = admin
                    .csrf_for_request(&req)
                    .zip(req.header("x-csrf-token"))
                    .is_some_and(|(expected, provided)| {
                        provided.as_bytes().ct_eq(expected.as_bytes()).into()
                    });
                if !csrf_ok {
                    return write_api_error_code(writer, 403, "csrf", "CSRF 校验失败").await;
                }
            }
            // Idempotent retries: a POST with the same Idempotency-Key returns
            // the first response instead of creating a second resource.
            let key = req
                .header("idempotency-key")
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            let cached = key.as_ref().and_then(|key| {
                let cache = state
                    .idempotency
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache
                    .get(key)
                    .cloned()
                    .filter(|(stored, _, _)| stored.elapsed() < std::time::Duration::from_secs(600))
            });
            if let Some((_, status, value)) = cached {
                return write_api_json(writer, status, &value).await;
            }
            match handler(state.clone(), req).await {
                Ok(value) => {
                    if let Some(key) = key {
                        let mut cache = state
                            .idempotency
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        cache.retain(|_, (at, _, _)| {
                            at.elapsed() < std::time::Duration::from_secs(600)
                        });
                        cache.insert(key, (std::time::Instant::now(), 200, value.clone()));
                        drop(cache);
                    }
                    write_api_json(writer, 200, &value).await
                }
                Err((status, message)) => write_api_error(writer, status, &message).await,
            }
        })
    })
}

pub(super) fn api_authorized(state: &ApiState, req: &HttpRequest) -> bool {
    let config = &state.config;
    // Browser session from the console login.
    if let Some(admin) = &state.admin
        && admin.is_authenticated(req)
    {
        return true;
    }
    // Static API token: `Authorization: Bearer ...` or `?token=`.
    if !config.http.api_tokens.is_empty() {
        let provided = req
            .header("authorization")
            .and_then(|header| header.strip_prefix("Bearer ").map(str::trim))
            .or_else(|| req.query.get("token").map(String::as_str));
        if let Some(provided) = provided
            && config
                .http
                .api_tokens
                .iter()
                .any(|token| provided.as_bytes().ct_eq(token.as_bytes()).into())
        {
            return true;
        }
    }
    if config.http.admin_password.is_empty() {
        return false;
    }
    let Some(header) = req.header("authorization") else {
        return false;
    };
    let Some(encoded) = header.strip_prefix("Basic ") else {
        return false;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded.trim()) else {
        return false;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return false;
    };
    let Some((username, password)) = text.split_once(':') else {
        return false;
    };
    username
        .as_bytes()
        .ct_eq(config.http.admin_username.as_bytes())
        .into()
        && password
            .as_bytes()
            .ct_eq(config.http.admin_password.as_bytes())
            .into()
}

pub(super) async fn write_api_json<W: tokio::io::AsyncWrite + Unpin>(
    mut writer: ResponseWriter<W>,
    status: u16,
    value: &serde_json::Value,
) -> rtflow::Result<ResponseWriter<W>> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{\"error\":\"serialize\"}".to_vec());
    let length = body.len().to_string();
    writer
        .write_headers(
            status,
            &[
                ("Content-Type", "application/json"),
                ("Content-Length", length.as_str()),
                ("Cache-Control", "no-store"),
                ("Connection", "close"),
            ],
        )
        .await?;
    writer.write_raw(&body).await?;
    writer.flush().await?;
    Ok(writer)
}

pub(super) async fn write_api_error<W: tokio::io::AsyncWrite + Unpin>(
    writer: ResponseWriter<W>,
    status: u16,
    message: &str,
) -> rtflow::Result<ResponseWriter<W>> {
    write_api_error_code(writer, status, error_code_for_status(status), message).await
}

/// Stable machine-readable error code for a status, used when a handler
/// does not have a more specific code.
fn error_code_for_status(status: u16) -> &'static str {
    match status {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "payload_too_large",
        415 => "unsupported_media_type",
        422 => "unprocessable_entity",
        429 => "rate_limited",
        500 => "internal_error",
        502 => "bad_gateway",
        503 => "unavailable",
        504 => "gateway_timeout",
        _ => "error",
    }
}

pub(super) async fn write_api_error_code<W: tokio::io::AsyncWrite + Unpin>(
    writer: ResponseWriter<W>,
    status: u16,
    code: &str,
    message: &str,
) -> rtflow::Result<ResponseWriter<W>> {
    write_api_json(writer, status, &json!({"error": message, "code": code})).await
}
