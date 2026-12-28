//! Carrier framing for RTSP control streams.
//!
//! Demultiplexes a single TCP stream carrying RTSP messages and binary
//! interleaved frames into [`InboundFrame`] values.
#![warn(missing_docs)]

use bytes::BytesMut;
use rtflow_core::error::Result;
use rtflow_rtsp::{self as rtsp, InterleavedFrame, Message};
/// One complete inbound unit demultiplexed from a connection stream.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum InboundFrame {
    /// A parsed RTSP control message (request or response).
    Rtsp(Message),
    /// A binary interleaved data frame (`$` channel framing).
    Interleaved(InterleavedFrame),
}
/// Incremental demultiplexer for one RTSP-over-TCP connection.
///
/// Feed arbitrary socket chunks with [`ConnectionFramer::push`], then pull
/// complete frames with [`ConnectionFramer::next_frame`].
#[derive(Debug)]
pub struct ConnectionFramer {
    buffer: BytesMut,
    max_header: usize,
    max_body: usize,
    max_interleaved: usize,
}
impl ConnectionFramer {
    /// Create a framer with byte caps for RTSP headers, bodies and
    /// interleaved frames (oversized input is rejected by the parsers).
    pub fn new(max_header: usize, max_body: usize, max_interleaved: usize) -> Self {
        Self {
            buffer: BytesMut::with_capacity(4096),
            max_header,
            max_body,
            max_interleaved,
        }
    }
    /// Append raw bytes received from the socket.
    pub fn push(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data)
    }

    /// Peek the RTSP version token from the first complete line in the
    /// framer's buffer. Works across chunk boundaries, unlike peeking at the
    /// latest socket read.
    pub fn peek_version(&self) -> Option<String> {
        rtsp::message::peek_version(&self.buffer)
    }

    /// Bytes buffered but not yet consumed as a complete frame.
    ///
    /// Used by the RTSP server to implement the slowloris guard: a peer that
    /// drips half a request and never finishes must not hold the session.
    pub fn pending_bytes(&self) -> usize {
        self.buffer.len()
    }
    /// Pop the next complete frame, or `None` if more bytes are needed.
    pub fn next_frame(&mut self) -> Result<Option<InboundFrame>> {
        if self.buffer.first() == Some(&b'$') {
            return InterleavedFrame::parse(&mut self.buffer, self.max_interleaved)
                .map(|value| value.map(InboundFrame::Interleaved));
        }
        rtsp::parse(&mut self.buffer, self.max_header, self.max_body)
            .map(|value| value.map(InboundFrame::Rtsp))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peek_version_waits_for_a_complete_line() {
        let mut f = ConnectionFramer::new(1024, 1024, 1024);
        f.push(b"RTS");
        assert_eq!(f.peek_version(), None);
        f.push(b"P/2.0 OPTIONS rtsp://example/x RTSP/2.0\r\nCSeq: 1\r\n\r\n");
        assert_eq!(f.peek_version().as_deref(), Some("RTSP/2.0"));
    }

    #[test]
    fn mixed_frames() {
        let mut f = ConnectionFramer::new(1024, 1024, 1024);
        f.push(b"RTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n$\x00\x00\x01x");
        assert!(matches!(
            f.next_frame().unwrap(),
            Some(InboundFrame::Rtsp(_))
        ));
        assert!(matches!(
            f.next_frame().unwrap(),
            Some(InboundFrame::Interleaved(_))
        ));
    }
}
