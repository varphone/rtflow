//! WHEP client data channel types and runtime state.
//!
//! A WHEP client that wants data channels must create them before the offer is
//! sent ([`WhepDataChannelSpec`] in [`super::WhepClientOptions::data_channels`]);
//! the offer then carries the SCTP `m=application` section. Remote channels
//! created by the server are accepted through `on_data_channel`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use rtflow_core::error::{Error, Result};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use webrtc::data_channel::{
    DataChannel, DataChannelEvent as UpstreamEvent, RTCDataChannelInit, RTCDataChannelState,
};

/// A data channel to create before the WHEP offer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WhepDataChannelSpec {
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

impl WhepDataChannelSpec {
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

    pub(crate) fn init(&self) -> RTCDataChannelInit {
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
pub struct WhepDataChannelMessage {
    /// True when the peer sent a UTF-8 string (`send_text`).
    pub is_string: bool,
    /// Raw payload bytes (UTF-8 text when `is_string`).
    pub data: Bytes,
}

impl WhepDataChannelMessage {
    /// Decode the payload as UTF-8 text for string messages.
    pub fn text(&self) -> Option<String> {
        if self.is_string {
            String::from_utf8(self.data.to_vec()).ok()
        } else {
            None
        }
    }
}

/// Data channel lifecycle or payload event on a WHEP session.
#[derive(Clone, Debug)]
pub struct WhepDataChannelEvent {
    /// Upstream channel identifier.
    pub channel_id: usize,
    /// Channel label.
    pub label: String,
    /// Event details.
    pub kind: WhepDataChannelEventKind,
}

/// Kind of [`WhepDataChannelEvent`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum WhepDataChannelEventKind {
    /// Channel opened and is ready to send/receive.
    Open {
        /// Negotiated protocol string (may be empty).
        protocol: String,
    },
    /// A message arrived from the server.
    Message(WhepDataChannelMessage),
    /// Channel closed (by either side or after disconnect).
    Closed,
    /// Channel reported an error.
    Error(String),
}

struct ChannelEntry {
    id: usize,
    label: String,
    channel: Arc<dyn DataChannel>,
    open: bool,
    closed: bool,
}

/// Shared data channel state for one WHEP client connection.
pub(crate) struct ClientDataChannels {
    channels: Mutex<Vec<ChannelEntry>>,
    events: mpsc::Sender<WhepDataChannelEvent>,
    open_notify: Notify,
    cancel: CancellationToken,
}

impl ClientDataChannels {
    pub(crate) fn new(
        events: mpsc::Sender<WhepDataChannelEvent>,
        cancel: CancellationToken,
    ) -> Arc<Self> {
        Arc::new(Self {
            channels: Mutex::new(Vec::new()),
            events,
            open_notify: Notify::new(),
            cancel,
        })
    }

    pub(crate) fn close(&self) {
        self.cancel.cancel();
        self.open_notify.notify_waiters();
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

    /// Register a channel created by this client before the offer.
    pub(crate) async fn register_local(
        self: &Arc<Self>,
        channel: Arc<dyn DataChannel>,
        label: String,
        protocol: String,
    ) {
        self.register(channel, label, protocol).await;
    }

    /// Accept a channel created by the server.
    pub(crate) async fn accept_remote(self: &Arc<Self>, channel: Arc<dyn DataChannel>) {
        if self.cancel.is_cancelled() {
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
                    tracing::debug!(%error, "WHEP client: remote data channel closed before label");
                    return;
                }
            },
        };
        let protocol = channel.protocol().await.unwrap_or_default();
        self.register(channel, label, protocol).await;
    }

    async fn register(
        self: &Arc<Self>,
        channel: Arc<dyn DataChannel>,
        label: String,
        protocol: String,
    ) {
        if self.cancel.is_cancelled() {
            let _ = channel.close().await;
            return;
        }
        let id = channel.id();
        let ready = channel
            .ready_state()
            .await
            .unwrap_or(RTCDataChannelState::Connecting);
        let open = ready == RTCDataChannelState::Open;
        {
            let mut channels = self
                .channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            channels.push(ChannelEntry {
                id,
                label: label.clone(),
                channel: channel.clone(),
                open,
                closed: false,
            });
        }
        self.open_notify.notify_waiters();
        let runtime = self.clone();
        tokio::spawn(async move {
            runtime
                .poll_channel(channel, id, label, protocol, open)
                .await;
        });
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
            self.emit(WhepDataChannelEvent {
                channel_id: id,
                label: label.clone(),
                kind: WhepDataChannelEventKind::Open {
                    protocol: protocol.clone(),
                },
            });
        }
        loop {
            let event = tokio::select! {
                _ = self.cancel.cancelled() => break,
                event = channel.poll() => event,
            };
            match event {
                Some(UpstreamEvent::OnOpen) => {
                    self.mark_open(id);
                    self.open_notify.notify_waiters();
                    if !open_emitted {
                        open_emitted = true;
                        self.emit(WhepDataChannelEvent {
                            channel_id: id,
                            label: label.clone(),
                            kind: WhepDataChannelEventKind::Open {
                                protocol: protocol.clone(),
                            },
                        });
                    }
                }
                Some(UpstreamEvent::OnMessage(message)) => {
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::Message(WhepDataChannelMessage {
                            is_string: message.is_string,
                            data: Bytes::from(message.data),
                        }),
                    });
                }
                Some(UpstreamEvent::OnError) => {
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::Error("data channel error".into()),
                    });
                }
                Some(UpstreamEvent::OnClosing) => {}
                Some(UpstreamEvent::OnClose) => {
                    self.remove(id);
                    self.open_notify.notify_waiters();
                    if !self.cancel.is_cancelled() {
                        self.emit(WhepDataChannelEvent {
                            channel_id: id,
                            label: label.clone(),
                            kind: WhepDataChannelEventKind::Closed,
                        });
                    }
                    break;
                }
                Some(_) => {}
                None => {
                    self.remove(id);
                    self.open_notify.notify_waiters();
                    if !self.cancel.is_cancelled() {
                        self.emit(WhepDataChannelEvent {
                            channel_id: id,
                            label: label.clone(),
                            kind: WhepDataChannelEventKind::Closed,
                        });
                    }
                    break;
                }
            }
        }
        self.remove(id);
    }

    fn mark_open(&self, id: usize) {
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = channels.iter_mut().find(|entry| entry.id == id) {
            entry.open = true;
        }
    }

    fn emit(&self, event: WhepDataChannelEvent) {
        if let Err(error) = self.events.try_send(event) {
            tracing::debug!(%error, "WHEP client: data channel event queue full or closed");
        }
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

    fn channel_snapshot(&self, label: &str) -> Option<(Arc<dyn DataChannel>, bool)> {
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut selected = None;
        for entry in channels.iter() {
            if entry.closed || entry.label != label {
                continue;
            }
            if entry.open {
                return Some((entry.channel.clone(), true));
            }
            if selected.is_none() {
                selected = Some((entry.channel.clone(), false));
            }
        }
        selected
    }

    async fn find_channel(&self, label: &str) -> Result<Arc<dyn DataChannel>> {
        let Some((channel, known_open)) = self.channel_snapshot(label) else {
            return Err(Error::NotFound(format!("WHEP data channel {label}")));
        };
        if known_open {
            return Ok(channel);
        }
        match channel.ready_state().await {
            Ok(RTCDataChannelState::Open) => Ok(channel),
            Ok(state) => Err(Error::Webrtc(format!(
                "data channel {label} is not open (state {state})"
            ))),
            Err(error) => Err(Error::Webrtc(format!(
                "data channel {label} is closed: {error}"
            ))),
        }
    }

    pub(crate) async fn send_text(&self, label: &str, text: &str) -> Result<()> {
        let channel = self.find_channel(label).await?;
        channel
            .send_text(text)
            .await
            .map_err(|error| Error::Webrtc(format!("data channel {label} send: {error}")))
    }

    pub(crate) async fn send_binary(&self, label: &str, data: &[u8]) -> Result<()> {
        let channel = self.find_channel(label).await?;
        channel
            .send(BytesMut::from(data))
            .await
            .map_err(|error| Error::Webrtc(format!("data channel {label} send: {error}")))
    }

    pub(crate) async fn wait_open(&self, label: &str, timeout: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.open_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.cancel.is_cancelled() {
                return Err(Error::Closed);
            }
            if let Some((channel, known_open)) = self.channel_snapshot(label) {
                if known_open {
                    return Ok(());
                }
                match channel.ready_state().await {
                    Ok(RTCDataChannelState::Open) => return Ok(()),
                    Ok(RTCDataChannelState::Closing | RTCDataChannelState::Closed) => {
                        return Err(Error::Closed);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return Err(Error::Webrtc(format!(
                            "data channel {label} closed: {error}"
                        )));
                    }
                }
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(Error::Webrtc(format!(
                    "timed out waiting for data channel {label} to open"
                )));
            }
            let _ = tokio::time::timeout(left, &mut notified).await;
            if deadline <= tokio::time::Instant::now() {
                return Err(Error::Webrtc(format!(
                    "timed out waiting for data channel {label} to open"
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_builder_and_message_helpers() {
        let spec = WhepDataChannelSpec::new("control")
            .with_protocol("rtflow.control")
            .unordered();
        assert_eq!(spec.label, "control");
        assert_eq!(spec.protocol, "rtflow.control");
        assert!(!spec.ordered);
        let init = spec.init();
        assert_eq!(init.protocol, "rtflow.control");
        assert!(!init.ordered);
        let text = WhepDataChannelMessage {
            is_string: true,
            data: Bytes::from_static(b"hi"),
        };
        assert_eq!(text.text().as_deref(), Some("hi"));
        let binary = WhepDataChannelMessage {
            is_string: false,
            data: Bytes::from_static(b"hi"),
        };
        assert_eq!(binary.text(), None);
    }
}
