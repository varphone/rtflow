//! Wire-level shared-memory ring protocol shared by the Rust implementation
//! and the C header (`include/rtflow_shm.h`). All multi-byte fields are
//! little-endian; offsets below are byte offsets from the mapping base and
//! are part of the stable ABI (versioned by [`RING_VERSION`]).
//!
//! Semantics both sides must honor:
//!
//! - **Commit order**: the producer writes payload and slot-header fields
//!   first, then release-stores the slot `seq`. The consumer acquire-loads
//!   `seq` and only then reads the rest of the slot. A producer crashing
//!   mid-write leaves the old `seq` in place, so the partial slot is
//!   invisible and is overwritten after reconnect.
//! - **Sequence scope**: `seq` starts at 1 and increases by 1 per accepted
//!   frame for the lifetime of one ring mapping. Dropped frames (full /
//!   oversized) never consume a sequence number, so committed seqs are
//!   gapless. Reconnecting to the same server ring continues the sequence
//!   (it is read back from the ring header); recreating the ring (server
//!   restart) restarts it at 1, which producers already handle because
//!   they derive their next seq from the header at connect time.
//! - **Full ring**: at most `slot_count` unconsumed frames exist at any
//!   time; a push beyond that drops the new frame, it never overwrites an
//!   unconsumed slot.
//! - **Heartbeat**: `heartbeat_ns` is refreshed on every push *attempt*
//!   (accepted or dropped), so its age measures producer-loop liveness,
//!   not delivery.
//! - **Reserved bytes** (slot header byte 35 and u32s at 36..48, ring
//!   header flags/reserved area) are written as zero by producers and
//!   ignored by consumers.
//! - **Geometry trust**: the ring header lives in producer-writable
//!   memory. Implementations must parse and cache geometry
//!   (slot_count/slot_size/header_size) once at mapping time after
//!   validation, never re-derive slot offsets from the shared header.

use rtflow_media::Codec;

/// RingHeader.magic: ASCII `RTFS` as a little-endian u32.
pub const RING_MAGIC: u32 = 0x5346_5452;
/// Ring format version written into RingHeader.version.
pub const RING_VERSION: u32 = 1;
/// Handshake request/response magic: ASCII `RTSH` little-endian.
pub const HANDSHAKE_MAGIC: u32 = 0x4853_5452;
/// Total ring header size (one page keeps slots page-clear).
pub const HEADER_SIZE: u32 = 4096;
/// Per-slot header size; payload follows immediately after it.
pub const SLOT_HEADER_SIZE: u32 = 48;
/// Handshake reply status: OK, fds follow in the same message.
pub const STATUS_OK: i32 = 0;
/// Handshake reply status: a producer session is already active.
pub const STATUS_BUSY: i32 = -1;
/// Handshake reply status: mount path not served by this listener.
pub const STATUS_NO_MOUNT: i32 = -2;
/// Handshake reply status: protocol version mismatch.
pub const STATUS_BAD_VERSION: i32 = -3;

// RingHeader field offsets.
/// RingHeader.magic offset.
pub const RH_MAGIC: usize = 0;
/// RingHeader.version offset.
pub const RH_VERSION: usize = 4;
/// RingHeader.slot_count offset.
pub const RH_SLOT_COUNT: usize = 8;
/// RingHeader.slot_size offset.
pub const RH_SLOT_SIZE: usize = 12;
/// RingHeader.header_size offset.
pub const RH_HEADER_SIZE: usize = 16;
/// RingHeader.flags offset.
pub const RH_FLAGS: usize = 20;
/// RingHeader.producer_seq offset (atomic).
pub const RH_PRODUCER_SEQ: usize = 24;
/// RingHeader.consumer_seq offset (atomic).
pub const RH_CONSUMER_SEQ: usize = 32;
/// RingHeader.dropped_frames offset (atomic).
pub const RH_DROPPED_FRAMES: usize = 40;
/// RingHeader.consumer_dropped offset (atomic).
pub const RH_CONSUMER_DROPPED: usize = 48;
/// RingHeader.heartbeat_ns offset (atomic).
pub const RH_HEARTBEAT_NS: usize = 56;

// SlotHeader field offsets (relative to the slot start).
/// SlotHeader.seq offset (atomic commit marker).
pub const SH_SEQ: usize = 0;
/// SlotHeader.pts_ns offset.
pub const SH_PTS_NS: usize = 8;
/// SlotHeader.dts_ns offset.
pub const SH_DTS_NS: usize = 16;
/// SlotHeader.rtp_ts offset.
pub const SH_RTP_TS: usize = 24;
/// SlotHeader.len offset.
pub const SH_LEN: usize = 28;
/// SlotHeader.track_id offset.
pub const SH_TRACK_ID: usize = 32;
/// SlotHeader.codec offset.
pub const SH_CODEC: usize = 33;
/// SlotHeader.flags offset.
pub const SH_FLAGS: usize = 34;
/// SlotHeader.reserved8 offset (must be written as zero).
pub const SH_RESERVED8: usize = 35;
/// `SlotHeader.reserved32[0]` offset (three u32s, must be written as zero).
pub const SH_RESERVED32: usize = 36;

/// Handshake request flag (offset 12): a track-description blob follows
/// the mount path bytes (see [`TRACK_DESC_SIZE`]).
pub const HANDSHAKE_FLAG_DESCRIBE: u32 = 0x01;
/// Handshake reply status: described tracks do not match the configured
/// (static) mount description.
pub const STATUS_MISMATCH: i32 = -4;
/// Bytes per track descriptor in a describe blob (24, see rtflow_shm.h).
pub const TRACK_DESC_SIZE: usize = 24;
/// Maximum tracks in one describe blob.
pub const MAX_TRACKS: usize = 8;
/// Maximum ring slots in one mapping.
pub const MAX_SLOTS: u32 = 1024;
/// Minimum slot size in bytes (slot header plus room to stay 8-aligned).
pub const MIN_SLOT_SIZE: u32 = 64;
/// Maximum total ring mapping size per mount (256 MiB).
pub const MAX_MAPPING_BYTES: u64 = 256 * 1024 * 1024;
/// Internal handshake status: reply malformed (bad magic / short / bad geometry).
pub const STATUS_BAD_REPLY: i32 = -100;
/// Internal handshake status: ring header magic/version mismatch.
pub const STATUS_BAD_RING: i32 = -101;
/// Internal handshake status: handshake request malformed.
pub const STATUS_BAD_REQUEST: i32 = -102;

/// Total mapping length for a ring geometry, `None` on arithmetic overflow.
pub fn ring_total_len(slots: u32, slot_size: u32) -> Option<usize> {
    (slots as usize)
        .checked_mul(slot_size as usize)
        .and_then(|payload| payload.checked_add(HEADER_SIZE as usize))
}

/// Validate ring geometry shared by the mapping creator, both consumers of
/// the header and the server config. `Err` carries a static explanation.
///
/// Slot size must be a multiple of 8 so every 8-byte atomic field inside a
/// slot stays naturally aligned regardless of slot index.
pub fn validate_ring_geometry(
    slots: u32,
    slot_size: u32,
    header_size: u32,
) -> Result<(), &'static str> {
    if header_size != HEADER_SIZE {
        return Err("header_size must be 4096");
    }
    if slots == 0 || slots > MAX_SLOTS {
        return Err("slot_count must be in 1..=1024");
    }
    if slot_size < MIN_SLOT_SIZE {
        return Err("slot_size below minimum (64)");
    }
    if !slot_size.is_multiple_of(8) {
        return Err("slot_size must be a multiple of 8");
    }
    match ring_total_len(slots, slot_size) {
        Some(total) if (total as u64) <= MAX_MAPPING_BYTES => Ok(()),
        Some(_) => Err("ring mapping exceeds 256MiB"),
        None => Err("ring mapping size overflow"),
    }
}

/// One track descriptor from a describe blob (decoded, native types).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrackDesc {
    /// Track id assigned by the producer (usually sequential from 0).
    pub track_id: u8,
    /// Media codec.
    pub codec: rtflow_media::Codec,
    /// RTP clock rate in Hz.
    pub clock_rate: u32,
    /// Video width in pixels (None = producer did not specify).
    pub width: Option<u32>,
    /// Video height in pixels (None = producer did not specify).
    pub height: Option<u32>,
    /// Frame rate as (num, den) when specified and non-zero.
    pub frame_rate: Option<(u32, u32)>,
    /// Audio channels (None = unspecified).
    pub channels: Option<u8>,
}

impl TrackDesc {
    /// Create a descriptor with only id/codec/clock specified.
    pub fn new(track_id: u8, codec: Codec, clock_rate: u32) -> Self {
        Self {
            track_id,
            codec,
            clock_rate,
            width: None,
            height: None,
            frame_rate: None,
            channels: None,
        }
    }

    /// Set video dimensions (0 on either axis clears both to unspecified).
    pub fn with_dimensions(mut self, width: u32, height: u32) -> Self {
        if width != 0 && height != 0 {
            self.width = Some(width);
            self.height = Some(height);
        }
        self
    }

    /// Set frame rate ratio (a zero component clears it to unspecified).
    pub fn with_frame_rate(mut self, num: u32, den: u32) -> Self {
        self.frame_rate = if num != 0 && den != 0 {
            Some((num, den))
        } else {
            None
        };
        self
    }

    /// Set audio channel count (0 = unspecified).
    pub fn with_channels(mut self, channels: u8) -> Self {
        self.channels = (channels != 0).then_some(channels);
        self
    }
}

/// Media kind for a codec (video set mirrors rtflow-media AccessUnit::kind).
pub fn kind_of_codec(codec: rtflow_media::Codec) -> rtflow_media::MediaKind {
    match codec {
        rtflow_media::Codec::H264
        | rtflow_media::Codec::H265
        | rtflow_media::Codec::VP8
        | rtflow_media::Codec::VP9
        | rtflow_media::Codec::AV1
        | rtflow_media::Codec::JPEG
        | rtflow_media::Codec::H263
        | rtflow_media::Codec::MPEG4 => rtflow_media::MediaKind::Video,
        _ => rtflow_media::MediaKind::Audio,
    }
}

/// Slot flag: payload is a keyframe (access-unit type) frame.
pub const SLOT_FLAG_KEYFRAME: u8 = 0x01;
/// Slot flag: `dts_ns` is present.
pub const SLOT_FLAG_HAS_DTS: u8 = 0x02;

/// Encode a [`Codec`] as its stable wire id (1..=19, see rtflow_shm.h).
pub fn codec_to_wire(codec: Codec) -> u8 {
    match codec {
        Codec::H264 => 1,
        Codec::H265 => 2,
        Codec::AAC => 3,
        Codec::PCMA => 4,
        Codec::PCMU => 5,
        Codec::OPUS => 6,
        Codec::VP8 => 7,
        Codec::VP9 => 8,
        Codec::MP3 => 9,
        Codec::G726_16 => 10,
        Codec::G726_24 => 11,
        Codec::G726_32 => 12,
        Codec::G726_40 => 13,
        Codec::G722 => 14,
        Codec::AV1 => 15,
        Codec::JPEG => 16,
        Codec::H263 => 17,
        Codec::MPEG4 => 18,
        Codec::AC3 => 19,
        Codec::EAC3 => 20,
        Codec::TEXT => 21,
        _ => 0,
    }
}

/// Decode a wire codec id back to [`Codec`] (`None` for unknown ids).
pub fn wire_to_codec(wire: u8) -> Option<Codec> {
    Some(match wire {
        1 => Codec::H264,
        2 => Codec::H265,
        3 => Codec::AAC,
        4 => Codec::PCMA,
        5 => Codec::PCMU,
        6 => Codec::OPUS,
        7 => Codec::VP8,
        8 => Codec::VP9,
        9 => Codec::MP3,
        10 => Codec::G726_16,
        11 => Codec::G726_24,
        12 => Codec::G726_32,
        13 => Codec::G726_40,
        14 => Codec::G722,
        15 => Codec::AV1,
        16 => Codec::JPEG,
        17 => Codec::H263,
        18 => Codec::MPEG4,
        19 => Codec::AC3,
        20 => Codec::EAC3,
        21 => Codec::TEXT,
        _ => return None,
    })
}

/// Lowercase config name for a codec (`h264`, `g726-16`, ...).
pub fn codec_name(codec: Codec) -> Option<&'static str> {
    Some(match codec {
        Codec::H264 => "h264",
        Codec::H265 => "h265",
        Codec::AAC => "aac",
        Codec::PCMA => "pcma",
        Codec::PCMU => "pcmu",
        Codec::OPUS => "opus",
        Codec::VP8 => "vp8",
        Codec::VP9 => "vp9",
        Codec::MP3 => "mp3",
        Codec::G726_16 => "g726-16",
        Codec::G726_24 => "g726-24",
        Codec::G726_32 => "g726-32",
        Codec::G726_40 => "g726-40",
        Codec::G722 => "g722",
        Codec::AV1 => "av1",
        Codec::JPEG => "jpeg",
        Codec::H263 => "h263",
        Codec::MPEG4 => "mpeg4",
        Codec::AC3 => "ac3",
        Codec::EAC3 => "eac3",
        Codec::TEXT => "text",
        _ => return None,
    })
}

/// Parse a config codec name (case-insensitive; `mjpeg` aliases `jpeg`).
pub fn codec_from_name(name: &str) -> Option<Codec> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "h264" => Codec::H264,
        "h265" | "hevc" => Codec::H265,
        "aac" => Codec::AAC,
        "pcma" | "alaw" => Codec::PCMA,
        "pcmu" | "ulaw" => Codec::PCMU,
        "opus" => Codec::OPUS,
        "vp8" => Codec::VP8,
        "vp9" => Codec::VP9,
        "mp3" => Codec::MP3,
        "g726-16" | "g726_16" => Codec::G726_16,
        "g726-24" | "g726_24" => Codec::G726_24,
        "g726-32" | "g726_32" => Codec::G726_32,
        "g726-40" | "g726_40" => Codec::G726_40,
        "g722" => Codec::G722,
        "av1" => Codec::AV1,
        "jpeg" | "mjpeg" => Codec::JPEG,
        "h263" => Codec::H263,
        "mpeg4" | "mp4v" => Codec::MPEG4,
        "ac3" => Codec::AC3,
        "eac3" => Codec::EAC3,
        "text" => Codec::TEXT,
        _ => return None,
    })
}

/// Sanitize a mount path into a socket filename component.
///
/// `/live/cam1` becomes `live_cam1`; anything outside `[A-Za-z0-9_-]`
/// maps to `_`, and empty results fall back to `mount`.
pub fn socket_stem(mount_path: &str) -> String {
    let cleaned: String = mount_path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "mount".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Socket file path for a mount inside the shm socket directory.
pub fn socket_path_for(socket_dir: &std::path::Path, mount_path: &str) -> std::path::PathBuf {
    socket_dir.join(format!("{}.sock", socket_stem(mount_path)))
}

/// Encode track descriptors into a describe blob: u16 count, u16 reserved,
/// then TRACK_DESC_SIZE bytes per track.
pub fn encode_describe_blob(tracks: &[TrackDesc]) -> Vec<u8> {
    let capacity = 4usize.saturating_add(tracks.len().saturating_mul(TRACK_DESC_SIZE));
    let mut out = Vec::with_capacity(capacity);
    let count: u16 = u16::try_from(tracks.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    for t in tracks {
        out.extend_from_slice(&[
            t.track_id,
            codec_to_wire(t.codec),
            t.channels.unwrap_or(0),
            0,
        ]);
        out.extend_from_slice(&t.clock_rate.to_le_bytes());
        out.extend_from_slice(&t.width.unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&t.height.unwrap_or(0).to_le_bytes());
        let (n, dn) = t.frame_rate.unwrap_or((0, 0));
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&dn.to_le_bytes());
    }
    out
}

/// Decode a describe blob; `None` on truncation, unknown codec or zero clock.
pub fn decode_describe_blob(blob: &[u8]) -> Option<Vec<TrackDesc>> {
    if blob.len() < 4 {
        return None;
    }
    let count = u16::from_le_bytes([
        blob.first().copied().unwrap_or(0),
        blob.get(1).copied().unwrap_or(0),
    ]) as usize;
    if count == 0 || count > MAX_TRACKS {
        return None;
    }
    if blob.len() < 4usize.saturating_add(count.saturating_mul(TRACK_DESC_SIZE)) {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let start = 4usize.saturating_add(i.saturating_mul(TRACK_DESC_SIZE));
        let d = blob.get(start..start.saturating_add(TRACK_DESC_SIZE))?;
        let byte = |index: usize| d.get(index).copied().unwrap_or(0);
        let track_id = byte(0);
        if out.iter().any(|t: &TrackDesc| t.track_id == track_id) {
            return None;
        }
        let codec = wire_to_codec(byte(1))?;
        let clock_rate = u32::from_le_bytes([byte(4), byte(5), byte(6), byte(7)]);
        if clock_rate == 0 {
            return None;
        }
        let width = u32::from_le_bytes([byte(8), byte(9), byte(10), byte(11)]);
        let height = u32::from_le_bytes([byte(12), byte(13), byte(14), byte(15)]);
        let fps_n = u32::from_le_bytes([byte(16), byte(17), byte(18), byte(19)]);
        let fps_d = u32::from_le_bytes([byte(20), byte(21), byte(22), byte(23)]);
        out.push(TrackDesc {
            track_id,
            codec,
            clock_rate,
            width: (width != 0).then_some(width),
            height: (height != 0).then_some(height),
            frame_rate: if fps_n != 0 && fps_d != 0 {
                Some((fps_n, fps_d))
            } else {
                None
            },
            channels: (byte(2) != 0).then_some(byte(2)),
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_wire_roundtrip() {
        for codec in [Codec::H264, Codec::AV1, Codec::G726_40, Codec::MPEG4] {
            assert_eq!(wire_to_codec(codec_to_wire(codec)), Some(codec));
            let name = codec_name(codec).unwrap();
            assert_eq!(codec_from_name(name), Some(codec));
        }
        assert_eq!(wire_to_codec(0), None);
        assert_eq!(wire_to_codec(200), None);
    }

    #[test]
    fn ring_geometry_validation() {
        assert!(validate_ring_geometry(32, 512 * 1024, HEADER_SIZE).is_ok());
        assert!(validate_ring_geometry(0, 4096, HEADER_SIZE).is_err());
        assert!(validate_ring_geometry(MAX_SLOTS + 1, 4096, HEADER_SIZE).is_err());
        assert!(validate_ring_geometry(2, 1002, HEADER_SIZE).is_err()); // not multiple of 8
        assert!(validate_ring_geometry(2, 32, HEADER_SIZE).is_err()); // below minimum
        assert!(validate_ring_geometry(2, 4096, 2048).is_err()); // header size
        assert!(validate_ring_geometry(1024, 512 * 1024, HEADER_SIZE).is_err()); // >256MiB
        assert_eq!(ring_total_len(2, 4096), Some(HEADER_SIZE as usize + 8192));
    }

    #[test]
    fn track_desc_new_roundtrips_and_duplicates_rejected() {
        let t = TrackDesc::new(1, Codec::AAC, 48000).with_channels(2);
        let blob = encode_describe_blob(&[t]);
        assert_eq!(decode_describe_blob(&blob), Some(vec![t]));
        let dup = encode_describe_blob(&[t, t]);
        assert_eq!(decode_describe_blob(&dup), None);
    }

    #[test]
    fn encode_blob_huge_count_saturates_without_panic() {
        let many = vec![TrackDesc::new(0, Codec::H264, 90000); 70_000];
        let blob = encode_describe_blob(&many);
        assert_eq!(u16::from_le_bytes([blob[0], blob[1]]), u16::MAX);
        assert_eq!(decode_describe_blob(&blob), None); // > MAX_TRACKS
    }

    #[test]
    fn socket_stem_sanitizes() {
        assert_eq!(socket_stem("/live/cam1"), "live_cam1");
        assert_eq!(socket_stem("../etc/passwd"), "etc_passwd");
        assert_eq!(socket_stem(""), "mount");
    }
}
