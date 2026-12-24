//! Data channel application API for [`SessionRegistry`].

use std::sync::Arc;

use rtflow_core::error::{Error, Result};

use super::SessionRegistry;
use crate::data_channel::{DataChannelInfo, DataChannelSpec, SessionDataChannels};

impl SessionRegistry {
    async fn data_channels_for(&self, session_id: &str) -> Result<Arc<SessionDataChannels>> {
        let sessions = self.sessions.read().await;
        let session = sessions
            .get(session_id)
            .ok_or_else(|| Error::NotFound(format!("WebRTC session {session_id}")))?;
        let session = session.read().await;
        Ok(session.data_channels.clone())
    }

    /// Send a text message on a named data channel of a live session.
    pub async fn send_data_channel_text(
        &self,
        session_id: &str,
        label: &str,
        text: &str,
    ) -> Result<()> {
        let runtime = {
            let sessions = self.sessions.read().await;
            let session = sessions.get(session_id).ok_or_else(|| {
                rtflow_core::error::Error::NotFound(format!("WebRTC session {session_id}"))
            })?;
            let session = session.read().await;
            session.data_channels.clone()
        };
        runtime.send_text(label, text).await
    }

    /// Send a binary message on a named data channel of a live session.
    pub async fn send_data_channel_binary(
        &self,
        session_id: &str,
        label: &str,
        data: &[u8],
    ) -> Result<()> {
        let runtime = {
            let sessions = self.sessions.read().await;
            let session = sessions.get(session_id).ok_or_else(|| {
                rtflow_core::error::Error::NotFound(format!("WebRTC session {session_id}"))
            })?;
            let session = session.read().await;
            session.data_channels.clone()
        };
        runtime.send_binary(label, data).await
    }

    /// Labels of active data channels on a session (`None` if the session is gone).
    pub async fn data_channel_labels(&self, session_id: &str) -> Option<Vec<String>> {
        let sessions = self.sessions.read().await;
        let session = sessions.get(session_id)?.read().await;
        Some(session.data_channels.labels())
    }

    /// Metadata snapshot of all data channels on a session (`None` if gone).
    pub async fn data_channels(&self, session_id: &str) -> Option<Vec<DataChannelInfo>> {
        let runtime = self.data_channels_for(session_id).await.ok()?;
        Some(runtime.channels().await)
    }

    /// Send a text message to a data channel addressed by its handle.
    pub async fn send_data_channel_text_by_id(
        &self,
        session_id: &str,
        channel_id: usize,
        text: &str,
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .send_text_by_id(channel_id, text)
            .await
    }

    /// Send a binary message to a data channel addressed by its handle.
    pub async fn send_data_channel_binary_by_id(
        &self,
        session_id: &str,
        channel_id: usize,
        data: &[u8],
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .send_binary_by_id(channel_id, data)
            .await
    }

    /// Send text without waiting when the per-channel send buffer is full.
    pub async fn try_send_data_channel_text(
        &self,
        session_id: &str,
        label: &str,
        text: &str,
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .try_send_text(label, text)
            .await
    }

    /// Send text by channel handle without waiting for send-buffer capacity.
    pub async fn try_send_data_channel_text_by_id(
        &self,
        session_id: &str,
        channel_id: usize,
        text: &str,
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .try_send_text_by_id(channel_id, text)
            .await
    }

    /// Send binary without waiting when the per-channel send buffer is full.
    pub async fn try_send_data_channel_binary(
        &self,
        session_id: &str,
        label: &str,
        data: &[u8],
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .try_send_binary(label, data)
            .await
    }

    /// Send binary by channel handle without waiting for send-buffer capacity.
    pub async fn try_send_data_channel_binary_by_id(
        &self,
        session_id: &str,
        channel_id: usize,
        data: &[u8],
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .try_send_binary_by_id(channel_id, data)
            .await
    }

    /// Close a single data channel identified by its handle.
    pub async fn close_data_channel(&self, session_id: &str, channel_id: usize) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .close_channel(channel_id)
            .await
    }

    /// Set the low-water send-buffer threshold of a channel.
    pub async fn set_data_channel_buffered_amount_low_threshold(
        &self,
        session_id: &str,
        channel_id: usize,
        threshold: u32,
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .set_buffered_low_threshold(channel_id, threshold)
            .await
    }

    /// Set the high-water send-buffer threshold of a channel.
    pub async fn set_data_channel_buffered_amount_high_threshold(
        &self,
        session_id: &str,
        channel_id: usize,
        threshold: u32,
    ) -> Result<()> {
        self.data_channels_for(session_id)
            .await?
            .set_buffered_high_threshold(channel_id, threshold)
            .await
    }

    /// Outstanding bytes queued on a channel's send pipeline.
    pub async fn data_channel_outstanding_bytes(
        &self,
        session_id: &str,
        channel_id: usize,
    ) -> Result<usize> {
        self.data_channels_for(session_id)
            .await?
            .outstanding_bytes(channel_id)
            .await
    }

    /// Create a new locally initiated channel on an established session.
    ///
    /// Requires an already negotiated SCTP association.
    pub async fn create_data_channel(
        &self,
        session_id: &str,
        spec: DataChannelSpec,
    ) -> Result<usize> {
        let (pc, runtime) = {
            let sessions = self.sessions.read().await;
            let session = sessions
                .get(session_id)
                .ok_or_else(|| Error::NotFound(format!("WebRTC session {session_id}")))?;
            let session = session.read().await;
            (session.pc.clone(), session.data_channels.clone())
        };
        let pc =
            pc.ok_or_else(|| Error::Unsupported("WebRTC session has no peer connection".into()))?;
        if pc.sctp().await.is_none() {
            return Err(Error::Unsupported(
                "WebRTC data channels require an SCTP data channel section".into(),
            ));
        }
        runtime.create_local_channel(&pc, &spec).await
    }
}
