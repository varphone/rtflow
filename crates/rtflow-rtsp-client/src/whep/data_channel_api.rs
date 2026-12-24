//! Data channel application API for [`WhepClientSession`].

use std::time::Duration;

use rtflow_core::error::{Error, Result};

use super::WhepClientSession;
use super::data_channel::{WhepDataChannelEvent, WhepDataChannelInfo, WhepDataChannelSpec};

impl WhepClientSession {
    /// Next data channel event (open/message/closed/error/buffer), or `None`
    /// once the session transport closed and buffered events are drained.
    pub async fn next_data_channel_event(&mut self) -> Option<WhepDataChannelEvent> {
        self.data_channels.next_event().await
    }

    /// Next data channel event within `timeout`; `None` on timeout or close.
    ///
    /// Use [`Self::data_channel_stream_closed`] after `None` to distinguish a
    /// timeout from the stream ending.
    pub async fn next_data_channel_event_timeout(
        &mut self,
        timeout: Duration,
    ) -> Option<WhepDataChannelEvent> {
        self.data_channels.next_event_timeout(timeout).await
    }

    /// True once the data channel event stream is closed and will not yield
    /// further events (buffered events should still be drained first).
    pub fn data_channel_stream_closed(&self) -> bool {
        self.data_channels.stream_closed()
    }

    /// Labels of current data channels (client-created and server-created).
    pub fn data_channel_labels(&self) -> Vec<String> {
        self.data_channels.labels()
    }

    /// Snapshot metadata of all negotiated data channels.
    pub async fn data_channels(&self) -> Vec<WhepDataChannelInfo> {
        self.data_channels.channels().await
    }

    /// Wait until a named data channel is open.
    pub async fn wait_data_channel_open(&self, label: &str, timeout: Duration) -> Result<()> {
        self.data_channels.wait_open(label, timeout).await
    }

    /// Send a UTF-8 text message on a named data channel.
    pub async fn send_data_channel_text(&self, label: &str, text: &str) -> Result<()> {
        self.data_channels.send_text(label, text).await
    }

    /// Send a binary message on a named data channel.
    pub async fn send_data_channel_binary(&self, label: &str, data: &[u8]) -> Result<()> {
        self.data_channels.send_binary(label, data).await
    }

    /// Send a UTF-8 text message to a channel addressed by its handle.
    pub async fn send_data_channel_text_by_id(&self, channel_id: usize, text: &str) -> Result<()> {
        self.data_channels.send_text_by_id(channel_id, text).await
    }

    /// Send a binary message to a channel addressed by its handle.
    pub async fn send_data_channel_binary_by_id(
        &self,
        channel_id: usize,
        data: &[u8],
    ) -> Result<()> {
        self.data_channels.send_binary_by_id(channel_id, data).await
    }

    /// Send text by label without waiting when the send buffer is full.
    pub async fn try_send_data_channel_text(&self, label: &str, text: &str) -> Result<()> {
        self.data_channels.try_send_text(label, text).await
    }

    /// Send text by channel handle without waiting for send-buffer capacity.
    pub async fn try_send_data_channel_text_by_id(
        &self,
        channel_id: usize,
        text: &str,
    ) -> Result<()> {
        self.data_channels
            .try_send_text_by_id(channel_id, text)
            .await
    }

    /// Send binary by label without waiting when the send buffer is full.
    pub async fn try_send_data_channel_binary(&self, label: &str, data: &[u8]) -> Result<()> {
        self.data_channels.try_send_binary(label, data).await
    }

    /// Send binary by channel handle without waiting for send-buffer capacity.
    pub async fn try_send_data_channel_binary_by_id(
        &self,
        channel_id: usize,
        data: &[u8],
    ) -> Result<()> {
        self.data_channels
            .try_send_binary_by_id(channel_id, data)
            .await
    }

    /// Close a single data channel by handle.
    pub async fn close_data_channel(&self, channel_id: usize) -> Result<()> {
        self.data_channels.close_channel(channel_id).await
    }

    /// Set the low-water send-buffer threshold of a channel.
    pub async fn set_data_channel_buffered_amount_low_threshold(
        &self,
        channel_id: usize,
        threshold: u32,
    ) -> Result<()> {
        self.data_channels
            .set_buffered_low_threshold(channel_id, threshold)
            .await
    }

    /// Set the high-water send-buffer threshold of a channel.
    pub async fn set_data_channel_buffered_amount_high_threshold(
        &self,
        channel_id: usize,
        threshold: u32,
    ) -> Result<()> {
        self.data_channels
            .set_buffered_high_threshold(channel_id, threshold)
            .await
    }

    /// Bytes handed to the channel send pipeline but not yet released by SCTP.
    pub async fn data_channel_outstanding_bytes(&self, channel_id: usize) -> Result<usize> {
        self.data_channels.outstanding_bytes(channel_id).await
    }

    /// Create a new locally initiated channel on an established session.
    ///
    /// By default the initial WHEP offer pre-negotiates SCTP (via an internal
    /// bootstrap channel when no `data_channels` were configured), so this opens
    /// the channel in-band immediately. If `pre_negotiate_data_channels` was
    /// disabled and no channel was configured at connect time, SCTP is not
    /// negotiated and this returns [`Error::Unsupported`].
    pub async fn create_data_channel(&self, spec: WhepDataChannelSpec) -> Result<usize> {
        if self.closed {
            return Err(Error::Closed);
        }
        spec.validate()?;
        if self.pc.sctp().await.is_none() {
            return Err(Error::Unsupported(
                "WHEP data channels require SCTP negotiated in the initial offer; keep pre_negotiate_data_channels enabled or configure data_channels before connect"
                    .into(),
            ));
        }
        self.data_channels
            .create_local_channel(&self.pc, &spec)
            .await
    }
}
