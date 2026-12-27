//! Data channel metadata snapshot and open-wait helpers.

use std::time::Duration;

use rtflow_core::error::{Error, Result};
use webrtc::data_channel::RTCDataChannelState;

use super::super::{WhepDataChannelInfo, WhepDataChannelState};
use super::ClientDataChannels;

impl ClientDataChannels {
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
        let deadline = tokio::time::Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(tokio::time::Instant::now);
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
