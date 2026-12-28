//! PeerConnection transport factory for WHIP/WHEP sessions.
//!
//! Wraps the `webrtc` crate (0.20) peer-connection API: builds a
//! [`PeerConnection`] with the default media engine (H.264/VP8/VP9 + Opus),
//! collects local ICE candidates through the event handler, and signals
//! connection/gathering state transitions to the session logic.

use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::Duration;

use rtc::rtp_transceiver::rtp_sender::RTCRtpSendParameters;
use tokio::sync::{Notify, RwLock};
use webrtc::data_channel::DataChannel;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionEventHandler, RTCIceConnectionState, RTCIceGatheringState,
    RTCPeerConnectionIceEvent, RTCPeerConnectionState,
};

use rtflow_core::error::Result;

/// Build the RFC 9725 `Link: rel="ice-server"` header value.
///
/// TURN credentials are carried as Link parameters because browsers do not
/// otherwise learn them from the SDP answer. Without credentials the
/// parameter set is omitted (plain STUN servers need none).
pub(crate) fn ice_server_link(ice_servers: &[String], username: &str, credential: &str) -> String {
    ice_servers
        .iter()
        .map(|url| {
            if username.is_empty() && credential.is_empty() {
                format!("<{url}>; rel=\"ice-server\"")
            } else {
                format!(
                    "<{url}>; rel=\"ice-server\"; username=\"{username}\"; credential=\"{credential}\"; credential-type=\"password\""
                )
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}
/// Timeout for ICE gathering before the answer is assembled. Host
/// candidates on a LAN gather in milliseconds; the timeout only guards
/// against a stuck agent.
pub(crate) const GATHER_TIMEOUT: Duration = Duration::from_secs(3);

/// State snapshot shared between the PC event handler and the session.
#[derive(Default)]
pub struct PcState {
    /// Local ICE candidates in SDP attribute form (`candidate:...`),
    /// with their `a=mid` from the candidate event.
    pub candidates: RwLock<Vec<String>>,
    /// Signalled when ICE gathering completes (or the timeout elapses).
    pub gather_done: Notify,
    /// gathering 是否已完成：Notify 不保存 permit，若完成事件早于等待者注册
    /// （LAN 上常是毫秒级），只靠 notify_waiters 会让 201 白等满 GATHER_TIMEOUT。
    pub gathered: std::sync::atomic::AtomicBool,
    /// Signalled when ICE connection reaches the connected state.
    pub connected: Notify,
    /// Signalled when the peer connection closes (or fails).
    pub closed: Notify,
    /// Latest ICE connection state.
    pub ice_state: RwLock<RTCIceConnectionState>,
    /// Signalled when a remote media track is handed to `on_track`.
    pub track_notify: Notify,
    /// Maximum candidates kept for the SDP answer (memory bound).
    pub max_candidates: usize,
}

impl PcState {
    pub fn new() -> Arc<Self> {
        Self::new_with_max(64)
    }

    pub fn new_with_max(max_candidates: usize) -> Arc<Self> {
        Arc::new(Self {
            max_candidates,
            ..Self::default()
        })
    }
}

/// Event handler wired into every WebRTC peer connection we create.
///
/// Candidates are collected in SDP form so the answer can be assembled
/// without trickle ICE; state transitions notify the waiting session.
pub(crate) struct PcHandler {
    pub state: Arc<PcState>,
    data_channels: Option<Arc<crate::data_channel::SessionDataChannels>>,
}

impl PcHandler {
    pub(crate) fn with_data_channels(
        state: Arc<PcState>,
        data_channels: Arc<crate::data_channel::SessionDataChannels>,
    ) -> Self {
        Self {
            state,
            data_channels: Some(data_channels),
        }
    }
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for PcHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        // Convert the candidate to its SDP attribute form and remember
        // which media section it belongs to, so the answer can carry it.
        if let Ok(init) = event.candidate.to_json() {
            let line = format!("a={}", init.candidate);
            let mut candidates = self.state.candidates.write().await;
            if candidates.len() < self.state.max_candidates {
                tracing::debug!(candidate = %init.candidate, "WebRTC: local ICE candidate");
                candidates.push(line);
            }
        }
        // The last candidate is signalled with an empty candidate string.
        if event.candidate.address.is_empty() {
            self.state
                .gathered
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.state.gather_done.notify_waiters();
        }
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        tracing::debug!(%state, "WebRTC: ICE gathering state");
        if state == RTCIceGatheringState::Complete {
            self.state
                .gathered
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.state.gather_done.notify_waiters();
        } else {
            self.state
                .gathered
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// 对端推来的媒体轨（语音对讲的上行音频）。
    ///
    /// WHEP 本来是「只发不收」，网页要能说话就得在 answer 里回一条 recvonly 的
    /// 音频 m-line；这里接住它，收 RTP → PCMA 解码 → 交给应用注册的出口
    /// （`rtflow_webrtc::talkback::set_sink`，hi-ipc 指向 AO）。
    async fn on_track(
        &self,
        track: std::sync::Arc<dyn webrtc::media_stream::track_remote::TrackRemote>,
    ) {
        self.state.track_notify.notify_one();
        // 没有 kind()：靠 codec/payload type 判断，PCMA 的静态 PT 是 8。
        // 无条件先打一条：证明 on_track 到底有没有被调用（没有它说明引擎没建远端轨）。
        tracing::debug!("WHEP: on_track 被调用");
        if !crate::talkback::has_sink() {
            tracing::debug!("WebRTC: 收到对端音频轨，但没有注册 PCM 出口，丢弃");
            return;
        }
        tracing::info!("WebRTC: 对端音频轨已接入（语音对讲上行）");
        // **必须用包头里的实际 PT**：浏览器推 Opus 时 PT 是动态协商的（常见 111），
        // 写死成 PCMA 的 8 会让应用侧走查表解码，解出来是噪声。
        // **必须 spawn**：on_track 由引擎 await，若在这里同步死循环收包，
        // 引擎的后续事件（包括视频轨建立）永远轮不到 —— 实测表现就是
        // 「WHEP 协商成功但没有收到视频轨」。
        tokio::spawn(async move {
            let mut logged = false;
            loop {
                match track.poll().await {
                    Some(webrtc::media_stream::track_remote::TrackRemoteEvent::OnRtpPacket(
                        packet,
                    )) => {
                        let pt = packet.header.payload_type;
                        if !logged {
                            tracing::debug!("WHEP: 对讲首包 pt={pt} len={}", packet.payload.len());
                            logged = true;
                        }
                        crate::talkback::on_rtp(pt, &packet.payload);
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            tracing::info!("WebRTC: 对端音频轨结束");
        });
        tracing::info!("WebRTC: 对端音频轨结束");
    }
    async fn on_data_channel(&self, data_channel: Arc<dyn DataChannel>) {
        let Some(runtime) = self.data_channels.clone() else {
            let _ = data_channel.close().await;
            return;
        };
        // Never block the peer-connection driver polling this channel; the
        // per-session runtime owns label/protocol discovery and message loop.
        tokio::spawn(async move {
            runtime.accept(data_channel).await;
        });
    }
    async fn on_ice_connection_state_change(&self, state: RTCIceConnectionState) {
        tracing::debug!(%state, "WebRTC: ICE connection state");
        *self.state.ice_state.write().await = state;
        match state {
            RTCIceConnectionState::Connected | RTCIceConnectionState::Completed => {
                self.state.connected.notify_waiters();
            }
            RTCIceConnectionState::Failed
            | RTCIceConnectionState::Disconnected
            | RTCIceConnectionState::Closed => {
                self.state.closed.notify_waiters();
            }
            _ => {}
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        tracing::debug!(%state, "WebRTC: connection state");
        if matches!(
            state,
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
        ) {
            self.state.closed.notify_waiters();
        }
    }
}

/// Build a peer connection listening on the given UDP addresses.
///
/// `udp_addrs` follows the `PeerConnectionBuilder` convention (e.g.
/// `vec!["0.0.0.0:0"]` for an ephemeral port on all interfaces — the
/// usual choice for LAN/embedded deployments).
pub(crate) async fn build_peer_connection<A>(
    udp_addrs: Vec<A>,
    handler: Arc<PcHandler>,
    ice_servers: Vec<webrtc::peer_connection::RTCIceServer>,
    ice_transport_policy: webrtc::peer_connection::RTCIceTransportPolicy,
    data_channel_send_buffer_limit: usize,
) -> Result<Arc<dyn PeerConnection>>
where
    A: ToSocketAddrs + Send + Sync + 'static,
{
    use webrtc::peer_connection::{MediaEngine, PeerConnectionBuilder, RTCConfigurationBuilder};

    // The default media engine registers no codecs; the WHIP/WHEP sessions
    // negotiate H.264/VP8/VP9 video and Opus audio, so register the
    // standard set (profile-level-id 42e01f, packetization-mode 1, etc.).
    let mut media_engine = MediaEngine::default();
    media_engine.register_default_codecs().map_err(|e| {
        rtflow_core::error::Error::Media(format!("WebRTC media engine init failed: {e}"))
    })?;
    // AAC-LC (MPEG4-GENERIC) is not part of the default set but is
    // supported by Chrome/Safari WebRTC (not Firefox) — the common audio
    // codec of IP cameras alongside Opus and G.711 (PCMA/PCMU, which the
    // default set already registers).
    media_engine
        .register_codec(
            rtc::rtp_transceiver::rtp_sender::RTCRtpCodecParameters {
                payload_type: 97,
                rtp_codec: rtc::rtp_transceiver::rtp_sender::RTCRtpCodec {
                    mime_type: "audio/mp4a.40.2".to_string(),
                    clock_rate: 48_000,
                    channels: 2,
                    sdp_fmtp_line: "profile-level-id=1;mode=AAC-hbr".to_string(),
                    rtcp_feedback: vec![],
                },
            },
            rtc::rtp_transceiver::rtp_sender::RtpCodecKind::Audio,
        )
        .map_err(|e| {
            rtflow_core::error::Error::Media(format!("WebRTC AAC registration failed: {e}"))
        })?;

    // Default interceptors: NACK generation, TWCC receiver feedback
    // (engine-generated transport feedback for remote senders),
    // RTCP reports and simulcast header extensions.
    use rtc::interceptor::Registry;
    use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
    let registry =
        register_default_interceptors(Registry::new(), &mut media_engine).map_err(|e| {
            rtflow_core::error::Error::Media(format!("WebRTC interceptor registry failed: {e}"))
        })?;

    let config = RTCConfigurationBuilder::default()
        .with_ice_servers(ice_servers)
        .with_ice_transport_policy(ice_transport_policy)
        .build();
    let builder = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .with_handler(handler)
        .with_udp_addrs(udp_addrs);
    let builder = if data_channel_send_buffer_limit > 0 {
        builder.with_data_channel_send_buffer_limit(data_channel_send_buffer_limit)
    } else {
        builder
    };

    let pc: Arc<dyn PeerConnection> = Arc::new(builder.build().await.map_err(|e| {
        rtflow_core::error::Error::Media(format!("WebRTC peer connection build failed: {e}"))
    })?);
    Ok(pc)
}

/// The negotiated payload type for a sender, read after the answer has
/// been applied. WebRTC may remap payload types during negotiation, so
/// packets must be written with the negotiated value.
///
/// `mime` is the primary codec MIME type (e.g. `video/H264`); the sender's
/// codec list also carries rtx/fec entries, so the match is by MIME type
/// rather than list position.
pub(crate) async fn sender_payload_type(
    sender: &Arc<dyn webrtc::rtp_transceiver::RtpSender>,
    mime: &str,
) -> Option<u8> {
    let params: RTCRtpSendParameters = sender.get_parameters().await.ok()?;
    let needle = mime.to_ascii_uppercase();
    params
        .rtp_parameters
        .codecs
        .iter()
        .find(|c| {
            let hay = c.rtp_codec.mime_type.to_ascii_uppercase();
            hay == needle || hay.ends_with(needle.trim_start_matches("VIDEO/"))
        })
        .map(|c| c.payload_type)
}

/// Append gathered candidates to an SDP answer without introducing a blank
/// line (which terminates the SDP and makes browsers reject the answer).
pub(crate) fn append_candidates(sdp: &str, candidates: &[String]) -> String {
    if candidates.is_empty() {
        return sdp.to_owned();
    }
    // Candidates on the last m-line are not used for a BUNDLE transport by
    // some browsers. Put them in the first media section instead.
    let mut out = sdp.to_owned();
    let insert_at = out
        .match_indices("\r\nm=")
        .nth(1)
        .map(|(index, _)| index.saturating_add(2));
    let mut block = String::new();
    for line in candidates {
        block.push_str(line.trim_end_matches('\r'));
        block.push_str("\r\n");
    }
    match insert_at {
        Some(index) => out.insert_str(index, &block),
        None => {
            if !out.ends_with("\r\n") {
                out.push_str("\r\n");
            }
            out.push_str(&block);
        }
    }
    out
}

/// Whether two SDPs use different ICE credentials (an ICE restart).
pub(crate) fn ice_credentials_changed(old_sdp: &str, new_sdp: &str) -> bool {
    fn credentials(sdp: &str) -> Vec<&'_ str> {
        sdp.lines()
            .map(|line| line.trim_end_matches('\r'))
            .filter(|line| line.starts_with("a=ice-ufrag:") || line.starts_with("a=ice-pwd:"))
            .collect()
    }
    let old = credentials(old_sdp);
    let new = credentials(new_sdp);
    !old.is_empty() && old != new
}

/// Wait until ICE gathering completes (or `timeout` elapses), checking the
/// flag before sleeping so notifications that arrived before the waiter was
/// registered do not add an unnecessary timeout wait.
pub(crate) async fn wait_for_gathering(state: &PcState, timeout: Duration) {
    let deadline = tokio::time::Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(tokio::time::Instant::now);
    loop {
        if state.gathered.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        // Early answer (trickle substitute): once a server-reflexive
        // or relay candidate exists, the answer is usable; do not
        // wait out mDNS/host gathering on every interface.
        {
            let candidates = state.candidates.read().await;
            if candidates
                .iter()
                .any(|c| c.contains(" typ srflx") || c.contains(" typ relay"))
            {
                return;
            }
        }
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return;
        }
        let notified = state.gather_done.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if state.gathered.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let _ = tokio::time::timeout(left.min(Duration::from_millis(50)), &mut notified).await;
    }
}

/// Extract ICE candidates from an SDP document, associating each with its
/// media section (`a=mid`) and section index.
///
/// `webrtc` 0.20 does not feed remote candidates found in the SDP into the
/// ICE agent automatically — the application must call
/// [`PeerConnection::add_ice_candidate`] for each one.
pub(crate) fn candidates_from_sdp(sdp: &str) -> Vec<webrtc::peer_connection::RTCIceCandidateInit> {
    let mut out = Vec::new();
    let mut section = 0u16;
    let mut mid: Option<String> = None;
    for line in sdp.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("m=") {
            section = section.saturating_add(1);
            mid = None;
            let _ = rest;
        } else if let Some(m) = line.strip_prefix("a=mid:") {
            mid = Some(m.trim().to_string());
        } else if let Some(c) = line.strip_prefix("a=candidate:") {
            out.push(webrtc::peer_connection::RTCIceCandidateInit {
                candidate: format!("candidate:{c}"),
                sdp_mid: mid.clone(),
                sdp_mline_index: Some(section),
                username_fragment: None,
                url: None,
            });
        }
    }
    out
}
