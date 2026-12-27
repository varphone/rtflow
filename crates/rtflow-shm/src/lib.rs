//! Shared-memory media ingest for rtflow (Linux memfd ring + eventfd).
//!
//! A producer process (any language; see `include/rtflow_shm.h` for the C
//! ABI) writes encoded access units into a ring buffer the server created
//! and passed via SCM_RIGHTS over a Unix socket. The server turns slots
//! into mount publications, so a device can stream into a stock
//! `rtflow-server` without linking rtflow at all.
//!
//! The ring layout is a stable, versioned ABI (`protocol::RING_VERSION`);
//! all multi-byte fields are little-endian with explicit offsets.

#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
#![warn(missing_docs)]

pub mod protocol;
pub mod ring;
#[cfg(target_os = "linux")]
mod unix;

pub mod consumer;
pub mod producer;

pub use consumer::ShmConsumer;
#[cfg(target_os = "linux")]
pub use consumer::{ServePublisherParams, serve_publisher};
pub use producer::{ConnectOptions, PushOutcome, ShmProducer};
pub use ring::{PushFrame, RingStats, SlotFrame};

/// Errors returned by rtflow-shm operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum ShmError {
    /// The calling platform has no memfd/eventfd (non-Linux target).
    Unsupported,
    /// Underlying OS error.
    Io(std::io::Error),
    /// Handshake rejected with this protocol status code (see protocol::STATUS_*).
    Handshake(i32),
    /// Invalid ring parameters (slot count/size, mapping length).
    InvalidArgument(&'static str),
    /// The peer closed the connection unexpectedly.
    Closed,
}

impl std::fmt::Display for ShmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShmError::Unsupported => {
                write!(f, "shared memory streaming is only supported on Linux")
            }
            ShmError::Io(e) => write!(f, "shm io error: {e}"),
            ShmError::Handshake(status) => write!(f, "shm handshake rejected (status {status})"),
            ShmError::InvalidArgument(msg) => write!(f, "invalid shm argument: {msg}"),
            ShmError::Closed => write!(f, "shm peer closed the connection"),
        }
    }
}

impl std::error::Error for ShmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ShmError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ShmError {
    fn from(e: std::io::Error) -> Self {
        ShmError::Io(e)
    }
}

/// Result alias used by this crate's public API.
pub type Result<T> = std::result::Result<T, ShmError>;
