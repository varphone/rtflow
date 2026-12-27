//! Container-agnostic muxing abstractions, the writing counterpart of
//! [`super::demux::Demuxer`].

use super::MediaDescription;
use crate::AccessUnit;
use bytes::Bytes;
use rtflow_core::error::Result;

/// Sequential writer of encoded samples into one container or stream format.
///
/// Units arrive in the order the caller publishes them (decode order per
/// track). Implementations may buffer internally (segmenters, fragment
/// writers); pull-style muxers surface produced bytes through
/// [`Muxer::take_output`], file-sink muxers complete their output in
/// [`Muxer::finish`]. Dispatch is one vtable call per access unit (not per
/// RTP packet), so trait objects cost nothing measurable on the media path.
pub trait Muxer: Send {
    fn description(&self) -> &MediaDescription;
    fn write_unit(&mut self, unit: &AccessUnit) -> Result<()>;
    /// Drain bytes produced since the last call (pull-style muxers such as
    /// FLV tag writers). File-sink muxers return empty bytes.
    fn take_output(&mut self) -> Bytes {
        Bytes::new()
    }
    /// Flush and close. Returns trailing bytes not yet drained via
    /// `take_output` (empty for file-sink muxers, whose output is already
    /// complete on disk). Callers that need pulled bytes should drain via
    /// `take_output` before finishing or use this return value.
    fn finish(mut self: Box<Self>) -> Result<Bytes> {
        Ok(self.take_output())
    }
}
