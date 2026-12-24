//! WebRTC data channels (SCTP/DCEP) for WHIP/WHEP sessions.
//!
//! Data channels travel on an SCTP association negotiated through an
//! `m=application ... UDP/DTLS/SCTP webrtc-datachannel` section. The server
//! accepts browser-created channels (`on_data_channel`) and can also open
//! configured server-initiated channels when the offer carries that section.
//!
//! Applications interact through [`SessionRegistry`]:
//!
//! - `subscribe_data_channels` receives open/message/close/error events as a
//!   bounded broadcast stream (lagged subscribers skip old events).
//! - `send_data_channel_text` and `send_data_channel_binary` write to a named
//!   channel of a live session.
//!
//! Inbound payloads are bounded by [`DataChannelConfig::max_message_bytes`];
//! channels per session are bounded by
//! [`DataChannelConfig::max_channels_per_session`]. Outbound sends use the
//! upstream send-buffer limit (`send_buffer_limit`) for back-pressure.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use bytes::{Bytes, BytesMut};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use webrtc::data_channel::{
    DataChannel, DataChannelEvent as UpstreamEvent, RTCDataChannelInit, RTCDataChannelState,
};
use webrtc::peer_connection::PeerConnection;

use rtflow_core::error::{Error, Result};

use crate::session::SessionType;

/// WebRTC data channel configuration.
#[derive(Clone, Debug)]
pub struct DataChannelConfig {
    /// Enable data channels. When false remote channels are closed immediately
    /// and server channels are not created.
    pub enabled: bool,
    /// Maximum accepted/created data channels per session (0 = unlimited).
    pub max_channels_per_session: usize,
    /// Maximum message size in bytes (inbound oversized messages are dropped;
    /// outbound oversized sends fail with [`Error::Limit`]).
    pub max_message_bytes: usize,
    /// Per-channel SCTP send-buffer limit in bytes passed to the peer connection
    /// (0 = upstream default, unbounded).
    pub send_buffer_limit: usize,
    /// Capacity of the application event broadcast channel.
    pub event_queue_capacity: usize,
    /// Channels created by the server for each new session when the remote offer
    /// advertises an SCTP data-channel section.
    pub server_channels: Vec<DataChannelSpec>,
}

impl Default for DataChannelConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_channels_per_session: 8,
            max_message_bytes: 64 * 1024,
            send_buffer_limit: 1024 * 1024,
            event_queue_capacity: 128,
            server_channels: Vec::new(),
        }
    }
}

/// Definition of a server-created data channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataChannelSpec {
    /// Channel label (not required to be unique by the WebRTC spec).
    pub label: String,
    /// Sub-protocol name (empty = none).
    pub protocol: String,
    /// Guarantee in-order delivery.
    pub ordered: bool,
    /// Limit the number of retransmissions (mutually exclusive with
    /// `max_packet_life_time`).
    pub max_retransmits: Option<u16>,
    /// Limit the time in milliseconds to transmit/retransmit (mutually exclusive
    /// with `max_retransmits`).
    pub max_packet_life_time: Option<u16>,
}

impl DataChannelSpec {
    /// Create a reliable, ordered channel with no sub-protocol.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            protocol: String::new(),
            ordered: true,
            max_retransmits: None,
            max_packet_life_time: None,
        }
    }

    /// Set the sub-protocol name.
    pub fn with_protocol(mut self, protocol: impl Into<String>) -> Self {
        self.protocol = protocol.into();
        self
    }

    /// Allow out-of-order delivery.
    pub fn unordered(mut self) -> Self {
        self.ordered = false;
        self
    }

    fn init(&self) -> RTCDataChannelInit {
        RTCDataChannelInit {
            ordered: self.ordered,
            max_packet_life_time: self.max_packet_life_time,
            max_retransmits: self.max_retransmits,
            protocol: self.protocol.clone(),
            negotiated: None,
        }
    }
}

/// A received data channel payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataChannelMessage {
    /// True when the peer sent a UTF-8 string (`send_text`).
    pub is_string: bool,
    /// Raw payload bytes (UTF-8 text when `is_string`).
    pub data: Bytes,
}

impl DataChannelMessage {
    /// Decode the payload as UTF-8 text for string messages.
    pub fn text(&self) -> Option<String> {
        if self.is_string {
            String::from_utf8(self.data.to_vec()).ok()
        } else {
            None
        }
    }
}

/// Data channel lifecycle or payload event for a WebRTC session.
#[derive(Clone, Debug)]
pub struct DataChannelEvent {
    /// Session that owns the channel.
    pub session_id: String,
    /// Mount path of the session.
    pub mount: String,
    /// Publish (WHIP) or Play (WHEP).
    pub session_type: SessionType,
    /// Upstream channel identifier.
    pub channel_id: usize,
    /// Channel label.
    pub label: String,
    /// Event details.
    pub kind: DataChannelEventKind,
}

/// Kind of [`DataChannelEvent`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum DataChannelEventKind {
    /// Channel opened and is ready to send/receive.
    Open {
        /// Negotiated protocol string (may be empty).
        protocol: String,
    },
    /// A message arrived from the remote peer.
    Message(DataChannelMessage),
    /// Channel closed (by either side, shutdown or failure).
    Closed,
    /// Channel reported an error or an oversized message was dropped.
    Error(String),
}

struct ChannelEntry {
    id: usize,
    label: String,
    channel: Arc<dyn DataChannel>,
    open: bool,
    closed: bool,
}

/// Per-session data channel state shared by the peer-connection handler and the
/// session registry.
pub(crate) struct SessionDataChannels {
    session_id: String,
    mount_path: String,
    session_type: SessionType,
    config: DataChannelConfig,
    events: broadcast::Sender<DataChannelEvent>,
    channels: Mutex<Vec<ChannelEntry>>,
    cancel: CancellationToken,
    server_channels_created: AtomicBool,
}

impl SessionDataChannels {
    pub(crate) fn new(
        session_id: String,
        mount_path: String,
        session_type: SessionType,
        config: DataChannelConfig,
        events: broadcast::Sender<DataChannelEvent>,
        cancel: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            session_id,
            mount_path,
            session_type,
            config,
            events,
            channels: Mutex::new(Vec::new()),
            cancel,
            server_channels_created: AtomicBool::new(false),
        })
    }

    pub(crate) fn labels(&self) -> Vec<String> {
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        channels
            .iter()
            .filter(|entry| !entry.closed)
            .map(|entry| entry.label.clone())
            .collect()
    }

    /// Accept a remote-created channel and start pumping its events.
    pub(crate) async fn accept(self: &Arc<Self>, channel: Arc<dyn DataChannel>) {
        if !self.config.enabled || self.cancel.is_cancelled() {
            let _ = channel.close().await;
            return;
        }
        let label = tokio::select! {
            _ = self.cancel.cancelled() => {
                let _ = channel.close().await;
                return;
            }
            label = channel.label() => match label {
                Ok(label) => label,
                Err(error) => {
                    tracing::debug!(%error, "WebRTC: remote data channel closed before label");
                    return;
                }
            },
        };
        let protocol = channel.protocol().await.unwrap_or_default();
        if !self.register(channel, label, protocol).await {
            tracing::debug!("WebRTC: remote data channel rejected by limits");
        }
    }

    /// Create server-configured channels before answering when the remote offer
    /// advertises a data-channel section. Safe to call on renegotiation.
    pub(crate) async fn create_server_channels(
        self: &Arc<Self>,
        pc: &Arc<dyn PeerConnection>,
        offer_sdp: &str,
    ) {
        if !self.config.enabled
            || self.config.server_channels.is_empty()
            || self.cancel.is_cancelled()
            || !offer_has_data_channel(offer_sdp)
        {
            return;
        }
        if self.server_channels_created.swap(true, Ordering::AcqRel) {
            return;
        }
        for spec in self.config.server_channels.clone() {
            match pc.create_data_channel(&spec.label, Some(spec.init())).await {
                Ok(channel) => {
                    let label = spec.label.clone();
                    let protocol = spec.protocol.clone();
                    let _ = self.register(channel, label, protocol).await;
                }
                Err(error) => {
                    tracing::warn!(label = %spec.label, %error, "WebRTC: create data channel failed");
                }
            }
        }
    }

    async fn register(
        self: &Arc<Self>,
        channel: Arc<dyn DataChannel>,
        label: String,
        protocol: String,
    ) -> bool {
        if self.cancel.is_cancelled() {
            let _ = channel.close().await;
            return false;
        }
        let id = channel.id();
        let ready = channel
            .ready_state()
            .await
            .unwrap_or(RTCDataChannelState::Connecting);
        let open = ready == RTCDataChannelState::Open;
        let limit_reached = {
            let mut channels = self
                .channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.config.max_channels_per_session > 0
                && channels.len() >= self.config.max_channels_per_session
            {
                true
            } else {
                channels.push(ChannelEntry {
                    id,
                    label: label.clone(),
                    channel: channel.clone(),
                    open,
                    closed: false,
                });
                false
            }
        };
        if limit_reached {
            self.emit(
                id,
                label.clone(),
                DataChannelEventKind::Error(format!(
                    "data channel limit reached ({})",
                    self.config.max_channels_per_session
                )),
            );
            let _ = channel.close().await;
            return false;
        }
        tracing::debug!(
            session = %self.session_id,
            channel_id = id,
            %label,
            open,
            "WebRTC: data channel registered"
        );
        let runtime = self.clone();
        tokio::spawn(async move {
            runtime
                .poll_channel(channel, id, label, protocol, open)
                .await;
        });
        true
    }

    async fn poll_channel(
        &self,
        channel: Arc<dyn DataChannel>,
        id: usize,
        label: String,
        protocol: String,
        already_open: bool,
    ) {
        let mut open_emitted = false;
        if already_open {
            open_emitted = true;
            self.emit(
                id,
                label.clone(),
                DataChannelEventKind::Open {
                    protocol: protocol.clone(),
                },
            );
        }
        loop {
            let event = tokio::select! {
                _ = self.cancel.cancelled() => break,
                event = channel.poll() => event,
            };
            match event {
                Some(UpstreamEvent::OnOpen) => {
                    {
                        let mut channels = self
                            .channels
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(entry) = channels.iter_mut().find(|entry| entry.id == id) {
                            entry.open = true;
                        }
                    }
                    if !open_emitted {
                        open_emitted = true;
                        self.emit(
                            id,
                            label.clone(),
                            DataChannelEventKind::Open {
                                protocol: protocol.clone(),
                            },
                        );
                    }
                }
                Some(UpstreamEvent::OnMessage(message)) => {
                    if message.data.len() > self.config.max_message_bytes {
                        self.emit(
                            id,
                            label.clone(),
                            DataChannelEventKind::Error(format!(
                                "inbound message ({} bytes) exceeds max_message_bytes ({})",
                                message.data.len(),
                                self.config.max_message_bytes
                            )),
                        );
                        continue;
                    }
                    self.emit(
                        id,
                        label.clone(),
                        DataChannelEventKind::Message(DataChannelMessage {
                            is_string: message.is_string,
                            data: Bytes::from(message.data),
                        }),
                    );
                }
                Some(UpstreamEvent::OnError) => {
                    self.emit(
                        id,
                        label.clone(),
                        DataChannelEventKind::Error("data channel error".into()),
                    );
                }
                Some(UpstreamEvent::OnClosing) => {}
                Some(UpstreamEvent::OnClose) => {
                    if !self.cancel.is_cancelled() {
                        self.remove(id);
                        self.emit(id, label.clone(), DataChannelEventKind::Closed);
                    } else {
                        self.remove(id);
                    }
                    break;
                }
                Some(_) => {}
                None => {
                    self.remove(id);
                    if !self.cancel.is_cancelled() {
                        self.emit(id, label.clone(), DataChannelEventKind::Closed);
                    }
                    break;
                }
            }
        }
        self.remove(id);
    }

    fn remove(&self, id: usize) {
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = channels.iter().position(|entry| entry.id == id) {
            channels.remove(index);
        }
    }

    fn emit(&self, channel_id: usize, label: String, kind: DataChannelEventKind) {
        let event = DataChannelEvent {
            session_id: self.session_id.clone(),
            mount: self.mount_path.clone(),
            session_type: self.session_type,
            channel_id,
            label,
            kind,
        };
        let _ = self.events.send(event);
    }

    async fn find_channel(&self, label: &str) -> Result<Arc<dyn DataChannel>> {
        if !self.config.enabled {
            return Err(Error::Unsupported(
                "WebRTC data channels are disabled".into(),
            ));
        }
        let candidate = {
            let channels = self
                .channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut selected: Option<(Arc<dyn DataChannel>, bool)> = None;
            for entry in channels.iter() {
                if entry.closed || entry.label != label {
                    continue;
                }
                if entry.open {
                    selected = Some((entry.channel.clone(), true));
                    break;
                }
                if selected.is_none() {
                    selected = Some((entry.channel.clone(), false));
                }
            }
            selected
        };
        let Some((channel, known_open)) = candidate else {
            return Err(Error::NotFound(format!("WebRTC data channel {label}")));
        };
        if known_open {
            return Ok(channel);
        }
        match channel.ready_state().await {
            Ok(RTCDataChannelState::Open) => {
                let mut channels = self
                    .channels
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for entry in channels.iter_mut() {
                    if entry.label == label && entry.channel.id() == channel.id() {
                        entry.open = true;
                    }
                }
                Ok(channel)
            }
            Ok(state) => Err(Error::Webrtc(format!(
                "data channel {label} is not open (state {state})"
            ))),
            Err(error) => Err(Error::Webrtc(format!(
                "data channel {label} is closed: {error}"
            ))),
        }
    }

    pub(crate) async fn send_text(&self, label: &str, text: &str) -> Result<()> {
        if text.len() > self.config.max_message_bytes {
            return Err(Error::Limit("WebRTC data channel message"));
        }
        let channel = self.find_channel(label).await?;
        channel
            .send_text(text)
            .await
            .map_err(|error| Error::Webrtc(format!("data channel {label} send: {error}")))
    }

    pub(crate) async fn send_binary(&self, label: &str, data: &[u8]) -> Result<()> {
        if data.len() > self.config.max_message_bytes {
            return Err(Error::Limit("WebRTC data channel message"));
        }
        let channel = self.find_channel(label).await?;
        channel
            .send(BytesMut::from(data))
            .await
            .map_err(|error| Error::Webrtc(format!("data channel {label} send: {error}")))
    }
}

/// Whether an SDP offer carries a data channel (`m=application ... SCTP`).
pub(crate) fn offer_has_data_channel(sdp: &str) -> bool {
    sdp.lines().any(|line| {
        let line = line.trim();
        line.starts_with("m=application") && line.contains("SCTP")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_with_sctp_application_section_are_detected() {
        assert!(offer_has_data_channel(
            "m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n"
        ));
        assert!(!offer_has_data_channel(
            "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n"
        ));
    }

    #[test]
    fn data_channel_config_defaults_are_bounded() {
        let config = DataChannelConfig::default();
        assert!(config.enabled);
        assert!(config.max_channels_per_session > 0);
        assert!(config.max_message_bytes > 0);
        assert!(config.event_queue_capacity > 0);
        assert!(config.server_channels.is_empty());
    }

    #[test]
    fn spec_builder_sets_protocol_and_ordering() {
        let spec = DataChannelSpec::new("control")
            .with_protocol("rtflow.control")
            .unordered();
        assert_eq!(spec.label, "control");
        assert_eq!(spec.protocol, "rtflow.control");
        assert!(!spec.ordered);
        let init = spec.init();
        assert!(!init.ordered);
        assert_eq!(init.protocol, "rtflow.control");
    }

    #[test]
    fn message_text_only_decodes_string_messages() {
        let text = DataChannelMessage {
            is_string: true,
            data: Bytes::from_static(b"hello"),
        };
        assert_eq!(text.text().as_deref(), Some("hello"));
        let binary = DataChannelMessage {
            is_string: false,
            data: Bytes::from_static(b"hello"),
        };
        assert_eq!(binary.text(), None);
    }

    #[tokio::test]
    async fn send_reports_missing_and_disabled_channel() {
        let (events, _) = broadcast::channel(1);
        let enabled = SessionDataChannels::new(
            "session".into(),
            "/live/test".into(),
            SessionType::Play,
            DataChannelConfig::default(),
            events.clone(),
            CancellationToken::new(),
        );
        assert!(matches!(
            enabled.send_text("missing", "hi").await,
            Err(Error::NotFound(_))
        ));
        let disabled = SessionDataChannels::new(
            "session".into(),
            "/live/test".into(),
            SessionType::Play,
            DataChannelConfig {
                enabled: false,
                ..DataChannelConfig::default()
            },
            events,
            CancellationToken::new(),
        );
        assert!(matches!(
            disabled.send_binary("control", &[1, 2]).await,
            Err(Error::Unsupported(_))
        ));
        assert!(disabled.labels().is_empty());
    }
}
