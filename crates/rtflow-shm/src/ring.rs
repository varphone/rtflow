//! Shared-memory ring core: memfd creation, mmap, slot write/read with
//! release/acquire commit semantics. Platform implementation is Linux-only;
//! other targets get `Unsupported` stubs with the same public types.

use crate::protocol::*;
use crate::{PushOutcome, ShmError};
use bytes::Bytes;
use rtflow_media::Codec;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};

/// One frame as written by a producer (payload borrowed, copied into a slot).
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct PushFrame<'a> {
    /// Track id in the mount description.
    pub track_id: u8,
    /// Encoded payload codec (must match the track in the description).
    pub codec: Codec,
    /// Presentation timestamp, nanoseconds (monotonic media timeline).
    pub pts_ns: u64,
    /// Decode timestamp, nanoseconds (implies has_dts when `Some`).
    pub dts_ns: Option<i64>,
    /// RTP timestamp override; 0 lets the consumer derive it from pts.
    pub rtp_ts: u32,
    /// Whether this access unit is a keyframe.
    pub keyframe: bool,
    /// Encoded payload bytes (e.g. one Annex-B access unit).
    pub payload: &'a [u8],
}

impl<'a> PushFrame<'a> {
    /// Create a frame for `codec` on `track_id` at `pts_ns` (no dts/rtp_ts
    /// override, not a keyframe unless marked with `with_keyframe`).
    pub fn new(track_id: u8, codec: Codec, pts_ns: u64, payload: &'a [u8]) -> Self {
        Self {
            track_id,
            codec,
            pts_ns,
            dts_ns: None,
            rtp_ts: 0,
            keyframe: false,
            payload,
        }
    }

    /// Set the decode timestamp (nanoseconds).
    pub fn with_dts(mut self, dts_ns: i64) -> Self {
        self.dts_ns = Some(dts_ns);
        self
    }

    /// Set an explicit RTP timestamp (0 lets the consumer derive it from pts).
    pub fn with_rtp_ts(mut self, rtp_ts: u32) -> Self {
        self.rtp_ts = rtp_ts;
        self
    }

    /// Mark (or clear) the keyframe flag.
    pub fn with_keyframe(mut self, keyframe: bool) -> Self {
        self.keyframe = keyframe;
        self
    }
}

/// One committed slot read back by the consumer (payload copied out).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SlotFrame {
    /// Track id as written by the producer (validated by the consumer).
    pub track_id: u8,
    /// Raw wire codec id (see protocol::codec_to_wire).
    pub codec_wire: u8,
    /// Presentation timestamp, nanoseconds.
    pub pts_ns: u64,
    /// Decode timestamp, nanoseconds, when the producer set one.
    pub dts_ns: Option<i64>,
    /// RTP timestamp as written (0 = derive from pts).
    pub rtp_ts: u32,
    /// Whether this access unit is a keyframe.
    pub keyframe: bool,
    /// Encoded payload bytes copied out of the slot.
    pub payload: Bytes,
}

/// Snapshot of the shared ring counters (all fields read from the header).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingStats {
    /// Last committed producer sequence (0 = nothing pushed yet).
    pub producer_seq: u64,
    /// Last consumed sequence (0 = nothing consumed yet).
    pub consumer_seq: u64,
    /// Failed producer push attempts (ring full or larger than one
    /// slot); a retrying producer (e.g. `push_wait`) counts each attempt.
    pub dropped_frames: u64,
    /// Frames rejected by the consumer (corrupt or non-matching slots).
    pub consumer_dropped: u64,
    /// Producer monotonic heartbeat (ns); refreshed on every push attempt.
    pub heartbeat_ns: u64,
}

#[cfg(target_os = "linux")]
pub(crate) struct Mapping {
    ptr: *mut u8,
    len: usize,
    pub(crate) fd: OwnedFd,
    // Geometry cached at map time. The shared header is writable by the
    // producer process, so hot paths must never re-derive offsets from it.
    pub(crate) slot_count: u32,
    pub(crate) slot_size: u32,
    pub(crate) header_size: u32,
}

#[cfg(target_os = "linux")]
impl Mapping {
    pub(crate) fn create_named(
        slots: u32,
        slot_size: u32,
        name: &str,
    ) -> Result<(Self, OwnedFd, OwnedFd), ShmError> {
        validate_ring_geometry(slots, slot_size, HEADER_SIZE).map_err(ShmError::InvalidArgument)?;
        let total = ring_total_len(slots, slot_size)
            .ok_or(ShmError::InvalidArgument("ring mapping size overflow"))?;
        let truncated: String = name.chars().take(240).collect();
        let cname = std::ffi::CString::new(truncated)
            .map_err(|_| ShmError::InvalidArgument("ring name contains NUL"))?;
        let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::ftruncate(fd.as_raw_fd(), total as libc::off_t) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let mut map = Self::map_raw(&fd, total)?;
        map.write_u32(RH_MAGIC, RING_MAGIC);
        map.write_u32(RH_VERSION, RING_VERSION);
        map.write_u32(RH_SLOT_COUNT, slots);
        map.write_u32(RH_SLOT_SIZE, slot_size);
        map.write_u32(RH_HEADER_SIZE, HEADER_SIZE);
        map.write_u32(RH_FLAGS, 0);
        for off in [
            RH_PRODUCER_SEQ,
            RH_CONSUMER_SEQ,
            RH_DROPPED_FRAMES,
            RH_CONSUMER_DROPPED,
            RH_HEARTBEAT_NS,
        ] {
            map.atomic_u64(off).store(0, Ordering::Relaxed);
        }
        map.slot_count = slots;
        map.slot_size = slot_size;
        map.header_size = HEADER_SIZE;
        let data_ev = make_eventfd()?;
        let space_ev = make_eventfd()?;
        Ok((map, data_ev, space_ev))
    }

    pub(crate) fn from_fd(fd: OwnedFd, len: usize) -> Result<Self, ShmError> {
        if len < HEADER_SIZE as usize {
            return Err(ShmError::InvalidArgument(
                "mapping shorter than ring header",
            ));
        }
        let mut map = Self::map_raw(&fd, len)?;
        if map.read_u32(RH_MAGIC) != RING_MAGIC || map.read_u32(RH_VERSION) != RING_VERSION {
            return Err(ShmError::Handshake(STATUS_BAD_RING));
        }
        let slot_count = map.read_u32(RH_SLOT_COUNT);
        let slot_size = map.read_u32(RH_SLOT_SIZE);
        let header_size = map.read_u32(RH_HEADER_SIZE);
        validate_ring_geometry(slot_count, slot_size, header_size)
            .map_err(ShmError::InvalidArgument)?;
        if ring_total_len(slot_count, slot_size) != Some(len) {
            return Err(ShmError::InvalidArgument(
                "mapping length does not match ring header",
            ));
        }
        map.slot_count = slot_count;
        map.slot_size = slot_size;
        map.header_size = header_size;
        Ok(map)
    }

    fn map_raw(fd: &OwnedFd, len: usize) -> Result<Self, ShmError> {
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(Self {
            ptr: ptr as *mut u8,
            len,
            fd: fd.try_clone()?,
            slot_count: 0,
            slot_size: 0,
            header_size: 0,
        })
    }

    /// Snapshot of the shared ring counters.
    pub(crate) fn stats(&self) -> RingStats {
        RingStats {
            producer_seq: self.atomic_u64(RH_PRODUCER_SEQ).load(Ordering::Relaxed),
            consumer_seq: self.atomic_u64(RH_CONSUMER_SEQ).load(Ordering::Relaxed),
            dropped_frames: self.atomic_u64(RH_DROPPED_FRAMES).load(Ordering::Relaxed),
            consumer_dropped: self.atomic_u64(RH_CONSUMER_DROPPED).load(Ordering::Relaxed),
            heartbeat_ns: self.atomic_u64(RH_HEARTBEAT_NS).load(Ordering::Relaxed),
        }
    }

    pub(crate) fn atomic_u64(&self, offset: usize) -> &AtomicU64 {
        unsafe { AtomicU64::from_ptr(self.ptr.add(offset) as *mut u64) }
    }
    pub(crate) fn atomic_u32(&self, offset: usize) -> &AtomicU32 {
        unsafe { AtomicU32::from_ptr(self.ptr.add(offset) as *mut u32) }
    }
    fn write_u32(&self, offset: usize, value: u32) {
        self.atomic_u32(offset).store(value, Ordering::Relaxed);
    }
    pub(crate) fn read_u32(&self, offset: usize) -> u32 {
        self.atomic_u32(offset).load(Ordering::Relaxed)
    }
    fn u8_at(&self, offset: usize) -> u8 {
        unsafe { self.ptr.add(offset).read_volatile() }
    }
    fn put_u8(&self, offset: usize, value: u8) {
        unsafe { self.ptr.add(offset).write_volatile(value) };
    }
    pub(crate) fn payload_bytes(&self, slot_offset: usize, len: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.add(slot_offset), len) }
    }
    pub(crate) fn write_payload(&self, slot_offset: usize, data: &[u8]) {
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.ptr.add(slot_offset), data.len())
        };
    }
    pub(crate) fn slot_offset(&self, index: u32) -> usize {
        (self.header_size as usize)
            .saturating_add((index as usize).saturating_mul(self.slot_size as usize))
    }
}

#[cfg(target_os = "linux")]
impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.len) };
    }
}

#[cfg(target_os = "linux")]
unsafe impl Send for Mapping {}

#[cfg(target_os = "linux")]
pub(crate) fn make_eventfd() -> Result<OwnedFd, ShmError> {
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd;

/// Producer-side ring writer over a shared mapping.
#[cfg(target_os = "linux")]
pub(crate) struct RingWriter {
    map: Mapping,
    next_seq: u64,
}

/// Consumer-side ring reader over a shared mapping.
#[cfg(target_os = "linux")]
pub(crate) struct RingReader {
    map: Mapping,
    next_seq: u64,
}

/// Next sequence after `last`: checked, wrapping to 1 (skipping the
/// invalid 0) instead of overflowing on a corrupt/clamped header value.
#[cfg(target_os = "linux")]
fn seq_after(last: u64) -> u64 {
    last.checked_add(1).unwrap_or(1)
}

#[cfg(target_os = "linux")]
impl RingWriter {
    pub(crate) fn new(map: Mapping) -> Self {
        let next_seq = seq_after(map.atomic_u64(RH_PRODUCER_SEQ).load(Ordering::Acquire));
        Self { map, next_seq }
    }

    pub(crate) fn capacity(&self) -> usize {
        (self.map.slot_size as usize).saturating_sub(SLOT_HEADER_SIZE as usize)
    }

    pub(crate) fn stats(&self) -> RingStats {
        self.map.stats()
    }

    pub(crate) fn push(&mut self, frame: &PushFrame<'_>) -> PushOutcome {
        // Heartbeat on every attempt (accepted or dropped): its age
        // measures producer-loop liveness, not just deliveries.
        self.map
            .atomic_u64(RH_HEARTBEAT_NS)
            .store(monotonic_ns(), Ordering::Relaxed);
        let capacity = self.capacity();
        if frame.payload.len() > capacity {
            self.map
                .atomic_u64(RH_DROPPED_FRAMES)
                .fetch_add(1, Ordering::Relaxed);
            return PushOutcome::DroppedTooLarge;
        }
        let slot_count = self.map.slot_count as u64;
        if slot_count == 0 {
            self.map
                .atomic_u64(RH_DROPPED_FRAMES)
                .fetch_add(1, Ordering::Relaxed);
            return PushOutcome::DroppedFull;
        }
        let consumer_raw = self.map.atomic_u64(RH_CONSUMER_SEQ).load(Ordering::Acquire);
        // Epoch reset: seq_after(u64::MAX) restarts at 1, so a MAX
        // consumer_seq is read as 0 in the new epoch (otherwise writer
        // and reader would deadlock after a corrupt/wrapped header).
        // Any other consumer_seq ahead of next_seq means the shared
        // counters were corrupted; treat the ring as full, never wrap.
        let consumer = if consumer_raw == u64::MAX {
            0
        } else {
            consumer_raw
        };
        if self
            .next_seq
            .checked_sub(consumer)
            .is_none_or(|in_flight| in_flight > slot_count)
        {
            self.map
                .atomic_u64(RH_DROPPED_FRAMES)
                .fetch_add(1, Ordering::Relaxed);
            return PushOutcome::DroppedFull;
        }
        let seq = self.next_seq;
        let off = self
            .map
            .slot_offset(seq.wrapping_sub(1).checked_rem(slot_count).unwrap_or(0) as u32);
        // Payload and header fields first; the seq release-store below is
        // the commit point the consumer synchronizes on.
        self.map
            .write_payload(off.saturating_add(SLOT_HEADER_SIZE as usize), frame.payload);
        self.map
            .atomic_u64(off.saturating_add(SH_PTS_NS))
            .store(frame.pts_ns, Ordering::Relaxed);
        self.map
            .atomic_u64(off.saturating_add(SH_DTS_NS))
            .store(frame.dts_ns.unwrap_or(0) as u64, Ordering::Relaxed);
        self.map
            .atomic_u32(off.saturating_add(SH_RTP_TS))
            .store(frame.rtp_ts, Ordering::Relaxed);
        self.map
            .atomic_u32(off.saturating_add(SH_LEN))
            .store(frame.payload.len() as u32, Ordering::Relaxed);
        self.map
            .put_u8(off.saturating_add(SH_TRACK_ID), frame.track_id);
        self.map
            .put_u8(off.saturating_add(SH_CODEC), codec_to_wire(frame.codec));
        let mut flags = 0u8;
        if frame.keyframe {
            flags |= SLOT_FLAG_KEYFRAME;
        }
        if frame.dts_ns.is_some() {
            flags |= SLOT_FLAG_HAS_DTS;
        }
        self.map.put_u8(off.saturating_add(SH_FLAGS), flags);
        self.map.put_u8(off.saturating_add(SH_RESERVED8), 0);
        for word in 0..3usize {
            self.map
                .atomic_u32(
                    off.saturating_add(SH_RESERVED32)
                        .saturating_add(word.saturating_mul(4)),
                )
                .store(0, Ordering::Relaxed);
        }
        self.map
            .atomic_u64(off.saturating_add(SH_SEQ))
            .store(seq, Ordering::Release);
        self.map
            .atomic_u64(RH_PRODUCER_SEQ)
            .store(seq, Ordering::Release);
        self.next_seq = seq_after(self.next_seq);
        PushOutcome::Accepted
    }
}

#[cfg(target_os = "linux")]
impl RingReader {
    pub(crate) fn new(map: Mapping) -> Self {
        let next_seq = seq_after(map.atomic_u64(RH_CONSUMER_SEQ).load(Ordering::Acquire));
        Self { map, next_seq }
    }

    /// Pop the next committed frame in sequence order, if any.
    pub(crate) fn poll_frame(&mut self) -> Option<SlotFrame> {
        let slot_count = self.map.slot_count as u64;
        if slot_count == 0 {
            return None;
        }
        let capacity = (self.map.slot_size as usize).saturating_sub(SLOT_HEADER_SIZE as usize);
        loop {
            let off = self.map.slot_offset(
                self.next_seq
                    .wrapping_sub(1)
                    .checked_rem(slot_count)
                    .unwrap_or(0) as u32,
            );
            if self
                .map
                .atomic_u64(off.saturating_add(SH_SEQ))
                .load(Ordering::Acquire)
                != self.next_seq
            {
                return None;
            }
            let len = self
                .map
                .atomic_u32(off.saturating_add(SH_LEN))
                .load(Ordering::Relaxed) as usize;
            if len > capacity {
                // Corrupt length from a misbehaving producer: skip this seq so
                // the stream can resync on the next committed frame. Loop,
                // never recurse (a corrupt ring could be slot_count deep).
                self.note_invalid();
                self.advance();
                continue;
            }
            let flags = self.map.u8_at(off.saturating_add(SH_FLAGS));
            let frame = SlotFrame {
                track_id: self.map.u8_at(off.saturating_add(SH_TRACK_ID)),
                codec_wire: self.map.u8_at(off.saturating_add(SH_CODEC)),
                pts_ns: self
                    .map
                    .atomic_u64(off.saturating_add(SH_PTS_NS))
                    .load(Ordering::Relaxed),
                dts_ns: if flags & SLOT_FLAG_HAS_DTS != 0 {
                    Some(
                        self.map
                            .atomic_u64(off.saturating_add(SH_DTS_NS))
                            .load(Ordering::Relaxed) as i64,
                    )
                } else {
                    None
                },
                rtp_ts: self
                    .map
                    .atomic_u32(off.saturating_add(SH_RTP_TS))
                    .load(Ordering::Relaxed),
                keyframe: flags & SLOT_FLAG_KEYFRAME != 0,
                payload: Bytes::copy_from_slice(
                    self.map
                        .payload_bytes(off.saturating_add(SLOT_HEADER_SIZE as usize), len),
                ),
            };
            self.advance();
            return Some(frame);
        }
    }

    pub(crate) fn stats(&self) -> RingStats {
        self.map.stats()
    }

    fn advance(&mut self) {
        self.map
            .atomic_u64(RH_CONSUMER_SEQ)
            .store(self.next_seq, Ordering::Release);
        self.next_seq = seq_after(self.next_seq);
    }

    /// Count a frame the consumer rejected after reading it.
    pub(crate) fn note_invalid(&self) {
        self.map
            .atomic_u64(RH_CONSUMER_DROPPED)
            .fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

#[cfg(target_os = "linux")]
pub(crate) fn total_len(slots: u32, slot_size: u32) -> usize {
    ring_total_len(slots, slot_size).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn ring_roundtrip_and_full() {
        use super::*;
        use rtflow_media::Codec;
        let (map, _d, _s) = Mapping::create_named(2, 4096, "test-ring").unwrap();
        let fd = map.fd.try_clone().unwrap();
        let mut writer = RingWriter::new(map);
        let reader_map = Mapping::from_fd(fd, total_len(2, 4096)).unwrap();
        let mut reader = RingReader::new(reader_map);
        let f = |pts| PushFrame {
            track_id: 0,
            codec: Codec::H264,
            pts_ns: pts,
            dts_ns: None,
            rtp_ts: 0,
            keyframe: pts == 0,
            payload: b"hello",
        };
        assert_eq!(writer.push(&f(0)), PushOutcome::Accepted);
        assert_eq!(writer.push(&f(33)), PushOutcome::Accepted);
        assert_eq!(writer.push(&f(66)), PushOutcome::DroppedFull);
        let first = reader.poll_frame().unwrap();
        assert!(first.keyframe);
        assert_eq!(&first.payload[..], b"hello");
        assert_eq!(writer.push(&f(66)), PushOutcome::Accepted);
        let second = reader.poll_frame().unwrap();
        assert_eq!(second.pts_ns, 33);
        let third = reader.poll_frame().unwrap();
        assert_eq!(third.pts_ns, 66);
        assert!(reader.poll_frame().is_none());
        let stats = writer.stats();
        assert_eq!(stats.producer_seq, 3);
        assert_eq!(stats.consumer_seq, 3);
        assert_eq!(stats.dropped_frames, 1);
        assert!(stats.heartbeat_ns > 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn from_fd_rejects_length_mismatch() {
        use super::*;
        let (map, _d, _s) = Mapping::create_named(2, 4096, "test-ring").unwrap();
        let short = Mapping::from_fd(map.fd.try_clone().unwrap(), total_len(2, 4096) - 4096);
        assert!(matches!(short, Err(ShmError::InvalidArgument(_))));
        let tiny = Mapping::from_fd(map.fd.try_clone().unwrap(), 16);
        assert!(matches!(tiny, Err(ShmError::InvalidArgument(_))));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn too_large_and_corrupt_len_handling() {
        use super::*;
        use rtflow_media::Codec;
        let (map, _d, _s) = Mapping::create_named(4, 4096, "corrupt").unwrap();
        let fd = map.fd.try_clone().unwrap();
        let mut writer = RingWriter::new(map);
        let mut reader = RingReader::new(Mapping::from_fd(fd, total_len(4, 4096)).unwrap());
        let big = vec![0u8; 8192];
        let too_large = PushFrame {
            track_id: 0,
            codec: Codec::H264,
            pts_ns: 0,
            dts_ns: None,
            rtp_ts: 0,
            keyframe: true,
            payload: &big,
        };
        assert_eq!(writer.push(&too_large), PushOutcome::DroppedTooLarge);
        for (pts, payload) in [(0u64, &b"bad!"[..]), (33, &b"good"[..])] {
            let f = PushFrame {
                track_id: 0,
                codec: Codec::H264,
                pts_ns: pts,
                dts_ns: None,
                rtp_ts: 0,
                keyframe: pts == 0,
                payload,
            };
            assert_eq!(writer.push(&f), PushOutcome::Accepted);
        }
        // Corrupt the first slot's length after commit: reader must skip
        // it (counted) and resync on the next committed frame.
        let off = writer.map.slot_offset(0);
        writer
            .map
            .atomic_u32(off.saturating_add(SH_LEN))
            .store(999_999, Ordering::Relaxed);
        let frame = reader.poll_frame().expect("resync frame");
        assert_eq!(frame.pts_ns, 33);
        assert_eq!(&frame.payload[..], b"good");
        assert_eq!(reader.stats().consumer_dropped, 1);
        assert!(writer.stats().heartbeat_ns > 0, "heartbeat on attempts");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn partial_push_without_commit_overwritten_after_crash() {
        use super::*;
        use rtflow_media::Codec;
        let (map, _d, _s) = Mapping::create_named(4, 4096, "crash").unwrap();
        let fd_reader = map.fd.try_clone().unwrap();
        let fd_writer2 = map.fd.try_clone().unwrap();
        let crashed = RingWriter::new(map);
        let off = crashed.map.slot_offset(0);
        crashed.map.write_payload(
            off.saturating_add(SLOT_HEADER_SIZE as usize),
            b"partial-garbage",
        );
        crashed
            .map
            .atomic_u32(off.saturating_add(SH_LEN))
            .store(16, Ordering::Relaxed);
        drop(crashed); // died before the seq commit store
        let mut writer = RingWriter::new(Mapping::from_fd(fd_writer2, total_len(4, 4096)).unwrap());
        let f = PushFrame {
            track_id: 0,
            codec: Codec::H264,
            pts_ns: 7,
            dts_ns: None,
            rtp_ts: 0,
            keyframe: true,
            payload: b"real",
        };
        assert_eq!(writer.push(&f), PushOutcome::Accepted);
        let mut reader = RingReader::new(Mapping::from_fd(fd_reader, total_len(4, 4096)).unwrap());
        let frame = reader.poll_frame().expect("committed frame");
        assert_eq!(&frame.payload[..], b"real");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn concurrent_producer_consumer_no_loss() {
        use super::*;
        use rtflow_media::Codec;
        use std::time::{Duration, Instant};
        const N: u64 = 30_000;
        let (map, _d, _s) = Mapping::create_named(64, 8192, "stress").unwrap();
        let fd = map.fd.try_clone().unwrap();
        let mut writer = RingWriter::new(map);
        let mut reader = RingReader::new(Mapping::from_fd(fd, total_len(64, 8192)).unwrap());
        let producer = std::thread::spawn(move || {
            let payload = [0xabu8; 32];
            for i in 0..N {
                let f = PushFrame {
                    track_id: 0,
                    codec: Codec::H264,
                    pts_ns: i * 1000,
                    dts_ns: None,
                    rtp_ts: 0,
                    keyframe: i == 0,
                    payload: &payload,
                };
                loop {
                    match writer.push(&f) {
                        PushOutcome::Accepted => break,
                        PushOutcome::DroppedFull => std::thread::yield_now(),
                        other => panic!("unexpected push outcome {other:?}"),
                    }
                }
            }
            writer
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut received = 0u64;
        while received < N {
            match reader.poll_frame() {
                Some(frame) => {
                    assert_eq!(frame.pts_ns, received * 1000);
                    assert_eq!(&frame.payload[..], &[0xabu8; 32][..]);
                    received += 1;
                }
                None => {
                    assert!(Instant::now() < deadline, "stress deadline at {received}");
                    std::thread::yield_now();
                }
            }
        }
        let writer = producer.join().expect("producer thread");
        assert_eq!(reader.stats().consumer_seq, N);
        assert_eq!(writer.stats().producer_seq, N);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn corrupt_seq_header_resets_to_one_without_panic() {
        use super::*;
        use rtflow_media::Codec;
        let (map, _d, _s) = Mapping::create_named(4, 4096, "seqmax").unwrap();
        let fd = map.fd.try_clone().unwrap();
        map.atomic_u64(RH_PRODUCER_SEQ)
            .store(u64::MAX, Ordering::Relaxed);
        map.atomic_u64(RH_CONSUMER_SEQ)
            .store(u64::MAX, Ordering::Relaxed);
        let mut writer = RingWriter::new(map);
        let mut reader = RingReader::new(Mapping::from_fd(fd, total_len(4, 4096)).unwrap());
        let f = PushFrame::new(0, Codec::H264, 5, b"after-wrap");
        assert_eq!(writer.push(&f), PushOutcome::Accepted);
        let frame = reader.poll_frame().expect("frame after seq reset");
        assert_eq!(&frame.payload[..], b"after-wrap");
        assert_eq!(reader.stats().producer_seq, 1);
    }
}
