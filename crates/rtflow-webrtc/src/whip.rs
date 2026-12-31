//! WHIP (WebRTC-HTTP Ingest Protocol) publishing.
//!
//! The browser POSTs an SDP offer for a stream it wants to publish; the
//! server creates a peer connection, answers with the negotiated SDP,
//! and feeds the received RTP (H.264 video, Opus audio) into the mount
//! via the shared depacketizer — the same path as RTSP publishing.

use std::sync::Arc;

use rtc::rtp::packet::Packet as RtpPacket;
use tokio::sync::RwLock;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    PeerConnection, RTCIceServer, RTCIceTransportPolicy, RTCSessionDescription,
};

use super::session::{SessionRegistry, SessionState, SessionType};
use super::transport::{
    GATHER_TIMEOUT, PcHandler, PcState, build_peer_connection, ice_credentials_changed,
    wait_for_gathering,
};
use rtflow_core::error::{Error, Result};
use rtflow_http::ResponseWriter;
use rtflow_media::Codec;
use rtflow_mount::{MountConfig, MountRegistry};
use rtflow_rtp::Depacketizer;

/// WHIP endpoint configuration.
#[derive(Clone, Debug)]
pub struct WhipConfig {
    /// ICE server URLs (STUN/TURN). Empty for LAN host-candidate only.
    pub ice_servers: Vec<String>,
    /// TURN username/credential.
    pub ice_username: String,
    pub ice_credential: String,
    /// `all` or `relay`.
    pub ice_transport_policy: String,
    /// Maximum media tracks accepted for one session.
    pub max_tracks: usize,
    /// Maximum local ICE candidates kept for the answer.
    pub max_ice_candidates: usize,
    /// Local UDP addresses to bind (e.g. `["0.0.0.0:0"]`).
    pub udp_addrs: Vec<String>,
    /// RTP depacketization safety bound: frames larger than this are
    /// rejected instead of buffered (malicious/abnormal publisher).
    pub max_frame_bytes: usize,
}

impl Default for WhipConfig {
    fn default() -> Self {
        Self {
            ice_servers: vec![],
            ice_username: String::new(),
            ice_credential: String::new(),
            ice_transport_policy: "all".into(),
            max_tracks: 2,
            max_ice_candidates: 64,
            udp_addrs: vec!["0.0.0.0:0".to_string()],
            max_frame_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Handle a WHIP POST: browser offer → server answer (201 + SDP), then
/// wire the received RTP into the mount.
pub async fn handle_whip_post(
    req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
    body: &[u8],
    mounts: Arc<MountRegistry>,
    config: &WhipConfig,
    sessions: Arc<SessionRegistry>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    let path = req
        .path
        .trim_end_matches('/')
        .strip_prefix("/whip")
        .unwrap_or(req.path.trim_end_matches('/'))
        .to_string();
    if path.is_empty() || path == "/whip" {
        return respond_plain(writer, 400, "missing stream path").await;
    }

    let offer = std::str::from_utf8(body)
        .map_err(|_| Error::Http("WHIP: offer must be UTF-8 SDP".into()))?;
    if !offer.contains("m=") {
        return respond_plain(writer, 400, "invalid SDP offer").await;
    }
    if !req
        .header("content-type")
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/sdp"))
    {
        return respond_plain(writer, 415, "Content-Type must be application/sdp").await;
    }

    // The target mount is resolved after negotiation below (existing
    // publisher mounts win; otherwise one is created dynamically).

    let session = match sessions
        .create_session(SessionType::Publish, path.clone())
        .await
    {
        Ok(session) => session,
        Err(e) => return respond_plain(writer, 503, &e.to_string()).await,
    };

    let pc_state = PcState::new_with_max(config.max_ice_candidates);
    let data_channels = session.read().await.data_channels.clone();
    let handler = Arc::new(PcHandler::with_data_channels(
        pc_state.clone(),
        data_channels.clone(),
    ));
    let ice_servers = config
        .ice_servers
        .iter()
        .map(|url| RTCIceServer {
            urls: vec![url.clone()],
            username: config.ice_username.clone(),
            credential: config.ice_credential.clone(),
        })
        .collect();
    let ice_policy = if config.ice_transport_policy.eq_ignore_ascii_case("relay") {
        RTCIceTransportPolicy::Relay
    } else {
        RTCIceTransportPolicy::All
    };
    let send_buffer_limit = sessions.data_channel_config().send_buffer_limit;
    let pc = build_peer_connection(
        config.udp_addrs.clone(),
        handler,
        ice_servers,
        ice_policy,
        send_buffer_limit,
    )
    .await?;
    {
        let mut s = session.write().await;
        s.attach(pc.clone(), pc_state.clone());
    }

    let remote = RTCSessionDescription::offer(offer.to_string())
        .map_err(|e| Error::Http(format!("WHIP: invalid offer: {e}")))?;
    if let Err(e) = pc.set_remote_description(remote).await {
        let id = session.read().await.id.clone();
        sessions.remove_session(&id).await;
        return Err(Error::Http(format!("WHIP: set_remote_description: {e}")));
    }
    // webrtc 0.20 does not auto-feed remote candidates found in the SDP
    // into ICE; add them explicitly (non-trickle offers carry them inline).
    for candidate in super::transport::candidates_from_sdp(offer) {
        if let Err(e) = pc.add_ice_candidate(candidate).await {
            tracing::debug!("WHIP: add_ice_candidate failed: {e}");
        }
    }
    // Resolve (or dynamically create) the target mount from the offer SDP:
    // a WHIP client can publish to a fresh path without operator setup.
    let mount = match mounts.get_handle(&path) {
        Some(mount) => mount,
        None => {
            let Some(description) = description_from_whip_offer(offer) else {
                let id = session.read().await.id.clone();
                sessions.remove_session(&id).await;
                return respond_plain(writer, 400, "WHIP: offer has no supported media tracks")
                    .await;
            };
            match mounts.register(
                Arc::from(path.as_str()),
                MountConfig::Publisher {
                    description,
                    allow_replace_after_disconnect: true,
                },
            ) {
                Ok(mount) => mount,
                Err(_) => {
                    if let Some(location) = mounts.publish_steering_target(&path) {
                        let id = session.read().await.id.clone();
                        sessions.remove_session(&id).await;
                        return respond_redirect(writer, &location).await;
                    }
                    mounts
                        .get_handle(&path)
                        .ok_or_else(|| Error::Http("WHIP: mount registration failed".into()))?
                }
            }
        }
    };
    if mount.publisher().is_err() {
        if let Some(location) = mounts.publish_steering_target(&path) {
            let id = session.read().await.id.clone();
            sessions.remove_session(&id).await;
            return respond_redirect(writer, &location).await;
        }
        let id = session.read().await.id.clone();
        sessions.remove_session(&id).await;
        return respond_plain(writer, 409, "WHIP: mount is not a publisher mount").await;
    }
    let _ = mount;
    // Open configured server data channels before the answer is created so the
    // answer carries their SCTP application section.
    data_channels.create_server_channels(&pc, offer).await;

    let answer = match pc.create_answer(None).await {
        Ok(a) => a,
        Err(e) => {
            let id = session.read().await.id.clone();
            sessions.remove_session(&id).await;
            return Err(Error::Http(format!("WHIP: create_answer: {e}")));
        }
    };
    if let Err(e) = pc.set_local_description(answer.clone()).await {
        let id = session.read().await.id.clone();
        sessions.remove_session(&id).await;
        return Err(Error::Http(format!("WHIP: set_local_description: {e}")));
    }

    tokio::time::timeout(GATHER_TIMEOUT, pc_state.gather_done.notified())
        .await
        .ok();
    let answer_sdp = {
        let candidates = pc_state.candidates.read().await;
        super::transport::append_candidates(&answer.sdp, &candidates)
    };

    // Start the ingest loop: remote track RTP → depacketizer → mount.
    spawn_ingest_task(
        &session,
        pc.clone(),
        pc_state.clone(),
        mounts.clone(),
        path.clone(),
        config.max_frame_bytes,
        config.max_tracks,
    )
    .await;

    {
        let mut s = session.write().await;
        s.touch();
    }
    let mut writer = writer;
    let answer_len = answer_sdp.len().to_string();
    let ice_link = super::transport::ice_server_link(
        &config.ice_servers,
        &config.ice_username,
        &config.ice_credential,
    );
    writer
        .write_headers(
            201,
            &[
                (
                    "Location",
                    &format!("/whip{}/{}", path, session.read().await.id),
                ),
                ("Access-Control-Expose-Headers", "Location, ETag, Link"),
                ("Access-Control-Allow-Origin", "*"),
                ("ETag", &format!("\"{}\"", session.read().await.id)),
                ("Cache-Control", "no-store"),
                ("Content-Type", "application/sdp"),
                ("Content-Length", &answer_len),
                ("Link", &ice_link),
            ],
        )
        .await?;
    tracing::info!(mount = %path, "WHIP session established");
    writer.write_raw(answer_sdp.as_bytes()).await?;
    writer.flush().await?;
    Ok(writer)
}

/// The ingest loop: for every remote track (arriving via the PC event
/// handler), read RTP packets, depacketize into access units and push
/// them to the mount publisher.
/// Wait until at least one remote track is available, or cancellation.
///
/// `fetch` is checked first on every wake; `Notify` stores a permit so a track
/// that arrived between the check and the wait is not missed.
async fn wait_for_tracks<F, Fut, T>(
    notify: &tokio::sync::Notify,
    cancel: &tokio_util::sync::CancellationToken,
    mut fetch: F,
) -> Option<Vec<T>>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Vec<T>>,
{
    loop {
        let found = fetch().await;
        if !found.is_empty() {
            return Some(found);
        }
        tokio::select! {
            _ = cancel.cancelled() => return None,
            _ = notify.notified() => {}
        }
    }
}

async fn spawn_ingest_task(
    session: &Arc<RwLock<super::session::WebrtcSession>>,
    pc: Arc<dyn PeerConnection>,
    pc_state: Arc<PcState>,
    mounts: Arc<MountRegistry>,
    mount_path: String,
    max_frame_bytes: usize,
    max_tracks: usize,
) {
    let cancel = session.read().await.cancel.clone();
    let task_session = session.clone();
    let task = tokio::spawn(async move {
        // Wait for the browser to connect, then register a depacketizer
        // per track from the negotiated codec parameters. `on_track` wakes
        // this loop through a Notify (with a stored permit, so a track that
        // arrives before we wait is not missed) instead of polling every 20ms.
        let Some(tracks) = wait_for_tracks(&pc_state.track_notify, &cancel, || {
            let pc = &pc;
            async move {
                let receivers = pc.get_receivers().await;
                receivers
                    .iter()
                    .map(|receiver| receiver.track().clone())
                    .collect()
            }
        })
        .await
        else {
            return;
        };

        let limit = if max_tracks == 0 {
            usize::MAX
        } else {
            max_tracks
        };
        for (track_index, track) in tracks.into_iter().take(limit).enumerate() {
            let cancel = cancel.clone();
            let mounts = mounts.clone();
            let mount_path = mount_path.clone();
            let negotiated = negotiated_codec(&track).await;
            tokio::spawn(async move {
                let Some(mount) = mounts.get_handle(&mount_path) else {
                    tracing::error!("WHIP: mount unavailable for {mount_path}");
                    return;
                };
                let Ok(publisher) = mount.publisher() else {
                    tracing::error!("WHIP: publisher unavailable for {mount_path}");
                    return;
                };
                let mut depacketizers: std::collections::HashMap<u32, Depacketizer> =
                    std::collections::HashMap::new();
                let track_codec: Option<(Codec, u32, Vec<u32>)> = negotiated;
                // Map each layer SSRC to its mount track id through the
                // description's section groups (consecutive tracks sharing
                // one simulcast_id form one offer section; receivers are
                // ordered like sections). Layers without a description
                // slot (static mounts) miss the lookup and are dropped.
                let mut ssrc_to_track: std::collections::HashMap<u32, u32> =
                    std::collections::HashMap::new();
                if let Some((_, _, layer_ssrcs)) = &track_codec {
                    let groups = section_track_groups(&mount.description());
                    if let Some(group) = groups.get(track_index) {
                        for (ssrc, mount_track_id) in layer_ssrcs.iter().zip(group.iter()) {
                            ssrc_to_track.insert(*ssrc, *mount_track_id);
                        }
                    }
                }
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        event = track.poll() => {
                            let Some(event) = event else { break };
                            match event {
                                TrackRemoteEvent::OnRtpPacket(packet) => {
                                    ingest_rtp(
                                        &mut depacketizers,
                                        &track_codec,
                                        &ssrc_to_track,
                                        &publisher,
                                        packet,
                                        max_frame_bytes,
                                    );
                                }
                                TrackRemoteEvent::OnRtcpPacket(_) => {
                                    // SR/RR/PLI handled internally by the
                                    // peer connection; nothing to forward.
                                }
                                TrackRemoteEvent::OnEnded | TrackRemoteEvent::OnError => break,
                                _ => {}
                            }
                        }
                    }
                }
                tracing::debug!("WHIP: ingest task ended");
            });
        }
        if let Ok(mut s) = task_session.try_write() {
            s.state = SessionState::Closed;
        }
    });
    session.write().await.spawn_media_task(task);
}

/// Reconstruct offer sections from a mount description: consecutive
/// tracks sharing one `simulcast_id` form one section (simulcast
/// layers in offer order); every other track is its own section.
fn section_track_groups(description: &rtflow_media::MediaDescription) -> Vec<Vec<u32>> {
    let mut groups: Vec<Vec<u32>> = Vec::new();
    let mut current_sim: Option<std::sync::Arc<str>> = None;
    for track in &description.tracks {
        match &track.simulcast_id {
            Some(sim) if current_sim.as_deref() == Some(sim.as_ref()) => {
                if let Some(group) = groups.last_mut() {
                    group.push(u32::from(track.id));
                }
            }
            Some(sim) => {
                current_sim = Some(sim.clone());
                groups.push(vec![u32::from(track.id)]);
            }
            None => {
                current_sim = None;
                groups.push(vec![u32::from(track.id)]);
            }
        }
    }
    groups
}

fn ingest_rtp(
    depacketizers: &mut std::collections::HashMap<u32, Depacketizer>,
    track_codec: &Option<(Codec, u32, Vec<u32>)>,
    ssrc_to_track: &std::collections::HashMap<u32, u32>,
    publisher: &rtflow_mount::LocalPublisher,
    packet: RtpPacket,
    max_frame_bytes: usize,
) {
    let Some((codec, clock_rate, _layers)) = track_codec else {
        return;
    };
    // Each simulcast layer has its own SSRC and depacketizer; the SSRC
    // selects the mount track. Unknown SSRCs (layers beyond the mount
    // description, e.g. on static mounts) are dropped.
    let Some(&mount_track_id) = ssrc_to_track.get(&packet.header.ssrc) else {
        return;
    };
    // Guard against a malicious publisher growing buffers without bound.
    if packet.payload.len() > max_frame_bytes {
        tracing::warn!(
            "WHIP: oversized RTP packet dropped ({} bytes)",
            packet.payload.len()
        );
        return;
    }
    let rtp_packet = rtflow_rtp::RtpPacket {
        header: rtflow_rtp::RtpHeader {
            marker: packet.header.marker,
            payload_type: packet.header.payload_type,
            sequence: packet.header.sequence_number,
            timestamp: packet.header.timestamp,
            ssrc: packet.header.ssrc,
        },
        payload: packet.payload.clone(),
    };
    let dep = depacketizers
        .entry(packet.header.ssrc)
        .or_insert_with(|| Depacketizer::new(*codec, mount_track_id as u8, *clock_rate));
    match dep.push(rtp_packet) {
        Ok(units) => {
            for unit in units {
                if let Err(e) = publisher.push(unit) {
                    tracing::debug!("WHIP: push to mount failed: {e}");
                }
            }
        }
        Err(e) => {
            tracing::debug!("WHIP: depacketize error: {e}");
        }
    }
}

mod sdp;

use sdp::{description_from_whip_offer, negotiated_codec};

fn session_id_from_path(path: &str) -> Option<String> {
    path.rsplit('/')
        .next()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

async fn respond_redirect(
    mut writer: ResponseWriter<rtflow_http::ConnWriter>,
    location: &str,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    writer
        .write_headers(302, &[("Location", location), ("Content-Length", "0")])
        .await?;
    Ok(writer)
}

async fn respond_plain(
    mut writer: ResponseWriter<rtflow_http::ConnWriter>,
    status: u16,
    msg: &str,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    writer
        .write_body(status, "text/plain", msg.as_bytes())
        .await?;
    Ok(writer)
}

/// Handle WHIP PATCH: add trickled ICE candidates to a session.
pub async fn handle_whip_patch(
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
    let (pc, pc_state, data_channels) = {
        let s = session.read().await;
        let Some(pc) = s.pc.clone() else {
            return respond_plain(writer, 409, "session has no peer connection").await;
        };
        (pc, s.pc_state.clone(), s.data_channels.clone())
    };
    // RFC 8840 trickle sdpfrag bodies also contain `m=` sections, so the
    // Content-Type (not body sniffing) decides between a renegotiation offer
    // and a candidate-only update.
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
            .map_err(|e| Error::Http(format!("WHIP: PATCH invalid offer: {e}")))?;
        if let Err(e) = pc.set_remote_description(remote).await {
            return respond_plain(writer, 400, &format!("set_remote_description: {e}")).await;
        }
        for candidate in super::transport::candidates_from_sdp(&text) {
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
                super::transport::append_candidates(&answer.sdp, &candidates)
            }
            None => answer.sdp,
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
    for candidate in super::transport::candidates_from_sdp(&text) {
        if let Err(e) = pc.add_ice_candidate(candidate).await {
            tracing::debug!("WHIP: PATCH add_ice_candidate failed: {e}");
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

/// Handle WHIP DELETE: stop the session.
pub async fn handle_whip_delete(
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
        // Like WHEP, a session URL that no longer exists is a 404: it lets a
        // publisher distinguish "already gone" from "deleted by this call".
        if sessions.remove_session(&id).await.is_none() {
            return respond_plain(writer, 404, "session not found").await;
        }
    }
    let mut writer = writer;
    writer.write_body(200, "text/plain", b"ok").await?;
    Ok(writer)
}

/// Handle WHIP OPTIONS (CORS preflight).
pub async fn handle_whip_options(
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

#[cfg(test)]
mod tests;
