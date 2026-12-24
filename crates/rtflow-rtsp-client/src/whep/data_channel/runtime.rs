use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use rtflow_core::error::{Error, Result};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use webrtc::data_channel::{DataChannel, DataChannelEvent as UpstreamEvent, RTCDataChannelState};
use webrtc::peer_connection::PeerConnection;

use super::{
    ClientDataChannelConfig, EventQueue, WhepDataChannelError, WhepDataChannelErrorKind,
    WhepDataChannelEvent, WhepDataChannelEventKind, WhepDataChannelInfo, WhepDataChannelMessage,
    WhepDataChannelSpec, WhepDataChannelState,
};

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

struct ChannelsState {
    entries: Vec<ChannelEntry>,
    active_tasks: usize,
    closing: bool,
    closed_labels: HashSet<String>,
}

#[derive(Clone, Copy)]
enum ChannelSelector<'a> {
    Label(&'a str),
    Id(usize),
}

impl ChannelSelector<'_> {
    fn describe(self) -> String {
        match self {
            Self::Label(label) => format!("WHEP data channel {label}"),
            Self::Id(id) => format!("WHEP data channel id {id}"),
        }
    }
}

/// Shared data channel state for one WHEP client connection.
pub(crate) struct ClientDataChannels {
    state: Mutex<ChannelsState>,
    queue: EventQueue,
    open_notify: Notify,
    cancel: CancellationToken,
    config: ClientDataChannelConfig,
}

impl ClientDataChannels {
    pub(crate) fn new(config: ClientDataChannelConfig, cancel: CancellationToken) -> Arc<Self> {
        let queue = EventQueue::new(config.max_queued_events);
        Arc::new(Self {
            state: Mutex::new(ChannelsState {
                entries: Vec::new(),
                active_tasks: 0,
                closing: false,
                closed_labels: HashSet::new(),
            }),
            queue,
            open_notify: Notify::new(),
            cancel,
            config,
        })
    }

    /// Cancel channel polling and close the event stream once active pollers
    /// have emitted their final `Closed` events.
    pub(crate) fn close(&self) {
        self.cancel.cancel();
        let close_now = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.closing = true;
            state.active_tasks == 0
        };
        self.open_notify.notify_waiters();
        if close_now {
            self.queue.close();
        }
    }

    pub(crate) fn on_transport_closed(&self) {
        self.close();
    }

    pub(crate) fn stream_closed(&self) -> bool {
        self.queue.is_closed()
    }

    pub(crate) async fn next_event(&self) -> Option<WhepDataChannelEvent> {
        self.queue.next().await
    }

    pub(crate) async fn next_event_timeout(
        &self,
        timeout: Duration,
    ) -> Option<WhepDataChannelEvent> {
        self.queue.next_timeout(timeout).await
    }

    pub(crate) fn labels(&self) -> Vec<String> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .entries
            .iter()
            .map(|entry| entry.label.clone())
            .collect()
    }

    /// Create a local channel and register it for event pumping.
    pub(crate) async fn create_local_channel(
        self: &Arc<Self>,
        pc: &Arc<dyn PeerConnection>,
        spec: &WhepDataChannelSpec,
    ) -> Result<usize> {
        let channel = self.prepare_local_channel(pc, spec).await?;
        self.register_local_channel(channel, spec.label.clone(), spec.protocol.clone())
            .await
    }

    /// Validate options and create the upstream channel without registering
    /// it yet (used when the channel must be part of a renegotiation offer).
    pub(crate) async fn prepare_local_channel(
        &self,
        pc: &Arc<dyn PeerConnection>,
        spec: &WhepDataChannelSpec,
    ) -> Result<Arc<dyn DataChannel>> {
        if self.cancel.is_cancelled() {
            return Err(Error::Closed);
        }
        spec.validate()?;
        {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closing || self.cancel.is_cancelled() {
                return Err(Error::Closed);
            }
            if self.config.max_channels > 0 && state.entries.len() >= self.config.max_channels {
                return Err(Error::Limit("WHEP data channel limit reached"));
            }
        }
        pc.create_data_channel(&spec.label, Some(spec.init()))
            .await
            .map_err(|error| Error::Media(format!("WHEP data channel: {error}")))
    }

    /// Register a previously created local channel for event pumping.
    pub(crate) async fn register_local_channel(
        self: &Arc<Self>,
        channel: Arc<dyn DataChannel>,
        label: String,
        protocol: String,
    ) -> Result<usize> {
        self.register(channel, label, protocol).await
    }

    /// Accept a channel created by the server.
    pub(crate) async fn accept_remote(self: &Arc<Self>, channel: Arc<dyn DataChannel>) {
        if !self.config.accept_remote || self.cancel.is_cancelled() {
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
        match self
            .register(channel.clone(), label.clone(), protocol)
            .await
        {
            Ok(_) => {}
            Err(Error::Limit(_)) => {
                let message = format!("data channel limit reached ({})", self.config.max_channels);
                self.emit(WhepDataChannelEvent {
                    channel_id: channel.id(),
                    label,
                    kind: WhepDataChannelEventKind::Error(WhepDataChannelError::new(
                        WhepDataChannelErrorKind::ChannelLimit,
                        message,
                    )),
                });
            }
            Err(error) => {
                tracing::debug!(%error, "WHEP client: remote data channel rejected");
            }
        }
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
        let rejected = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.closing || self.cancel.is_cancelled() {
                Some(Error::Closed)
            } else if self.config.max_channels > 0
                && state.entries.len() >= self.config.max_channels
            {
                Some(Error::Limit("WHEP data channel limit reached"))
            } else {
                state.entries.push(ChannelEntry {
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
                state.active_tasks += 1;
                state.closed_labels.remove(&label);
                None
            }
        };
        if let Some(error) = rejected {
            let _ = channel.close().await;
            return Err(error);
        }
        self.open_notify.notify_waiters();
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
                _ = self.cancel.cancelled() => {
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::Closed,
                    });
                    self.finish_channel(id, &label);
                    return;
                }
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
                    if message.data.len() > self.config.max_message_bytes {
                        self.emit_error(
                            id,
                            label.clone(),
                            WhepDataChannelErrorKind::MessageTooLarge,
                            format!(
                                "inbound message ({} bytes) exceeds max_data_channel_message_bytes ({})",
                                message.data.len(),
                                self.config.max_message_bytes
                            ),
                        );
                        continue;
                    }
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
                    self.emit_error(
                        id,
                        label.clone(),
                        WhepDataChannelErrorKind::Transport,
                        "data channel error".to_string(),
                    );
                }
                Some(UpstreamEvent::OnClosing) => {
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::Closing,
                    });
                }
                Some(UpstreamEvent::OnBufferedAmountLow) => {
                    let outstanding_bytes = channel.outstanding_bytes().await.unwrap_or(0);
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::BufferedAmountLow { outstanding_bytes },
                    });
                }
                Some(UpstreamEvent::OnBufferedAmountHigh) => {
                    let outstanding_bytes = channel.outstanding_bytes().await.unwrap_or(0);
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::BufferedAmountHigh { outstanding_bytes },
                    });
                }
                Some(UpstreamEvent::OnClose) => {
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::Closed,
                    });
                    self.finish_channel(id, &label);
                    return;
                }
                Some(_) => {}
                None => {
                    self.emit(WhepDataChannelEvent {
                        channel_id: id,
                        label: label.clone(),
                        kind: WhepDataChannelEventKind::Closed,
                    });
                    self.finish_channel(id, &label);
                    return;
                }
            }
        }
    }

    fn mark_open(&self, id: usize) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == id) {
            entry.open = true;
        }
    }

    fn finish_channel(&self, id: usize, label: &str) {
        let close_queue = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = state.entries.iter().position(|entry| entry.id == id) {
                let entry = state.entries.remove(index);
                state.closed_labels.insert(entry.label);
            } else {
                state.closed_labels.insert(label.to_string());
            }
            state.active_tasks = state.active_tasks.saturating_sub(1);
            state.closing && state.active_tasks == 0
        };
        self.open_notify.notify_waiters();
        if close_queue {
            self.queue.close();
        }
    }

    fn emit(&self, event: WhepDataChannelEvent) {
        self.queue.push(event);
    }

    fn emit_error(
        &self,
        channel_id: usize,
        label: String,
        kind: WhepDataChannelErrorKind,
        message: String,
    ) {
        self.emit(WhepDataChannelEvent {
            channel_id,
            label,
            kind: WhepDataChannelEventKind::Error(WhepDataChannelError::new(kind, message)),
        });
    }

    async fn find_channel(&self, selector: ChannelSelector<'_>) -> Result<Arc<dyn DataChannel>> {
        if self.cancel.is_cancelled() {
            return Err(Error::Closed);
        }
        let selected = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match selector {
                ChannelSelector::Label(label) => {
                    let mut selected: Option<(Arc<dyn DataChannel>, bool)> = None;
                    for entry in state.entries.iter() {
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
                    if selected.is_none() && state.closed_labels.contains(label) {
                        return Err(Error::Closed);
                    }
                    selected
                }
                ChannelSelector::Id(id) => state
                    .entries
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| (entry.channel.clone(), entry.open)),
            }
        };
        let display = selector.describe();
        let Some((channel, known_open)) = selected else {
            return Err(Error::NotFound(display));
        };
        if known_open {
            return Ok(channel);
        }
        match channel.ready_state().await {
            Ok(RTCDataChannelState::Open) => {
                self.mark_open(channel.id());
                Ok(channel)
            }
            Ok(state) => Err(Error::Webrtc(format!(
                "{display} is not open (state {state})"
            ))),
            Err(error) => Err(Error::Webrtc(format!("{display} is closed: {error}"))),
        }
    }

    fn entry_by_id(&self, id: usize) -> Result<Arc<dyn DataChannel>> {
        if self.cancel.is_cancelled() {
            return Err(Error::Closed);
        }
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.channel.clone())
            .ok_or_else(|| Error::NotFound(format!("WHEP data channel id {id}")))
    }

    fn check_message_size(&self, len: usize) -> Result<()> {
        if len > self.config.max_message_bytes {
            return Err(Error::Limit("WHEP data channel message"));
        }
        Ok(())
    }

    fn map_send_error(display: &str, error: webrtc::error::Error) -> Error {
        match error {
            webrtc::error::Error::ErrSendBufferFull => {
                Error::Limit("WHEP data channel send buffer is full")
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
        result.map_err(|error| Self::map_send_error(&selector.describe(), error))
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
        result.map_err(|error| Self::map_send_error(&selector.describe(), error))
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
            .map_err(|error| Error::Webrtc(format!("WHEP data channel id {id} close: {error}")))
    }

    pub(crate) async fn set_buffered_low_threshold(&self, id: usize, threshold: u32) -> Result<()> {
        let channel = self.entry_by_id(id)?;
        channel
            .set_buffered_amount_low_threshold(threshold)
            .await
            .map_err(|error| {
                Error::Webrtc(format!("WHEP data channel id {id} low threshold: {error}"))
            })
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
            .map_err(|error| {
                Error::Webrtc(format!("WHEP data channel id {id} high threshold: {error}"))
            })
    }

    pub(crate) async fn outstanding_bytes(&self, id: usize) -> Result<usize> {
        let channel = self.entry_by_id(id)?;
        channel.outstanding_bytes().await.map_err(|error| {
            Error::Webrtc(format!(
                "WHEP data channel id {id} outstanding bytes: {error}"
            ))
        })
    }

    pub(crate) async fn channels(&self) -> Vec<WhepDataChannelInfo> {
        let snapshot: Vec<_> = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .entries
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
                Ok(RTCDataChannelState::Open) => WhepDataChannelState::Open,
                Ok(RTCDataChannelState::Closing) => WhepDataChannelState::Closing,
                Ok(RTCDataChannelState::Closed) => WhepDataChannelState::Closed,
                Ok(_) => WhepDataChannelState::Connecting,
                Err(_) if open => WhepDataChannelState::Open,
                Err(_) => WhepDataChannelState::Closed,
            };
            infos.push(WhepDataChannelInfo {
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

    pub(crate) async fn wait_open(&self, label: &str, timeout: Duration) -> Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.open_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.cancel.is_cancelled() {
                return Err(Error::Closed);
            }
            let snapshot = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state
                    .entries
                    .iter()
                    .any(|entry| entry.label == label && entry.open)
                {
                    return Ok(());
                }
                let channels: Vec<_> = state
                    .entries
                    .iter()
                    .filter(|entry| entry.label == label)
                    .map(|entry| (entry.id, entry.channel.clone()))
                    .collect();
                let closed = state.closed_labels.contains(label);
                let closing = state.closing;
                (channels, closed, closing)
            };
            let (channels, closed, closing) = snapshot;
            if channels.is_empty() {
                if closed || closing {
                    return Err(Error::Closed);
                }
            } else {
                for (id, channel) in channels {
                    match channel.ready_state().await {
                        Ok(RTCDataChannelState::Open) => {
                            self.mark_open(id);
                            self.open_notify.notify_waiters();
                            return Ok(());
                        }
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
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(Error::Webrtc(format!(
                    "timed out waiting for data channel {label} to open"
                )));
            }
            let _ = tokio::time::timeout(left, &mut notified).await;
        }
    }
}

#[cfg(test)]
mod tests;
