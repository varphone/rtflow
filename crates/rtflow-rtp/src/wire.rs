//! Frame-level wire buffer: one allocation per access unit, not per packet.
//!
//! Building each datagram in its own `BytesMut` (then `split().freeze()`) makes
//! every packet after the first reallocate: once a `BytesMut` is split it is
//! shared, so the next write cannot reuse its tail. Packing a whole access
//! unit into one buffer and handing out `Bytes` slices keeps the send path at
//! one allocation per frame, which matters because there is one such buffer
//! per track per subscriber.

use crate::RtpPacket;
use bytes::{Bytes, BytesMut};

/// A contiguous wire buffer with one recorded range per segment.
#[derive(Debug, Default)]
pub struct WireFrame {
    buffer: BytesMut,
    /// Capacity of the last frozen frame: `freeze()` consumes the buffer, so
    /// the next frame re-allocates it once. Remembering the size keeps that at
    /// exactly one allocation per frame instead of geometric growth.
    retained_capacity: usize,
    ranges: Vec<(usize, usize)>,
    segments: Vec<Bytes>,
}

impl WireFrame {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a frame with room for `bytes` of encoded packets.
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            buffer: BytesMut::with_capacity(bytes),
            ..Self::default()
        }
    }

    /// Drop the previous frame, keeping both buffers for the next one.
    pub fn clear(&mut self) {
        self.buffer.clear();
        if self.buffer.capacity() < self.retained_capacity {
            self.buffer = BytesMut::with_capacity(self.retained_capacity);
        }
        self.ranges.clear();
        self.segments.clear();
    }

    /// Ensure room for `additional` more encoded bytes.
    pub fn reserve(&mut self, additional: usize) {
        self.buffer.reserve(additional);
    }

    /// Append one RTP packet and record it as a datagram.
    pub fn push_packet(&mut self, packet: &RtpPacket) {
        let start = self.buffer.len();
        packet.append_into(&mut self.buffer);
        self.ranges.push((start, self.buffer.len()));
    }

    /// Begin a segment at the current buffer end; pair with
    /// [`Self::append`] for the pieces and [`Self::finish_segment`].
    pub fn begin_segment(&mut self) -> usize {
        self.buffer.len()
    }

    /// Append bytes to the open segment without recording a range yet.
    pub fn append(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Close the segment started by [`Self::begin_segment`].
    pub fn finish_segment(&mut self, start: usize) {
        self.ranges.push((start, self.buffer.len()));
    }

    /// Append raw bytes and record them as one segment (e.g. an interleaved
    /// frame header that shares the write with its RTP packet).
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        let start = self.buffer.len();
        self.buffer.extend_from_slice(bytes);
        self.ranges.push((start, self.buffer.len()));
    }

    /// Number of recorded segments (datagrams) in the current frame.
    pub fn segment_count(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Byte range of every recorded segment, relative to [`Self::freeze`].
    pub fn ranges(&self) -> &[(usize, usize)] {
        &self.ranges
    }

    /// Take the encoded frame as one `Bytes` (no copy).
    ///
    /// The recorded [`Self::ranges`] still describe it, so a caller that needs
    /// both one big write and per-packet slices can freeze once and slice.
    pub fn freeze(&mut self) -> Bytes {
        let buffer = std::mem::take(&mut self.buffer);
        self.retained_capacity = self.retained_capacity.max(buffer.capacity());
        buffer.freeze()
    }

    /// One `Bytes` per segment, all slices of a single allocation.
    ///
    /// Idempotent for the current frame; call [`Self::clear`] before the next
    /// one. The returned slices keep the frame allocation alive.
    pub fn segments(&mut self) -> &[Bytes] {
        if self.segments.is_empty() && !self.ranges.is_empty() {
            let whole = self.freeze();
            self.segments.reserve(self.ranges.len());
            for &(start, end) in &self.ranges {
                self.segments.push(whole.slice(start..end));
            }
        }
        &self.segments
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RtpHeader;
    use bytes::Bytes;

    fn packet(sequence: u16, payload: usize) -> RtpPacket {
        RtpPacket {
            header: RtpHeader {
                marker: true,
                payload_type: 96,
                sequence,
                timestamp: 90_000,
                ssrc: 7,
            },
            payload: Bytes::from(vec![0xA5; payload]),
        }
    }

    #[test]
    fn segments_share_one_allocation_and_decode_back() {
        let mut frame = WireFrame::new();
        for sequence in 0..8u16 {
            frame.push_packet(&packet(sequence, 1200));
        }
        assert_eq!(frame.segment_count(), 8);
        assert_eq!(frame.ranges().len(), 8);
        assert_eq!(frame.segments().len(), 8);
        // Repeated calls are cheap and idempotent.
        assert_eq!(frame.segments().len(), 8);

        let segments = frame.segments().to_vec();
        for (index, segment) in segments.iter().enumerate() {
            let parsed = RtpPacket::parse(segment.clone()).unwrap();
            assert_eq!(parsed.header.sequence, index as u16);
            assert_eq!(parsed.payload.len(), 1200);
        }
    }

    #[test]
    fn freeze_exposes_the_whole_frame_and_its_ranges() {
        let mut frame = WireFrame::with_capacity(4096);
        frame.push_bytes(&[b'$', 0, 0, 5]);
        frame.push_packet(&packet(1, 100));
        assert_eq!(frame.segment_count(), 2);
        let ranges = frame.ranges().to_vec();
        let whole = frame.freeze();
        assert_eq!(whole.len(), 4 + 12 + 100);
        assert_eq!(&whole[ranges[0].0..ranges[0].1], &[b'$', 0, 0, 5]);
        let parsed = RtpPacket::parse(whole.slice(ranges[1].0..ranges[1].1)).unwrap();
        assert_eq!(parsed.header.sequence, 1);
    }

    #[test]
    fn clear_keeps_the_buffer_for_the_next_frame() {
        let mut frame = WireFrame::with_capacity(4096);
        frame.push_packet(&packet(1, 100));
        let _ = frame.segments();
        frame.clear();
        assert!(frame.is_empty());
        assert!(frame.segments().is_empty());
        // The frozen frame owned the allocation; the next frame restores the
        // same capacity with a single allocation.
        assert!(frame.buffer.capacity() >= 12 + 100);
        frame.push_bytes(b"abc");
        assert_eq!(frame.segments().len(), 1);
        assert_eq!(&frame.segments()[0][..], b"abc");
    }
}
