//! WHEP client data channel types and runtime state.
//!
//! A WHEP client that wants data channels must create them before the offer is
//! sent ([`WhepDataChannelSpec`] in [`super::WhepClientOptions::data_channels`]);
//! the offer then carries the SCTP `m=application` section. Remote channels
//! created by the server are accepted through `on_data_channel` when
//! [`super::WhepClientOptions::accept_remote_data_channels`] is enabled.

use bytes::Bytes;
use rtflow_core::error::{Error, Result};
use webrtc::data_channel::RTCDataChannelInit;

mod queue;
mod runtime;

pub(crate) use queue::EventQueue;
pub(crate) use runtime::ClientDataChannels;

/// Internal resource bounds for one WHEP client data-channel runtime.
#[derive(Clone, Debug)]
pub(crate) struct ClientDataChannelConfig {
    pub(crate) max_channels: usize,
    pub(crate) max_message_bytes: usize,
    pub(crate) max_queued_events: usize,
    pub(crate) accept_remote: bool,
}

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
    /// Out-of-band negotiated SCTP stream identifier (`None` = in-band DCEP).
    ///
    /// When set, the server must create a matching channel with the same stream id;
    /// no DCEP OPEN is exchanged.
    pub negotiated: Option<u16>,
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
            negotiated: None,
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

    /// Negotiate the channel out-of-band with a fixed SCTP stream id.
    pub fn with_negotiated(mut self, stream_id: u16) -> Self {
        self.negotiated = Some(stream_id);
        self
    }

    /// Validate WebRTC dictionary constraints before connecting.
    pub fn validate(&self) -> Result<()> {
        if self.label.len() > 65_535 {
            return Err(Error::InvalidConfig(
                "WHEP data channel label exceeds 65535 bytes".into(),
            ));
        }
        if self.protocol.len() > 65_535 {
            return Err(Error::InvalidConfig(
                "WHEP data channel protocol exceeds 65535 bytes".into(),
            ));
        }
        if self.max_retransmits.is_some() && self.max_packet_life_time.is_some() {
            return Err(Error::InvalidConfig(
                "WHEP data channel max_retransmits and max_packet_life_time are mutually exclusive"
                    .into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn init(&self) -> RTCDataChannelInit {
        RTCDataChannelInit {
            ordered: self.ordered,
            max_packet_life_time: self.max_packet_life_time,
            max_retransmits: self.max_retransmits,
            protocol: self.protocol.clone(),
            negotiated: self.negotiated,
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

/// Data channel lifecycle, payload, buffer or overflow event on a WHEP session.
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
    /// Channel is closing (DCEP close started).
    Closing,
    /// Channel closed (by either side or after disconnect).
    Closed,
    /// Channel reported an error or a message was dropped.
    Error(WhepDataChannelError),
    /// Outstanding send bytes dropped to or below the low threshold.
    BufferedAmountLow {
        /// Current outstanding bytes on the channel.
        outstanding_bytes: usize,
    },
    /// Outstanding send bytes reached or exceeded the high threshold.
    BufferedAmountHigh {
        /// Current outstanding bytes on the channel.
        outstanding_bytes: usize,
    },
    /// Message/buffer events were dropped because the event queue was full.
    Lagged {
        /// Number of dropped events since the previous delivered event.
        skipped: usize,
    },
}

/// Structured data-channel error carried by [`WhepDataChannelEventKind::Error`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WhepDataChannelError {
    /// Machine-readable error category.
    pub kind: WhepDataChannelErrorKind,
    /// Human-readable description.
    pub message: String,
}

impl WhepDataChannelError {
    /// Construct a structured data-channel error.
    pub fn new(kind: WhepDataChannelErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Category of a [`WhepDataChannelError`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WhepDataChannelErrorKind {
    /// Inbound or outbound message exceeds the configured byte limit.
    MessageTooLarge,
    /// Per-session channel limit was reached.
    ChannelLimit,
    /// Underlying data channel transport reported an error.
    Transport,
    /// Other data channel error.
    Other,
}

/// Negotiated state of a data channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WhepDataChannelState {
    /// Channel is connecting.
    Connecting,
    /// Channel is open and can send/receive.
    Open,
    /// Channel is closing.
    Closing,
    /// Channel is closed.
    Closed,
}

/// Snapshot of metadata for one negotiated data channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WhepDataChannelInfo {
    /// Upstream channel handle.
    pub channel_id: usize,
    /// Channel label.
    pub label: String,
    /// Negotiated sub-protocol name (may be empty).
    pub protocol: String,
    /// Guarantees in-order delivery.
    pub ordered: bool,
    /// Maximum retransmissions, or `None` for a reliable channel.
    pub max_retransmits: Option<u16>,
    /// Maximum packet lifetime in milliseconds, or `None` for a reliable channel.
    pub max_packet_life_time: Option<u16>,
    /// True when negotiated out-of-band.
    pub negotiated: bool,
    /// Current channel state.
    pub state: WhepDataChannelState,
}

/// Validate data-channel option values at connect time.
pub(crate) fn validate_specs(specs: &[WhepDataChannelSpec], max_channels: usize) -> Result<()> {
    let mut negotiated_ids = std::collections::BTreeSet::new();
    for (index, spec) in specs.iter().enumerate() {
        spec.validate().map_err(|error| {
            Error::InvalidConfig(format!("WHEP data_channels[{index}]: {error}"))
        })?;
        if let Some(stream_id) = spec.negotiated
            && !negotiated_ids.insert(stream_id)
        {
            return Err(Error::InvalidConfig(format!(
                "WHEP data_channels[{index}]: duplicate negotiated stream id {stream_id}"
            )));
        }
    }
    if max_channels > 0 && specs.len() > max_channels {
        return Err(Error::InvalidConfig(format!(
            "WHEP data_channels ({}) exceed max_data_channels ({max_channels})",
            specs.len()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_builder_sets_protocol_ordering_and_negotiated() {
        let spec = WhepDataChannelSpec::new("control")
            .with_protocol("rtflow.control")
            .unordered()
            .with_negotiated(6);
        assert_eq!(spec.label, "control");
        assert_eq!(spec.protocol, "rtflow.control");
        assert!(!spec.ordered);
        assert_eq!(spec.negotiated, Some(6));
        let init = spec.init();
        assert_eq!(init.protocol, "rtflow.control");
        assert!(!init.ordered);
        assert_eq!(init.negotiated, Some(6));
        spec.validate().unwrap();
    }

    #[test]
    fn spec_validation_rejects_conflicting_reliability_and_long_fields() {
        let mut spec = WhepDataChannelSpec::new("bad");
        spec.max_retransmits = Some(1);
        spec.max_packet_life_time = Some(10);
        assert!(matches!(spec.validate(), Err(Error::InvalidConfig(_))));

        let spec = WhepDataChannelSpec::new("x".repeat(65_536));
        assert!(matches!(spec.validate(), Err(Error::InvalidConfig(_))));

        let spec = WhepDataChannelSpec::new("bad").with_protocol("p".repeat(65_536));
        assert!(matches!(spec.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn validate_specs_rejects_duplicate_negotiated_ids_and_excess_channels() {
        let specs = vec![
            WhepDataChannelSpec::new("a").with_negotiated(2),
            WhepDataChannelSpec::new("b").with_negotiated(2),
        ];
        assert!(matches!(
            validate_specs(&specs, 8),
            Err(Error::InvalidConfig(_))
        ));
        let specs = vec![WhepDataChannelSpec::new("a"), WhepDataChannelSpec::new("b")];
        assert!(matches!(
            validate_specs(&specs, 1),
            Err(Error::InvalidConfig(_))
        ));
        validate_specs(&specs, 2).unwrap();
    }

    #[test]
    fn message_text_only_decodes_string_messages() {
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

    #[test]
    fn structured_errors_expose_kind_and_message() {
        let error = WhepDataChannelError::new(WhepDataChannelErrorKind::ChannelLimit, "limit");
        assert_eq!(error.kind, WhepDataChannelErrorKind::ChannelLimit);
        assert_eq!(error.message, "limit");
    }
}
