use super::*;
use rtflow_rtsp::auth::{AccessRole, AuthDecision, AuthRequest};

/// 日志里只留路径、去掉 query（`?token=<很长>`），并截断到 64 字符。
///
/// 认证失败的日志会进 `/api/logs` 和诊断包：把完整 token 打进去等于自己泄露凭据。
fn loggable_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    let mut out: String = path.chars().take(64).collect();
    if out.chars().count() < path.chars().count() {
        out.push('…');
    }
    out
}

pub(crate) async fn authorize_request(
    req: &rtflow_rtsp::Request,
    peer: SocketAddr,
    state: &State,
    already_authed: bool,
    cseq: String,
) -> Option<Response> {
    // 连接级认证：一次通过后本连接后续请求直接放行。
    // 原因：客户端普遍只在 DESCRIBE 的 URL 里带 token，SETUP/PLAY 用的是
    // SDP 里的控制 URL（不带 query），逐个请求重新验 token 会 401。
    if already_authed {
        return None;
    }
    let registered = registered_mount_for_uri(state, &req.uri).await;
    let path = registered
        .as_ref()
        .map(|(path, _)| path.clone())
        .unwrap_or_else(|| uri_path(&req.uri));
    let publisher_mount = registered
        .as_ref()
        .is_some_and(|(_, mount)| matches!(mount.config, MountConfig::Publisher { .. }));
    // Keep the query string for token authentication (`?key=` / `?token=`)
    // without letting it become part of the mount name.
    let auth_path = match req.uri.split_once('?') {
        Some((_, query)) => format!("{path}?{query}"),
        None => path.clone(),
    };
    let role = if matches!(req.method, Method::Announce | Method::Record)
        || (req.method == Method::Setup && publisher_mount)
    {
        AccessRole::Publish
    } else {
        AccessRole::Read
    };
    // token 三种传递方式：query（?token=，已在 auth_path 里）、
    // Authorization: Bearer/Token（由认证器解析）、自定义头 X-Token 等。
    let token_header = req
        .headers
        .get("x-token")
        .or_else(|| req.headers.get("x-auth-token"))
        .or_else(|| req.headers.get("token"))
        .map(String::as_str);
    let decision = state
        .config
        .authenticator
        .authorize(AuthRequest {
            method: req.method,
            path: &auth_path,
            peer_addr: peer,
            role,
            authorization: req.headers.get("authorization").map(String::as_str),
            token: token_header,
        })
        .await;
    if !matches!(decision, AuthDecision::Allow) {
        tracing::warn!(
            method = ?req.method,
            path = %loggable_path(&auth_path),
            role = ?role,
            "RTSP authorization denied"
        );
        emit(
            &state.config.event_sink,
            FrameworkEvent::Security(SecurityEvent::AuthenticationFailed {
                peer,
                mount: Some(MountId::from(path.as_str())),
            }),
        );
        let delay = state.config.security.authentication_failure_delay;
        if delay != std::time::Duration::ZERO {
            // The delay must not outlive the session: server shutdown cancels
            // the session token, so wait on both.
            tokio::select! {
                _ = state.cancel.cancelled() => {}
                _ = tokio::time::sleep(delay) => {}
            }
        }
    }
    match decision {
        AuthDecision::Allow => None,
        AuthDecision::Challenge { realm } => {
            let mut response = simple_response(401, "Unauthorized", cseq);
            response.headers.insert(
                "www-authenticate".into(),
                format!("Basic realm=\"{realm}\""),
            );
            Some(response)
        }
        AuthDecision::DigestChallenge {
            realm,
            nonce,
            stale,
        } => {
            let mut response = simple_response(401, "Unauthorized", cseq);
            let stale = if stale { ", stale=true" } else { "" };
            response.headers.insert(
                "www-authenticate".into(),
                format!(
                    "Digest realm=\"{realm}\", nonce=\"{nonce}\", algorithm=MD5, qop=\"auth\"{stale}"
                ),
            );
            Some(response)
        }
        AuthDecision::Deny => Some(simple_response(403, "Forbidden", cseq)),
    }
}

#[cfg(test)]
mod tests {
    use super::loggable_path;

    #[test]
    fn log_path_drops_query_and_truncates() {
        assert_eq!(
            loggable_path("/Streaming/Channels/101?token=abcdef0123456789"),
            "/Streaming/Channels/101"
        );
        let long = format!("/livestream/{}", "x".repeat(200));
        let logged = loggable_path(&long);
        assert!(logged.chars().count() <= 65, "{logged}");
        assert!(logged.ends_with('…'));
        assert_eq!(logged.chars().count(), 65, "64 字符 + 省略号");
    }
}
