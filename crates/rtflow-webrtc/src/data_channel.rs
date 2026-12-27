//! WebRTC data channels (SCTP/DCEP) for WHIP/WHEP sessions.
//!
//! Data channels travel on an SCTP association negotiated through an
//! `m=application ... UDP/DTLS/SCTP webrtc-datachannel` section. The server
//! accepts browser-created channels (`on_data_channel`) and can also open
//! configured or dynamically created channels.
//!
//! Applications interact through [`SessionRegistry`](crate::session::SessionRegistry):
//!
//! - `subscribe_data_channels` receives open/message/close/error/buffered events
//!   as a bounded broadcast stream (lagged subscribers skip old events).
//! - `send_data_channel_text` / `send_data_channel_binary` write to a named
//!   channel; `*_by_id` variants address a channel unambiguously, and
//!   `try_send_*` variants fail fast when the per-channel send buffer is full.
//! - `data_channels` lists negotiated channel metadata and `close_data_channel`
//!   closes a single channel.
//!
//! Inbound payloads are bounded by [`DataChannelConfig::max_message_bytes`];
//! channels per session are bounded by
//! [`DataChannelConfig::max_channels_per_session`]. Outbound sends use the
//! upstream send-buffer limit (`send_buffer_limit`) for back-pressure.

use bytes::Bytes;
use rtflow_core::error::{Error, Result};
use webrtc::data_channel::RTCDataChannelInit;

use crate::session::SessionType;

mod runtime;
pub(crate) use runtime::SessionDataChannels;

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

impl DataChannelConfig {
    /// Validate static data-channel configuration.
    ///
    /// Checks every configured channel spec, rejects duplicate out-of-band
    /// negotiated stream identifiers, and ensures the configured channel list
    /// fits the per-session channel limit.
    pub fn validate(&self) -> Result<()> {
        let mut negotiated_ids = std::collections::BTreeSet::new();
        for (index, spec) in self.server_channels.iter().enumerate() {
            spec.validate().map_err(|error| {
                Error::InvalidConfig(format!("data_channels.server_channels[{index}]: {error}"))
            })?;
            if let Some(stream_id) = spec.negotiated
                && !negotiated_ids.insert(stream_id)
            {
                return Err(Error::InvalidConfig(format!(
                    "data_channels.server_channels[{index}]: duplicate negotiated stream id {stream_id}"
                )));
            }
        }
        if self.max_channels_per_session > 0
            && self.server_channels.len() > self.max_channels_per_session
        {
            return Err(Error::InvalidConfig(format!(
                "data_channels: server_channels ({}) exceed max_channels_per_session ({})",
                self.server_channels.len(),
                self.max_channels_per_session
            )));
        }
        Ok(())
    }
}

/// Definition of a locally created data channel.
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
    /// Out-of-band negotiated SCTP stream identifier (`None` = in-band DCEP).
    ///
    /// When set, the peer must create a matching channel with the same stream id;
    /// no DCEP OPEN is exchanged.
    pub negotiated: Option<u16>,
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

    /// Validate WebRTC dictionary constraints before creating the channel.
    pub fn validate(&self) -> Result<()> {
        if self.label.len() > 65_535 {
            return Err(Error::InvalidConfig(
                "data channel label exceeds 65535 bytes".into(),
            ));
        }
        if self.protocol.len() > 65_535 {
            return Err(Error::InvalidConfig(
                "data channel protocol exceeds 65535 bytes".into(),
            ));
        }
        if self.max_retransmits.is_some() && self.max_packet_life_time.is_some() {
            return Err(Error::InvalidConfig(
                "max_retransmits and max_packet_life_time are mutually exclusive".into(),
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

/// Data channel lifecycle, payload or buffer event for a WebRTC session.
#[derive(Clone, Debug)]
pub struct DataChannelEvent {
    /// Session that owns the channel.
    pub session_id: String,
    /// Mount path of the session.
    pub mount: String,
    /// Publish (WHIP) or Play (WHEP).
    pub session_type: SessionType,
    /// Upstream channel handle (0 when a configured channel failed before creation).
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
    /// Channel is closing (DCEP close started).
    Closing,
    /// Channel closed (by either side, shutdown or failure).
    Closed,
    /// Channel error, rejected creation or an oversized message was dropped.
    Error(DataChannelError),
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
}

/// Structured data-channel error carried by [`DataChannelEventKind::Error`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataChannelError {
    /// Machine-readable error category.
    pub kind: DataChannelErrorKind,
    /// Human-readable description.
    pub message: String,
}

impl DataChannelError {
    /// Construct a structured data-channel error.
    pub fn new(kind: DataChannelErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

/// Category of a [`DataChannelError`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DataChannelErrorKind {
    /// Inbound or outbound message exceeds `max_message_bytes`.
    MessageTooLarge,
    /// Per-session channel limit was reached.
    ChannelLimit,
    /// Channel spec validation or creation failed.
    ChannelCreate,
    /// Underlying data channel transport reported an error.
    Transport,
    /// Other data channel error.
    Other,
}

/// Negotiated state of a data channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DataChannelState {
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
pub struct DataChannelInfo {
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
    pub state: DataChannelState,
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
        config.validate().unwrap();
    }

    #[test]
    fn spec_builder_sets_protocol_ordering_and_negotiated() {
        let spec = DataChannelSpec::new("control")
            .with_protocol("rtflow.control")
            .unordered()
            .with_negotiated(4);
        assert_eq!(spec.label, "control");
        assert_eq!(spec.protocol, "rtflow.control");
        assert!(!spec.ordered);
        assert_eq!(spec.negotiated, Some(4));
        let init = spec.init();
        assert!(!init.ordered);
        assert_eq!(init.protocol, "rtflow.control");
        assert_eq!(init.negotiated, Some(4));
        spec.validate().unwrap();
    }

    #[test]
    fn spec_validation_rejects_conflicting_reliability_and_long_fields() {
        let mut spec = DataChannelSpec::new("bad");
        spec.max_retransmits = Some(1);
        spec.max_packet_life_time = Some(10);
        assert!(matches!(spec.validate(), Err(Error::InvalidConfig(_))));

        let spec = DataChannelSpec::new("x".repeat(65_536));
        assert!(matches!(spec.validate(), Err(Error::InvalidConfig(_))));

        let spec = DataChannelSpec::new("bad").with_protocol("p".repeat(65_536));
        assert!(matches!(spec.validate(), Err(Error::InvalidConfig(_))));
    }

    #[test]
    fn config_validation_rejects_duplicate_negotiated_ids_and_excess_channels() {
        let config = DataChannelConfig {
            server_channels: vec![
                DataChannelSpec::new("a").with_negotiated(2),
                DataChannelSpec::new("b").with_negotiated(2),
            ],
            ..DataChannelConfig::default()
        };
        assert!(matches!(config.validate(), Err(Error::InvalidConfig(_))));

        let config = DataChannelConfig {
            max_channels_per_session: 1,
            server_channels: vec![DataChannelSpec::new("a"), DataChannelSpec::new("b")],
            ..DataChannelConfig::default()
        };
        assert!(matches!(config.validate(), Err(Error::InvalidConfig(_))));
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

    #[test]
    fn structured_errors_expose_kind_and_message() {
        let error = DataChannelError::new(DataChannelErrorKind::ChannelLimit, "limit");
        assert_eq!(error.kind, DataChannelErrorKind::ChannelLimit);
        assert_eq!(error.message, "limit");
    }
}
