//! RTP packet, jitter-buffer and codec payload primitives.
#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod jitter;
mod packet;
mod payload;
mod wire;

pub use jitter::{JitterBuffer, JitterBufferConfig};
pub use packet::{RtpHeader, RtpPacket};
pub use payload::{Depacketizer, Packetizer};
pub use wire::WireFrame;
