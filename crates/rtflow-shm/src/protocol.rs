//! Wire-level shared-memory ring protocol shared by the Rust implementation
//! and the C header (`include/rtflow_shm.h`). All multi-byte fields are
//! little-endian; offsets below are byte offsets from the mapping base and
//! are part of the stable ABI (versioned by [`RING_VERSION`]).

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

/// Slot flag: payload is a keyframe (access-unit type) frame.
pub const SLOT_FLAG_KEYFRAME: u8 = 0x01;
/// Slot flag: `dts_ns` is present.
pub const SLOT_FLAG_HAS_DTS: u8 = 0x02;

/// Encode a [`Codec`] as its stable wire id (1..=19, see rtflow_shm.h).
pub fn codec_to_wire(codec: Codec) -> u8 {
    match codec {
        Codec::H264 => 1,
        Codec::H265 => 2,
        Codec::Aac => 3,
        Codec::Pcma => 4,
        Codec::Pcmu => 5,
        Codec::Opus => 6,
        Codec::Vp8 => 7,
        Codec::Vp9 => 8,
        Codec::Mp3 => 9,
        Codec::G726_16 => 10,
        Codec::G726_24 => 11,
        Codec::G726_32 => 12,
        Codec::G726_40 => 13,
        Codec::G722 => 14,
        Codec::Av1 => 15,
        Codec::Jpeg => 16,
        Codec::H263 => 17,
        Codec::Mpeg4 => 18,
        _ => 0,
    }
}

/// Decode a wire codec id back to [`Codec`] (`None` for unknown ids).
pub fn wire_to_codec(wire: u8) -> Option<Codec> {
    Some(match wire {
        1 => Codec::H264,
        2 => Codec::H265,
        3 => Codec::Aac,
        4 => Codec::Pcma,
        5 => Codec::Pcmu,
        6 => Codec::Opus,
        7 => Codec::Vp8,
        8 => Codec::Vp9,
        9 => Codec::Mp3,
        10 => Codec::G726_16,
        11 => Codec::G726_24,
        12 => Codec::G726_32,
        13 => Codec::G726_40,
        14 => Codec::G722,
        15 => Codec::Av1,
        16 => Codec::Jpeg,
        17 => Codec::H263,
        18 => Codec::Mpeg4,
        _ => return None,
    })
}

/// Lowercase config name for a codec (`h264`, `g726-16`, ...).
pub fn codec_name(codec: Codec) -> Option<&'static str> {
    Some(match codec {
        Codec::H264 => "h264",
        Codec::H265 => "h265",
        Codec::Aac => "aac",
        Codec::Pcma => "pcma",
        Codec::Pcmu => "pcmu",
        Codec::Opus => "opus",
        Codec::Vp8 => "vp8",
        Codec::Vp9 => "vp9",
        Codec::Mp3 => "mp3",
        Codec::G726_16 => "g726-16",
        Codec::G726_24 => "g726-24",
        Codec::G726_32 => "g726-32",
        Codec::G726_40 => "g726-40",
        Codec::G722 => "g722",
        Codec::Av1 => "av1",
        Codec::Jpeg => "jpeg",
        Codec::H263 => "h263",
        Codec::Mpeg4 => "mpeg4",
        _ => return None,
    })
}

/// Parse a config codec name (case-insensitive; `mjpeg` aliases `jpeg`).
pub fn codec_from_name(name: &str) -> Option<Codec> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "h264" => Codec::H264,
        "h265" | "hevc" => Codec::H265,
        "aac" => Codec::Aac,
        "pcma" | "alaw" => Codec::Pcma,
        "pcmu" | "ulaw" => Codec::Pcmu,
        "opus" => Codec::Opus,
        "vp8" => Codec::Vp8,
        "vp9" => Codec::Vp9,
        "mp3" => Codec::Mp3,
        "g726-16" | "g726_16" => Codec::G726_16,
        "g726-24" | "g726_24" => Codec::G726_24,
        "g726-32" | "g726_32" => Codec::G726_32,
        "g726-40" | "g726_40" => Codec::G726_40,
        "g722" => Codec::G722,
        "av1" => Codec::Av1,
        "jpeg" | "mjpeg" => Codec::Jpeg,
        "h263" => Codec::H263,
        "mpeg4" | "mp4v" => Codec::Mpeg4,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_wire_roundtrip() {
        for codec in [Codec::H264, Codec::Av1, Codec::G726_40, Codec::Mpeg4] {
            assert_eq!(wire_to_codec(codec_to_wire(codec)), Some(codec));
            let name = codec_name(codec).unwrap();
            assert_eq!(codec_from_name(name), Some(codec));
        }
        assert_eq!(wire_to_codec(0), None);
        assert_eq!(wire_to_codec(200), None);
    }

    #[test]
    fn socket_stem_sanitizes() {
        assert_eq!(socket_stem("/live/cam1"), "live_cam1");
        assert_eq!(socket_stem("../etc/passwd"), "etc_passwd");
        assert_eq!(socket_stem(""), "mount");
    }
}
