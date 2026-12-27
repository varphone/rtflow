//! Shared-memory ring core: memfd creation, mmap, slot write/read with
//! release/acquire commit semantics. Platform implementation is Linux-only;
//! other targets get `Unsupported` stubs with the same public types.

use crate::protocol::*;
use crate::{PushOutcome, ShmError};
use bytes::Bytes;
use rtflow_media::Codec;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};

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

#[cfg(target_os = "linux")]
pub(crate) struct Mapping {
    ptr: *mut u8,
    len: usize,
    pub(crate) fd: OwnedFd,
}

#[cfg(target_os = "linux")]
impl Mapping {
    pub(crate) fn create(slots: u32, slot_size: u32) -> Result<(Self, OwnedFd, OwnedFd), ShmError> {
        if slots == 0 {
            return Err(ShmError::InvalidArgument("slot_count must be >= 1"));
        }
        if slot_size <= SLOT_HEADER_SIZE {
            return Err(ShmError::InvalidArgument(
                "slot_size too small for slot header",
            ));
        }
        let total = HEADER_SIZE as usize + slots as usize * slot_size as usize;
        let name = std::ffi::CString::new("rtflow-shm").expect("static name");
        let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        if unsafe { libc::ftruncate(fd.as_raw_fd(), total as libc::off_t) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let map = Self::map_fd(&fd, total)?;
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
        let data_ev = make_eventfd()?;
        let space_ev = make_eventfd()?;
        Ok((map, data_ev, space_ev))
    }

    pub(crate) fn from_fd(fd: OwnedFd, len: usize) -> Result<Self, ShmError> {
        Self::map_fd(&fd, len)
    }

    fn map_fd(fd: &OwnedFd, len: usize) -> Result<Self, ShmError> {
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
            fd: unsafe { BorrowedFd::borrow_raw(fd.as_raw_fd()) }
                .try_clone_to_owned()
                .map_err(ShmError::from)?,
        })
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
        HEADER_SIZE as usize + index as usize * self.read_u32(RH_SLOT_SIZE) as usize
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

#[cfg(target_os = "linux")]
impl RingWriter {
    pub(crate) fn new(map: Mapping) -> Self {
        let next_seq = map.atomic_u64(RH_PRODUCER_SEQ).load(Ordering::Acquire) + 1;
        Self { map, next_seq }
    }

    pub(crate) fn push(&mut self, frame: &PushFrame<'_>) -> PushOutcome {
        let slot_size = self.map.read_u32(RH_SLOT_SIZE) as usize;
        let capacity = slot_size.saturating_sub(SLOT_HEADER_SIZE as usize);
        if frame.payload.len() > capacity {
            self.map
                .atomic_u64(RH_DROPPED_FRAMES)
                .fetch_add(1, Ordering::Relaxed);
            return PushOutcome::DroppedTooLarge;
        }
        let slot_count = self.map.read_u32(RH_SLOT_COUNT) as u64;
        let consumer = self.map.atomic_u64(RH_CONSUMER_SEQ).load(Ordering::Acquire);
        if self.next_seq - consumer > slot_count {
            self.map
                .atomic_u64(RH_DROPPED_FRAMES)
                .fetch_add(1, Ordering::Relaxed);
            return PushOutcome::DroppedFull;
        }
        let seq = self.next_seq;
        let off = self.map.slot_offset(((seq - 1) % slot_count) as u32);
        // Payload and header fields first; the seq release-store below is
        // the commit point the consumer synchronizes on.
        self.map
            .write_payload(off + SLOT_HEADER_SIZE as usize, frame.payload);
        self.map
            .atomic_u64(off + SH_PTS_NS)
            .store(frame.pts_ns, Ordering::Relaxed);
        self.map
            .atomic_u64(off + SH_DTS_NS)
            .store(frame.dts_ns.unwrap_or(0) as u64, Ordering::Relaxed);
        self.map
            .atomic_u32(off + SH_RTP_TS)
            .store(frame.rtp_ts, Ordering::Relaxed);
        self.map
            .atomic_u32(off + SH_LEN)
            .store(frame.payload.len() as u32, Ordering::Relaxed);
        self.map.put_u8(off + SH_TRACK_ID, frame.track_id);
        self.map.put_u8(off + SH_CODEC, codec_to_wire(frame.codec));
        let mut flags = 0u8;
        if frame.keyframe {
            flags |= SLOT_FLAG_KEYFRAME;
        }
        if frame.dts_ns.is_some() {
            flags |= SLOT_FLAG_HAS_DTS;
        }
        self.map.put_u8(off + SH_FLAGS, flags);
        std::sync::atomic::fence(Ordering::Release);
        self.map
            .atomic_u64(off + SH_SEQ)
            .store(seq, Ordering::Release);
        self.map
            .atomic_u64(RH_PRODUCER_SEQ)
            .store(seq, Ordering::Release);
        self.map
            .atomic_u64(RH_HEARTBEAT_NS)
            .store(monotonic_ns(), Ordering::Relaxed);
        self.next_seq += 1;
        PushOutcome::Accepted
    }
}

#[cfg(target_os = "linux")]
impl RingReader {
    pub(crate) fn new(map: Mapping) -> Self {
        let next_seq = map.atomic_u64(RH_CONSUMER_SEQ).load(Ordering::Acquire) + 1;
        Self { map, next_seq }
    }

    /// Pop the next committed frame in sequence order, if any.
    pub(crate) fn poll_frame(&mut self) -> Option<SlotFrame> {
        let slot_count = self.map.read_u32(RH_SLOT_COUNT) as u64;
        if slot_count == 0 {
            return None;
        }
        let off = self
            .map
            .slot_offset(((self.next_seq - 1) % slot_count) as u32);
        if self.map.atomic_u64(off + SH_SEQ).load(Ordering::Acquire) != self.next_seq {
            return None;
        }
        let len = self.map.atomic_u32(off + SH_LEN).load(Ordering::Relaxed) as usize;
        let slot_size = self.map.read_u32(RH_SLOT_SIZE) as usize;
        if len > slot_size.saturating_sub(SLOT_HEADER_SIZE as usize) {
            // Corrupt length from a misbehaving producer: skip this seq so
            // the stream can resync on the next committed frame.
            self.note_invalid();
            self.advance();
            return self.poll_frame();
        }
        let flags = self.map.u8_at(off + SH_FLAGS);
        let frame = SlotFrame {
            track_id: self.map.u8_at(off + SH_TRACK_ID),
            codec_wire: self.map.u8_at(off + SH_CODEC),
            pts_ns: self.map.atomic_u64(off + SH_PTS_NS).load(Ordering::Relaxed),
            dts_ns: if flags & SLOT_FLAG_HAS_DTS != 0 {
                Some(self.map.atomic_u64(off + SH_DTS_NS).load(Ordering::Relaxed) as i64)
            } else {
                None
            },
            rtp_ts: self.map.atomic_u32(off + SH_RTP_TS).load(Ordering::Relaxed),
            keyframe: flags & SLOT_FLAG_KEYFRAME != 0,
            payload: Bytes::copy_from_slice(
                self.map.payload_bytes(off + SLOT_HEADER_SIZE as usize, len),
            ),
        };
        self.advance();
        Some(frame)
    }

    fn advance(&mut self) {
        self.map
            .atomic_u64(RH_CONSUMER_SEQ)
            .store(self.next_seq, Ordering::Release);
        self.next_seq += 1;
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
    (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64)
}

#[cfg(target_os = "linux")]
pub(crate) fn total_len(slots: u32, slot_size: u32) -> usize {
    HEADER_SIZE as usize + slots as usize * slot_size as usize
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn ring_roundtrip_and_full() {
        use super::*;
        use rtflow_media::Codec;
        let (map, _d, _s) = Mapping::create(2, 4096).unwrap();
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
    }
}
