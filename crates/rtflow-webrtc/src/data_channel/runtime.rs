use std::sync::Arc;
use std::sync::Mutex;
#[cfg(feature = "metrics")]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::{Bytes, BytesMut};
use rtflow_core::error::{Error, Result};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use webrtc::data_channel::{DataChannel, DataChannelEvent as UpstreamEvent, RTCDataChannelState};
use webrtc::peer_connection::PeerConnection;

use super::{
    DataChannelConfig, DataChannelError, DataChannelErrorKind, DataChannelEvent,
    DataChannelEventKind, DataChannelInfo, DataChannelMessage, DataChannelSpec, DataChannelState,
    offer_has_data_channel,
};
use crate::session::SessionType;

struct ChannelEntry {
    id: usize,
    label: String,
    channel: Arc<dyn DataChannel>,
    open: bool,
    protocol: String,
    ordered: bool,
    max_retransmits: Option<u16>,
    max_packet_life_time: Option<u16>,
    negotiated: bool,
}

#[derive(Clone, Copy)]
enum ChannelSelector<'a> {
    Label(&'a str),
    Id(usize),
}

impl ChannelSelector<'_> {
    fn describe(self) -> String {
        match self {
            Self::Label(label) => format!("data channel {label}"),
            Self::Id(id) => format!("data channel id {id}"),
        }
    }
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
    #[cfg(feature = "metrics")]
    metrics: OnceLock<Arc<rtflow_core::metrics::MetricsRegistry>>,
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
            #[cfg(feature = "metrics")]
            metrics: OnceLock::new(),
        })
    }

    #[cfg(feature = "metrics")]
    pub(crate) fn set_metrics(&self, metrics: Arc<rtflow_core::metrics::MetricsRegistry>) {
        let _ = self.metrics.set(metrics);
    }

    #[cfg(feature = "metrics")]
    fn metrics(&self) -> Option<&rtflow_core::metrics::MetricsRegistry> {
        self.metrics.get().map(Arc::as_ref)
    }

    fn metric_channel_added(&self) {
        #[cfg(feature = "metrics")]
        if let Some(metrics) = self.metrics() {
            metrics
                .webrtc_data_channels_active
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn metric_channel_removed(&self) {
        #[cfg(feature = "metrics")]
        if let Some(metrics) = self.metrics() {
            metrics
                .webrtc_data_channels_active
                .fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn metric_messages_sent(&self, bytes: usize) {
        let _ = bytes;
        #[cfg(feature = "metrics")]
        if let Some(metrics) = self.metrics() {
            metrics
                .webrtc_data_channel_messages_sent
                .fetch_add(1, Ordering::Relaxed);
            metrics
                .webrtc_data_channel_bytes_sent
                .fetch_add(bytes as u64, Ordering::Relaxed);
        }
    }

    fn metric_messages_received(&self, bytes: usize) {
        let _ = bytes;
        #[cfg(feature = "metrics")]
        if let Some(metrics) = self.metrics() {
            metrics
                .webrtc_data_channel_messages_received
                .fetch_add(1, Ordering::Relaxed);
            metrics
                .webrtc_data_channel_bytes_received
                .fetch_add(bytes as u64, Ordering::Relaxed);
        }
    }

    fn metric_messages_dropped(&self) {
        #[cfg(feature = "metrics")]
        if let Some(metrics) = self.metrics() {
            metrics
                .webrtc_data_channel_messages_dropped
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn metric_error(&self) {
        #[cfg(feature = "metrics")]
        if let Some(metrics) = self.metrics() {
            metrics
                .webrtc_data_channel_errors_total
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn labels(&self) -> Vec<String> {
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        channels.iter().map(|entry| entry.label.clone()).collect()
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
        if let Err(error) = self.register(channel, label, protocol).await {
            tracing::debug!(%error, "WebRTC: remote data channel rejected");
        }
    }

    /// Create server-configured channels before answering when the remote offer
    /// advertises a data-channel section. Safe to call on renegotiation; the
    /// configured list is only created once per session.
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
            if let Err(error) = self.create_local_channel(pc, &spec).await {
                tracing::warn!(label = %spec.label, %error, "WebRTC: create data channel failed");
            }
        }
    }

    /// Create and register a locally initiated channel (also used by dynamic
    /// creation once SCTP is already negotiated).
    pub(crate) async fn create_local_channel(
        self: &Arc<Self>,
        pc: &Arc<dyn PeerConnection>,
        spec: &DataChannelSpec,
    ) -> Result<usize> {
        if !self.config.enabled {
            return Err(Error::Unsupported(
                "WebRTC data channels are disabled".into(),
            ));
        }
        if self.cancel.is_cancelled() {
            return Err(Error::Closed);
        }
        if let Err(error) = spec.validate() {
            self.emit_error(
                0,
                spec.label.clone(),
                DataChannelErrorKind::ChannelCreate,
                format!("invalid data channel spec: {error}"),
            );
            return Err(error);
        }
        let channel = match pc.create_data_channel(&spec.label, Some(spec.init())).await {
            Ok(channel) => channel,
            Err(error) => {
                let message = format!("create data channel failed: {error}");
                self.emit_error(
                    0,
                    spec.label.clone(),
                    DataChannelErrorKind::ChannelCreate,
                    message.clone(),
                );
                return Err(Error::Webrtc(message));
            }
        };
        self.register(channel, spec.label.clone(), spec.protocol.clone())
            .await
    }

    async fn register(
        self: &Arc<Self>,
        channel: Arc<dyn DataChannel>,
        label: String,
        protocol: String,
    ) -> Result<usize> {
        if self.cancel.is_cancelled() {
            let _ = channel.close().await;
            return Err(Error::Closed);
        }
        let id = channel.id();
        let ready = channel
            .ready_state()
            .await
            .unwrap_or(RTCDataChannelState::Connecting);
        let open = ready == RTCDataChannelState::Open;
        let ordered = channel.ordered().await.unwrap_or(true);
        let max_retransmits = channel.max_retransmits().await.unwrap_or(None);
        let max_packet_life_time = channel.max_packet_life_time().await.unwrap_or(None);
        let negotiated = channel.negotiated().await.unwrap_or(false);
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
                    protocol: protocol.clone(),
                    ordered,
                    max_retransmits,
                    max_packet_life_time,
                    negotiated,
                });
                false
            }
        };
        if limit_reached {
            let message = format!(
                "data channel limit reached ({})",
                self.config.max_channels_per_session
            );
            self.emit_error(
                id,
                label,
                DataChannelErrorKind::ChannelLimit,
                message.clone(),
            );
            let _ = channel.close().await;
            return Err(Error::Limit("WebRTC data channel limit reached"));
        }
        self.metric_channel_added();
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
        Ok(id)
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
                _ = self.cancel.cancelled() => {
                    self.remove(id);
                    self.emit(id, label.clone(), DataChannelEventKind::Closed);
                    return;
                }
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
                        self.metric_messages_dropped();
                        self.emit_error(
                            id,
                            label.clone(),
                            DataChannelErrorKind::MessageTooLarge,
                            format!(
                                "inbound message ({} bytes) exceeds max_message_bytes ({})",
                                message.data.len(),
                                self.config.max_message_bytes
                            ),
                        );
                        continue;
                    }
                    self.metric_messages_received(message.data.len());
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
                    self.emit_error(
                        id,
                        label.clone(),
                        DataChannelErrorKind::Transport,
                        "data channel error".to_string(),
                    );
                }
                Some(UpstreamEvent::OnClosing) => {
                    self.emit(id, label.clone(), DataChannelEventKind::Closing);
                }
                Some(UpstreamEvent::OnBufferedAmountLow) => {
                    let outstanding_bytes = channel.outstanding_bytes().await.unwrap_or(0);
                    self.emit(
                        id,
                        label.clone(),
                        DataChannelEventKind::BufferedAmountLow { outstanding_bytes },
                    );
                }
                Some(UpstreamEvent::OnBufferedAmountHigh) => {
                    let outstanding_bytes = channel.outstanding_bytes().await.unwrap_or(0);
                    self.emit(
                        id,
                        label.clone(),
                        DataChannelEventKind::BufferedAmountHigh { outstanding_bytes },
                    );
                }
                Some(UpstreamEvent::OnClose) => {
                    self.remove(id);
                    self.emit(id, label.clone(), DataChannelEventKind::Closed);
                    return;
                }
                Some(_) => {}
                None => {
                    self.remove(id);
                    self.emit(id, label.clone(), DataChannelEventKind::Closed);
                    return;
                }
            }
        }
    }

    fn remove(&self, id: usize) {
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = channels.iter().position(|entry| entry.id == id) {
            channels.remove(index);
            drop(channels);
            self.metric_channel_removed();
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

    fn emit_error(
        &self,
        channel_id: usize,
        label: String,
        error_kind: DataChannelErrorKind,
        message: String,
    ) {
        self.metric_error();
        self.emit(
            channel_id,
            label,
            DataChannelEventKind::Error(DataChannelError::new(error_kind, message)),
        );
    }

    async fn find_channel(&self, selector: ChannelSelector<'_>) -> Result<Arc<dyn DataChannel>> {
        if !self.config.enabled {
            return Err(Error::Unsupported(
                "WebRTC data channels are disabled".into(),
            ));
        }
        let selected = {
            let channels = self
                .channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match selector {
                ChannelSelector::Label(label) => {
                    let mut selected: Option<(Arc<dyn DataChannel>, bool)> = None;
                    for entry in channels.iter() {
                        if entry.label != label {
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
                }
                ChannelSelector::Id(id) => channels
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| (entry.channel.clone(), entry.open)),
            }
        };
        let display = selector.describe();
        let Some((channel, known_open)) = selected else {
            return Err(Error::NotFound(format!("WebRTC {display}")));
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
                    if entry.id == channel.id() {
                        entry.open = true;
                    }
                }
                Ok(channel)
            }
            Ok(state) => Err(Error::Webrtc(format!(
                "{display} is not open (state {state})"
            ))),
            Err(error) => Err(Error::Webrtc(format!("{display} is closed: {error}"))),
        }
    }

    fn entry_by_id(&self, id: usize) -> Result<Arc<dyn DataChannel>> {
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        channels
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.channel.clone())
            .ok_or_else(|| Error::NotFound(format!("WebRTC data channel id {id}")))
    }

    fn check_message_size(&self, len: usize) -> Result<()> {
        if len > self.config.max_message_bytes {
            return Err(Error::Limit("WebRTC data channel message"));
        }
        Ok(())
    }

    fn map_send_error(display: &str, error: webrtc::error::Error) -> Error {
        match error {
            webrtc::error::Error::ErrSendBufferFull => {
                Error::Limit("WebRTC data channel send buffer is full")
            }
            other => Error::Webrtc(format!("{display} send: {other}")),
        }
    }

    async fn send_text_selector(
        &self,
        selector: ChannelSelector<'_>,
        text: &str,
        try_send: bool,
    ) -> Result<()> {
        self.check_message_size(text.len())?;
        let channel = self.find_channel(selector).await?;
        let result = if try_send {
            channel.try_send_text(text).await
        } else {
            channel.send_text(text).await
        };
        result.map_err(|error| Self::map_send_error(&selector.describe(), error))?;
        self.metric_messages_sent(text.len());
        Ok(())
    }

    async fn send_binary_selector(
        &self,
        selector: ChannelSelector<'_>,
        data: &[u8],
        try_send: bool,
    ) -> Result<()> {
        self.check_message_size(data.len())?;
        let channel = self.find_channel(selector).await?;
        let payload = BytesMut::from(data);
        let result = if try_send {
            channel.try_send(payload).await
        } else {
            channel.send(payload).await
        };
        result.map_err(|error| Self::map_send_error(&selector.describe(), error))?;
        self.metric_messages_sent(data.len());
        Ok(())
    }

    pub(crate) async fn send_text(&self, label: &str, text: &str) -> Result<()> {
        self.send_text_selector(ChannelSelector::Label(label), text, false)
            .await
    }

    pub(crate) async fn send_text_by_id(&self, id: usize, text: &str) -> Result<()> {
        self.send_text_selector(ChannelSelector::Id(id), text, false)
            .await
    }

    pub(crate) async fn try_send_text(&self, label: &str, text: &str) -> Result<()> {
        self.send_text_selector(ChannelSelector::Label(label), text, true)
            .await
    }

    pub(crate) async fn try_send_text_by_id(&self, id: usize, text: &str) -> Result<()> {
        self.send_text_selector(ChannelSelector::Id(id), text, true)
            .await
    }

    pub(crate) async fn send_binary(&self, label: &str, data: &[u8]) -> Result<()> {
        self.send_binary_selector(ChannelSelector::Label(label), data, false)
            .await
    }

    pub(crate) async fn send_binary_by_id(&self, id: usize, data: &[u8]) -> Result<()> {
        self.send_binary_selector(ChannelSelector::Id(id), data, false)
            .await
    }

    pub(crate) async fn try_send_binary(&self, label: &str, data: &[u8]) -> Result<()> {
        self.send_binary_selector(ChannelSelector::Label(label), data, true)
            .await
    }

    pub(crate) async fn try_send_binary_by_id(&self, id: usize, data: &[u8]) -> Result<()> {
        self.send_binary_selector(ChannelSelector::Id(id), data, true)
            .await
    }

    pub(crate) async fn close_channel(&self, id: usize) -> Result<()> {
        let channel = self.entry_by_id(id)?;
        channel
            .close()
            .await
            .map_err(|error| Error::Webrtc(format!("data channel id {id} close: {error}")))
    }

    pub(crate) async fn set_buffered_low_threshold(&self, id: usize, threshold: u32) -> Result<()> {
        let channel = self.entry_by_id(id)?;
        channel
            .set_buffered_amount_low_threshold(threshold)
            .await
            .map_err(|error| Error::Webrtc(format!("data channel id {id} low threshold: {error}")))
    }

    pub(crate) async fn set_buffered_high_threshold(
        &self,
        id: usize,
        threshold: u32,
    ) -> Result<()> {
        let channel = self.entry_by_id(id)?;
        channel
            .set_buffered_amount_high_threshold(threshold)
            .await
            .map_err(|error| Error::Webrtc(format!("data channel id {id} high threshold: {error}")))
    }

    pub(crate) async fn outstanding_bytes(&self, id: usize) -> Result<usize> {
        let channel = self.entry_by_id(id)?;
        channel.outstanding_bytes().await.map_err(|error| {
            Error::Webrtc(format!("data channel id {id} outstanding bytes: {error}"))
        })
    }

    pub(crate) async fn channels(&self) -> Vec<DataChannelInfo> {
        let snapshot: Vec<_> = {
            let channels = self
                .channels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            channels
                .iter()
                .map(|entry| {
                    (
                        entry.id,
                        entry.label.clone(),
                        entry.protocol.clone(),
                        entry.ordered,
                        entry.max_retransmits,
                        entry.max_packet_life_time,
                        entry.negotiated,
                        entry.open,
                        entry.channel.clone(),
                    )
                })
                .collect()
        };
        let mut infos = Vec::with_capacity(snapshot.len());
        for (
            channel_id,
            label,
            protocol,
            ordered,
            max_retransmits,
            max_packet_life_time,
            negotiated,
            open,
            channel,
        ) in snapshot
        {
            let state = match channel.ready_state().await {
                Ok(RTCDataChannelState::Open) => DataChannelState::Open,
                Ok(RTCDataChannelState::Closing) => DataChannelState::Closing,
                Ok(RTCDataChannelState::Closed) => DataChannelState::Closed,
                Ok(_) => DataChannelState::Connecting,
                Err(_) if open => DataChannelState::Open,
                Err(_) => DataChannelState::Closed,
            };
            infos.push(DataChannelInfo {
                channel_id,
                label,
                protocol,
                ordered,
                max_retransmits,
                max_packet_life_time,
                negotiated,
                state,
            });
        }
        infos
    }
}

#[cfg(test)]
mod tests;
