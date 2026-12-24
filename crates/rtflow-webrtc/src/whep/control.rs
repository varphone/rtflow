//! WHEP PATCH / DELETE / OPTIONS：trickle ICE 更新、会话回收、CORS 预检。

use std::sync::Arc;

use webrtc::peer_connection::RTCSessionDescription;

use crate::session::SessionRegistry;
use crate::transport::{
    GATHER_TIMEOUT, append_candidates, ice_credentials_changed, wait_for_gathering,
};
use rtflow_core::error::{Error, Result};
use rtflow_http::ResponseWriter;

use super::sdp::rewrite_h264_profile_level_id;
use super::{respond_plain, session_id_from_path};

/// Handle WHEP PATCH: add trickled ICE candidates to a session.
pub async fn handle_whep_patch(
    req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
    body: &[u8],
    sessions: Arc<SessionRegistry>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    let Some(id) = session_id_from_path(&req.path) else {
        return respond_plain(writer, 400, "missing session id").await;
    };
    if let Some(expected) = req.header("if-match")
        && expected.trim_matches('"') != id
    {
        return respond_plain(writer, 412, "etag mismatch").await;
    }
    let Some(session) = sessions.get_session(&id).await else {
        return respond_plain(writer, 404, "session not found").await;
    };
    let (pc, pc_state, h264_profile_level, data_channels) = {
        let s = session.read().await;
        let Some(pc) = s.pc.clone() else {
            return respond_plain(writer, 409, "session has no peer connection").await;
        };
        (
            pc,
            s.pc_state.clone(),
            s.h264_profile_level_id.clone(),
            s.data_channels.clone(),
        )
    };
    // **按 Content-Type 区分**，不能靠"body 里有没有 m="：RFC 8840 的 trickle sdpfrag
    // 本身就带 m= 段，用嗅探会把合法的候选 PATCH 当成完整 offer 送进重协商（缺 v=/o=），
    // 客户端只拿到 400。
    let ctype = req
        .header("content-type")
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_sdpfrag = ctype.starts_with("application/trickle-ice-sdpfrag");
    let is_full_sdp = ctype.starts_with("application/sdp");
    if !is_sdpfrag && !is_full_sdp {
        return respond_plain(
            writer,
            415,
            "Content-Type must be application/sdp or application/trickle-ice-sdpfrag",
        )
        .await;
    }
    let text = String::from_utf8_lossy(body);
    if is_full_sdp {
        let old_remote = pc
            .remote_description()
            .await
            .map(|description| description.sdp);
        let ice_restart = old_remote
            .as_deref()
            .is_some_and(|old| ice_credentials_changed(old, &text));
        if ice_restart && let Some(pc_state) = &pc_state {
            pc_state.candidates.write().await.clear();
            pc_state
                .gathered
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
        let remote = RTCSessionDescription::offer(text.to_string())
            .map_err(|e| Error::Http(format!("WHEP: PATCH invalid offer: {e}")))?;
        if let Err(e) = pc.set_remote_description(remote).await {
            return respond_plain(writer, 400, &format!("set_remote_description: {e}")).await;
        }
        for candidate in crate::transport::candidates_from_sdp(&text) {
            let _ = pc.add_ice_candidate(candidate).await;
        }
        data_channels.create_server_channels(&pc, &text).await;
        let answer = match pc.create_answer(None).await {
            Ok(answer) => answer,
            Err(e) => return respond_plain(writer, 500, &format!("create_answer: {e}")).await,
        };
        if let Err(e) = pc.set_local_description(answer.clone()).await {
            return respond_plain(writer, 500, &format!("set_local_description: {e}")).await;
        }
        if ice_restart && let Some(pc_state) = &pc_state {
            wait_for_gathering(pc_state, GATHER_TIMEOUT).await;
        }
        let sdp = match &pc_state {
            Some(pc_state) => {
                let candidates = pc_state.candidates.read().await;
                append_candidates(&answer.sdp, &candidates)
            }
            None => answer.sdp,
        };
        let sdp = match &h264_profile_level {
            Some(profile) => rewrite_h264_profile_level_id(&sdp, profile),
            None => sdp,
        };
        let length = sdp.len().to_string();
        session.write().await.touch();
        let mut writer = writer;
        writer
            .write_headers(
                200,
                &[
                    ("Content-Type", "application/sdp"),
                    ("Content-Length", &length),
                    ("Access-Control-Allow-Origin", "*"),
                    ("Cache-Control", "no-store"),
                ],
            )
            .await?;
        writer.write_raw(sdp.as_bytes()).await?;
        writer.flush().await?;
        return Ok(writer);
    }
    for candidate in crate::transport::candidates_from_sdp(&text) {
        if let Err(e) = pc.add_ice_candidate(candidate).await {
            tracing::debug!("WHEP: PATCH add_ice_candidate failed: {e}");
        }
    }
    session.write().await.touch();
    let mut writer = writer;
    writer
        .write_headers(
            204,
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("Content-Length", "0"),
                ("Cache-Control", "no-store"),
            ],
        )
        .await?;
    Ok(writer)
}

/// Handle WHEP DELETE: release the session.
pub async fn handle_whep_delete(
    req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
    sessions: Arc<SessionRegistry>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    if let Some(id) = session_id_from_path(&req.path) {
        if let Some(expected) = req.header("if-match")
            && expected.trim_matches('"') != id
        {
            return respond_plain(writer, 412, "etag mismatch").await;
        }
        // 客户端用 Location 里的会话 URL 删除时，删不到就是 404（WHEP 语义，
        // 也让「会话已超时被回收」和「删成功」区分得开；挂载路径上的 DELETE
        // 没有会话 id，仍按幂等处理返回 200）。
        if sessions.remove_session(&id).await.is_none() {
            return respond_plain(writer, 404, "session not found").await;
        }
    }
    let mut writer = writer;
    writer.write_body(200, "text/plain", b"ok").await?;
    Ok(writer)
}

/// Handle WHEP OPTIONS (CORS preflight).
pub async fn handle_whep_options(
    _req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    let mut writer = writer;
    writer
        .write_headers(
            204,
            &[
                ("Access-Control-Allow-Origin", "*"),
                (
                    "Access-Control-Allow-Methods",
                    "POST, PATCH, DELETE, OPTIONS",
                ),
                (
                    "Access-Control-Allow-Headers",
                    "Content-Type, If-Match, Authorization",
                ),
                ("Access-Control-Expose-Headers", "Location, ETag, Link"),
                ("Access-Control-Max-Age", "86400"),
                ("Content-Length", "0"),
            ],
        )
        .await?;
    Ok(writer)
}
