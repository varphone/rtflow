//! WHEP (WebRTC-HTTP Egress Protocol) client.
//!
//! `WhepClient::connect` performs the RFC 9725 exchange (POST offer → answer,
//! with trickle candidates in the offer) and returns a session whose
//! [`WhepClientSession::next`] yields [`AccessUnit`]s, mirroring the shape of
//! [`crate::ClientSession::next`].
//!
//! Media is received over a real ICE/DTLS/SRTP peer connection: the client
//! creates recvonly video/audio transceivers, and every remote track is
//! depacketized by the shared [`rtflow_rtp::Depacketizer`].
#![cfg(feature = "webrtc")]

mod data_channel;
mod data_channel_api;
mod queue;
mod renegotiation;

pub use data_channel::{
    WhepDataChannelError, WhepDataChannelErrorKind, WhepDataChannelEvent, WhepDataChannelEventKind,
    WhepDataChannelInfo, WhepDataChannelMessage, WhepDataChannelSpec, WhepDataChannelState,
};

use std::sync::Arc;
use std::time::Duration;

use rtc::rtp_transceiver::rtp_sender::RtpCodecKind;
use rtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};
use tokio::sync::{Mutex, Notify, mpsc};
use tokio_util::sync::CancellationToken;
use webrtc::data_channel::DataChannel;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfigurationBuilder, RTCIceConnectionState, RTCIceGatheringState, RTCIceServer,
    RTCIceTransportPolicy, RTCPeerConnectionIceEvent, RTCPeerConnectionState,
    RTCSessionDescription,
};

use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec};
use rtflow_rtp::{Depacketizer, RtpHeader, RtpPacket};

/// WHEP client options.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WhepClientOptions {
    /// HTTP timeout for the POST/PATCH/DELETE exchanges.
    pub request_timeout: Duration,
    /// ICE servers (STUN/TURN) for the client agent.
    pub ice_servers: Vec<String>,
    pub ice_username: String,
    pub ice_credential: String,
    /// `all` or `relay` (TURN only).
    pub ice_transport_policy: String,
    /// How long to wait for ICE/DTLS to connect before giving up.
    pub connect_timeout: Duration,
    /// How many access units may be buffered before new frames are dropped
    /// (the producer never blocks on a slow consumer).
    pub max_queued_units: usize,
    /// Maximum total payload bytes buffered in the receive queue
    /// (0 = count-only bound). Oversized queued totals drop the newest
    /// unit, matching the count bound semantics.
    pub max_queued_data_bytes: usize,
    /// Value for the HTTP `Authorization` header on the WHEP POST (and the
    /// DELETE of the session URL), e.g. `Bearer <token>` or `Basic <base64>`.
    pub authorization: Option<String>,
    /// Data channels to open before the WHEP offer is created. The offer then
    /// includes the SCTP `m=application` section; remote server-created
    /// channels are accepted through `on_data_channel`.
    pub data_channels: Vec<WhepDataChannelSpec>,
    /// Maximum buffered message/error/buffer events; `Open`/`Closed` lifecycle
    /// events are always queued, and overflow drops the oldest buffered event
    /// and reports a `Lagged` marker.
    pub max_queued_data_channel_events: usize,
    /// Maximum accepted/created data channels per session (0 = unlimited).
    pub max_data_channels: usize,
    /// Maximum data channel message size in bytes; oversized inbound messages
    /// are dropped with an `Error` event and oversized outbound sends fail.
    pub max_data_channel_message_bytes: usize,
    /// Per-channel send-buffer limit in bytes (0 = upstream default, unbounded).
    pub data_channel_send_buffer_limit: usize,
    /// Whether channels created by the server via `on_data_channel` are accepted.
    pub accept_remote_data_channels: bool,
    /// When `data_channels` is empty, add an internal out-of-band bootstrap
    /// channel to the initial offer so SCTP is negotiated up front and
    /// `create_data_channel()` can open channels later without renegotiation.
    /// Set to false to omit any data-channel section for peers that do not
    /// support data channels.
    pub pre_negotiate_data_channels: bool,
}

impl Default for WhepClientOptions {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(10),
            ice_servers: Vec::new(),
            ice_username: String::new(),
            ice_credential: String::new(),
            ice_transport_policy: "all".to_string(),
            connect_timeout: Duration::from_secs(10),
            max_queued_units: 64,
            max_queued_data_bytes: 16 * 1024 * 1024,
            authorization: None,
            data_channels: Vec::new(),
            max_queued_data_channel_events: 64,
            max_data_channels: 8,
            max_data_channel_message_bytes: 64 * 1024,
            data_channel_send_buffer_limit: 1024 * 1024,
            accept_remote_data_channels: true,
            pre_negotiate_data_channels: true,
        }
    }
}

impl WhepClientOptions {
    /// Validate data-channel specs and per-session channel limits.
    pub fn validate(&self) -> Result<()> {
        data_channel::validate_specs(&self.data_channels, self.max_data_channels)
    }
}

/// A connected WHEP session.
pub struct WhepClientSession {
    receiver: mpsc::Receiver<AccessUnit>,
    queued_bytes: Arc<std::sync::atomic::AtomicUsize>,
    data_channels: Arc<data_channel::ClientDataChannels>,
    handler: Arc<ClientHandler>,
    pc: Arc<dyn PeerConnection>,
    http: reqwest::Client,
    session_url: Option<String>,
    etag: Option<String>,
    authorization: Option<String>,
    request_timeout: Duration,
    closed: bool,
    _bootstrap_channel: Option<Arc<dyn DataChannel>>,
}

impl WhepClientSession {
    /// Next access unit, or `None` once the session ends.
    pub async fn next(&mut self) -> Result<Option<AccessUnit>> {
        match self.receiver.recv().await {
            Some(unit) => {
                self.release_queued_bytes(unit.data.len());
                Ok(Some(unit))
            }
            None => Ok(None),
        }
    }

    fn release_queued_bytes(&self, len: usize) {
        let _ = self.queued_bytes.try_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |current| Some(current.saturating_sub(len)),
        );
    }

    /// Next access unit within `timeout`; `None` on timeout.
    pub async fn next_timeout(&mut self, timeout: Duration) -> Result<Option<AccessUnit>> {
        match tokio::time::timeout(timeout, self.receiver.recv()).await {
            Ok(Some(unit)) => {
                self.release_queued_bytes(unit.data.len());
                Ok(Some(unit))
            }
            Ok(None) => Ok(None),
            Err(_) => Ok(None),
        }
    }

    /// Close the session: DELETE the WHEP session URL and stop the peer connection.
    pub async fn close(mut self) -> Result<()> {
        self.shutdown().await;
        Ok(())
    }

    async fn shutdown(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.data_channels.close();
        if let Some(url) = self.session_url.take() {
            let mut request = self.http.delete(url);
            if let Some(authorization) = &self.authorization {
                request = request.header("Authorization", authorization);
            }
            if let Some(etag) = &self.etag {
                request = request.header("If-Match", etag);
            }
            let _ = request.send().await;
        }
        let _ = self.pc.close().await;
    }
}

impl Drop for WhepClientSession {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.data_channels.close();
        // Best-effort asynchronous teardown from Drop: DELETE the session URL
        // and close the peer connection so the server does not keep the session
        // until its idle timeout. Without a running Tokio runtime (e.g. test
        // teardown after runtime shutdown) the server-side expiry handles it.
        let url = self.session_url.take();
        let authorization = self.authorization.clone();
        let etag = self.etag.clone();
        let http = self.http.clone();
        let pc = self.pc.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Some(url) = url {
                    let mut request = http.delete(url);
                    if let Some(authorization) = &authorization {
                        request = request.header("Authorization", authorization);
                    }
                    if let Some(etag) = &etag {
                        request = request.header("If-Match", etag);
                    }
                    let _ = request.send().await;
                }
                let _ = pc.close().await;
            });
        }
    }
}

/// WHEP client entry point.
pub struct WhepClient;

/// Cancels data-channel poll tasks if connection setup fails after the
/// channels were created (otherwise their tasks would keep the peer alive).
struct SetupCloseGuard {
    runtime: Arc<data_channel::ClientDataChannels>,
    armed: bool,
}

impl Drop for SetupCloseGuard {
    fn drop(&mut self) {
        if self.armed {
            self.runtime.close();
        }
    }
}

impl WhepClient {
    /// Connect to a WHEP endpoint (e.g. `http://host/whep/live/cam`).
    pub async fn connect(
        url: impl Into<String>,
        options: WhepClientOptions,
    ) -> Result<WhepClientSession> {
        let url = url.into();
        options.validate()?;
        // reqwest is built with `rustls-no-provider`: install the process-wide
        // ring provider once (idempotent).
        // ring is the workspace TLS backend; the deprecation only names its
        // lack of post-quantum algorithms.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .timeout(options.request_timeout)
            .build()
            .map_err(|error| Error::InvalidConfig(format!("WHEP HTTP client: {error}")))?;

        let cancel = CancellationToken::new();
        let data_channels = data_channel::ClientDataChannels::new(
            data_channel::ClientDataChannelConfig {
                max_channels: options.max_data_channels,
                max_message_bytes: options.max_data_channel_message_bytes,
                max_queued_events: options.max_queued_data_channel_events,
                accept_remote: options.accept_remote_data_channels,
            },
            cancel,
        );
        let mut setup_guard = SetupCloseGuard {
            runtime: data_channels.clone(),
            armed: true,
        };
        let handler = Arc::new(ClientHandler::new(
            options.max_queued_units,
            options.max_queued_data_bytes,
            data_channels.clone(),
        ));
        let media_engine = build_media_engine()?;
        let ice_servers = options
            .ice_servers
            .iter()
            .map(|server| RTCIceServer {
                urls: vec![server.clone()],
                username: options.ice_username.clone(),
                credential: options.ice_credential.clone(),
            })
            .collect();
        let ice_policy = if options.ice_transport_policy.eq_ignore_ascii_case("relay") {
            RTCIceTransportPolicy::Relay
        } else {
            RTCIceTransportPolicy::All
        };
        let config = RTCConfigurationBuilder::default()
            .with_ice_servers(ice_servers)
            .with_ice_transport_policy(ice_policy)
            .build();
        let mut builder = PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_media_engine(media_engine)
            .with_handler(handler.clone())
            .with_udp_addrs(vec!["0.0.0.0:0".to_string()]);
        if options.data_channel_send_buffer_limit > 0 {
            builder =
                builder.with_data_channel_send_buffer_limit(options.data_channel_send_buffer_limit);
        }
        let pc: Arc<dyn PeerConnection> = Arc::new(
            builder
                .build()
                .await
                .map_err(|error| Error::Media(format!("WHEP peer connection: {error}")))?,
        );

        // Data channels must be created before the offer so it carries the
        // SCTP application m-line; the server can then open its own channels
        // in the answer as well.
        for spec in &options.data_channels {
            data_channels.create_local_channel(&pc, spec).await?;
        }
        // Peer connection stacks start SCTP when the DTLS handshake completes.
        // If no application m-line is negotiated in the initial offer, adding
        // one later through renegotiation cannot start the association. Keep an
        // internal out-of-band stream (never exposed to callers) so SCTP exists
        // from the start and dynamic data channels work later.
        let bootstrap_channel = if options.data_channels.is_empty()
            && options.pre_negotiate_data_channels
        {
            let init = webrtc::data_channel::RTCDataChannelInit {
                ordered: true,
                max_packet_life_time: None,
                max_retransmits: None,
                protocol: String::new(),
                negotiated: Some(32766),
            };
            let channel = pc
                .create_data_channel("__rtflow_bootstrap", Some(init))
                .await
                .map_err(|error| Error::Media(format!("WHEP data channel bootstrap: {error}")))?;
            Some(channel)
        } else {
            None
        };

        for kind in [RtpCodecKind::Video, RtpCodecKind::Audio] {
            pc.add_transceiver_from_kind(
                kind,
                Some(RTCRtpTransceiverInit {
                    direction: RTCRtpTransceiverDirection::Recvonly,
                    streams: vec![],
                    send_encodings: vec![],
                }),
            )
            .await
            .map_err(|error| Error::Media(format!("WHEP transceiver: {error}")))?;
        }

        let offer = pc
            .create_offer(None)
            .await
            .map_err(|error| Error::Media(format!("WHEP create_offer: {error}")))?;
        pc.set_local_description(offer.clone())
            .await
            .map_err(|error| Error::Media(format!("WHEP set_local_description: {error}")))?;
        // Wait for host candidates so the offer is complete (non-trickle POST).
        wait_for(
            &handler.gathered_flag,
            &handler.gathered,
            options.request_timeout,
        )
        .await;
        let mut offer_sdp = offer.sdp.clone();
        if !offer_sdp.contains("a=candidate") {
            let candidates = handler.candidates.lock().await;
            for line in candidates.iter() {
                offer_sdp.push_str("\r\n");
                offer_sdp.push_str(line);
                offer_sdp.push_str("\r\n");
            }
        }

        let mut request = http
            .post(&url)
            .header("Content-Type", "application/sdp")
            .header("Accept", "application/sdp");
        if let Some(authorization) = &options.authorization {
            request = request.header("Authorization", authorization);
        }
        let response = request
            .body(offer_sdp)
            .send()
            .await
            .map_err(|error| Error::Http(format!("WHEP POST: {error}")))?;
        let status = response.status();
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(|value| resolve_location(&url, value));
        let etag = response
            .headers()
            .get("etag")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let answer_sdp = response
            .text()
            .await
            .map_err(|error| Error::Http(format!("WHEP answer body: {error}")))?;
        if !status.is_success() {
            return Err(Error::Http(format!(
                "WHEP POST failed: {} {}",
                status.as_u16(),
                answer_sdp.trim()
            )));
        }

        let answer = RTCSessionDescription::answer(answer_sdp.clone())
            .map_err(|error| Error::Http(format!("WHEP answer SDP: {error}")))?;
        pc.set_remote_description(answer)
            .await
            .map_err(|error| Error::Media(format!("WHEP set_remote_description: {error}")))?;
        for candidate in candidates_from_sdp(&answer_sdp) {
            let _ = pc.add_ice_candidate(candidate).await;
        }

        if !wait_for(
            &handler.connected_flag,
            &handler.connected,
            options.connect_timeout,
        )
        .await
        {
            return Err(Error::Media("WHEP ICE/DTLS connect timeout".into()));
        }

        let session = WhepClientSession {
            receiver: handler
                .receiver
                .lock()
                .await
                .take()
                .ok_or_else(|| Error::Media("WHEP session already consumed".into()))?,
            queued_bytes: handler.queued_bytes.clone(),
            data_channels,
            handler: handler.clone(),
            pc,
            http,
            session_url: location,
            etag,
            authorization: options.authorization,
            request_timeout: options.request_timeout,
            closed: false,
            _bootstrap_channel: bootstrap_channel,
        };
        setup_guard.armed = false;
        Ok(session)
    }
}

/// Wait until a flag is set (notifications alone can be missed when the event
/// fires before the waiter is registered).
async fn wait_for(
    flag: &std::sync::atomic::AtomicBool,
    notify: &Notify,
    timeout: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now()
        .checked_add(timeout)
        .unwrap_or_else(tokio::time::Instant::now);
    loop {
        if flag.load(std::sync::atomic::Ordering::SeqCst) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let _ =
            tokio::time::timeout(remaining.min(Duration::from_millis(50)), notify.notified()).await;
    }
}

fn resolve_location(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.to_string();
    }
    if let Some((scheme, rest)) = base.split_once("://") {
        let host = rest.split('/').next().unwrap_or(rest);
        let path = if location.starts_with('/') {
            location.to_string()
        } else {
            format!("/{location}")
        };
        return format!("{scheme}://{host}{path}");
    }
    location.to_string()
}

fn build_media_engine() -> Result<MediaEngine> {
    let mut media_engine = MediaEngine::default();
    media_engine
        .register_default_codecs()
        .map_err(|error| Error::Media(format!("WHEP media engine: {error}")))?;
    // AAC-LC is not in the default set but is what IP cameras often send.
    let _ = media_engine.register_codec(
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
        RtpCodecKind::Audio,
    );
    Ok(media_engine)
}

fn candidates_from_sdp(sdp: &str) -> Vec<webrtc::peer_connection::RTCIceCandidateInit> {
    let mut section = 0u16;
    let mut mid: Option<String> = None;
    let mut candidates = Vec::new();
    for line in sdp.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("m=") {
            section = section.saturating_add(1);
            mid = None;
        } else if let Some(value) = line.strip_prefix("a=mid:") {
            mid = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("a=candidate:") {
            candidates.push(webrtc::peer_connection::RTCIceCandidateInit {
                candidate: format!("candidate:{value}"),
                sdp_mid: mid.clone(),
                sdp_mline_index: Some(section),
                username_fragment: None,
                url: None,
            });
        }
    }
    candidates
}

/// Client-side peer connection handler: gathers candidates, waits for the
/// connection and spawns a depacketizing task per remote track.
struct ClientHandler {
    candidates: Mutex<Vec<String>>,
    gathered: Notify,
    gathered_flag: std::sync::atomic::AtomicBool,
    connected: Notify,
    connected_flag: std::sync::atomic::AtomicBool,
    receiver: Mutex<Option<mpsc::Receiver<AccessUnit>>>,
    sender: mpsc::Sender<AccessUnit>,
    queued_bytes: Arc<std::sync::atomic::AtomicUsize>,
    max_queued_bytes: usize,
    next_track: std::sync::atomic::AtomicU8,
    data_channels: Arc<data_channel::ClientDataChannels>,
}

impl ClientHandler {
    fn new(
        queue: usize,
        max_queued_bytes: usize,
        data_channels: Arc<data_channel::ClientDataChannels>,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(queue.max(1));
        Self {
            candidates: Mutex::new(Vec::new()),
            gathered: Notify::new(),
            gathered_flag: std::sync::atomic::AtomicBool::new(false),
            connected: Notify::new(),
            connected_flag: std::sync::atomic::AtomicBool::new(false),
            receiver: Mutex::new(Some(receiver)),
            sender,
            queued_bytes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            max_queued_bytes,
            next_track: std::sync::atomic::AtomicU8::new(0),
            data_channels,
        }
    }

    async fn reset_gathering(&self) {
        self.candidates.lock().await.clear();
        self.gathered_flag
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for ClientHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            let mut line = format!("a={}", init.candidate);
            if let Some(mid) = init.sdp_mid {
                line.push_str(&format!("\r\na=mid:{mid}"));
            }
            self.candidates.lock().await.push(line);
        }
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.gathered_flag
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.gathered.notify_waiters();
        } else {
            self.gathered_flag
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    async fn on_ice_connection_state_change(&self, state: RTCIceConnectionState) {
        match state {
            RTCIceConnectionState::Connected | RTCIceConnectionState::Completed => {
                self.data_channels.on_transport_reconnected();
            }
            RTCIceConnectionState::Disconnected => {
                self.data_channels.on_transport_disconnected();
            }
            RTCIceConnectionState::Failed | RTCIceConnectionState::Closed => {
                self.data_channels.on_transport_closed();
            }
            _ => {}
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if state == RTCPeerConnectionState::Connected {
            self.connected_flag
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.connected.notify_waiters();
            self.data_channels.on_transport_reconnected();
        }
        match state {
            RTCPeerConnectionState::Disconnected => {
                self.data_channels.on_transport_disconnected();
            }
            RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                self.data_channels.on_transport_closed();
            }
            _ => {}
        }
    }

    async fn on_data_channel(&self, channel: Arc<dyn DataChannel>) {
        let runtime = self.data_channels.clone();
        tokio::spawn(async move {
            runtime.accept_remote(channel).await;
        });
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let track_id = self
            .next_track
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sender = self.sender.clone();
        let queued_bytes = self.queued_bytes.clone();
        let max_queued_bytes = self.max_queued_bytes;
        tokio::spawn(async move {
            let Some(ssrc) = track.ssrcs().await.into_iter().next() else {
                return;
            };
            let Some(codec) = track.codec(ssrc).await else {
                return;
            };
            let Some(mapped) = map_codec(&codec.mime_type) else {
                return;
            };
            let clock_rate = codec.clock_rate.max(1);
            let mut depacketizer = Depacketizer::new(mapped, track_id, clock_rate);
            loop {
                match track.poll().await {
                    Some(TrackRemoteEvent::OnRtpPacket(packet)) => {
                        let rtp = RtpPacket {
                            header: RtpHeader {
                                marker: packet.header.marker,
                                payload_type: packet.header.payload_type,
                                sequence: packet.header.sequence_number,
                                timestamp: packet.header.timestamp,
                                ssrc: packet.header.ssrc,
                            },
                            payload: packet.payload.clone(),
                        };
                        if let Ok(units) = depacketizer.push(rtp) {
                            for unit in units {
                                if queue::enqueue_unit(
                                    &sender,
                                    &queued_bytes,
                                    max_queued_bytes,
                                    unit,
                                ) == queue::EnqueueOutcome::Closed
                                {
                                    return;
                                }
                            }
                        }
                    }
                    Some(_) => {}
                    None => return,
                }
            }
        });
    }
}

fn map_codec(mime: &str) -> Option<Codec> {
    let name = mime.to_ascii_lowercase();
    if name.contains("h264") {
        Some(Codec::H264)
    } else if name.contains("h265") || name.contains("hevc") {
        Some(Codec::H265)
    } else if name.contains("vp8") {
        Some(Codec::Vp8)
    } else if name.contains("vp9") {
        Some(Codec::Vp9)
    } else if name.contains("av1") {
        Some(Codec::Av1)
    } else if name.contains("g722") {
        Some(Codec::G722)
    } else if name.contains("opus") {
        Some(Codec::Opus)
    } else if name.contains("pcma") || name.contains("alaw") {
        Some(Codec::Pcma)
    } else if name.contains("pcmu") || name.contains("ulaw") {
        Some(Codec::Pcmu)
    } else if name.contains("mp4a") {
        Some(Codec::Aac)
    } else {
        None
    }
}
