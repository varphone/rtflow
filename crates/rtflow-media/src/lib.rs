//! Media types and hardware-encoder integration helpers.
//!
//! [`AccessUnit`] carries encoded frames (Annex-B for video, raw AAC/PCM
//! for audio) into the data plane; the `*_video`/`*_audio` constructors
//! below remove the SDP/clock boilerplate when wiring a hardware encoder
//! (HiSilicon HiMPP VENC, V4L2, ...) into the framework.

#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
pub mod bitstream;
pub mod caption;
pub mod caption708;
pub mod clock;
pub mod connection;
pub mod crypto;
pub mod demux;
pub mod flv;
pub mod mux;
pub mod scte35;
pub mod teletext;
pub mod vod;

pub use connection::SdpConnection;
pub use crypto::SdpCrypto;
pub use demux::{DemuxedSample, Demuxer};
pub use mux::Muxer;

/// MPEG-TS packet size in bytes.
pub const TS_PACKET_SIZE: usize = 188;

use bytes::Bytes;
use std::{sync::Arc, time::Duration};
pub type TrackId = u8;
pub type RtpTimestamp = u32;
/// Codec identity as a universal FourCC: the wrapped u32 is the
/// canonical BMFF/Matroska/RTMP-Enhanced sample-entry FourCC in
/// big-endian order (for example avc1, hvc1, mp4a, av01). Any
/// FourCC value is a valid Codec, so unknown codes round-trip
/// through demuxers instead of being dropped; use is_known to
/// test membership in the built-in set. Codes without an industry
/// standard (G.72x rates, Text, Scte35) are project-private tags.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct Codec(pub u32);

impl Codec {
    pub const H264: Self = Self(u32::from_be_bytes(*b"avc1"));
    pub const H265: Self = Self(u32::from_be_bytes(*b"hvc1"));
    pub const Aac: Self = Self(u32::from_be_bytes(*b"mp4a"));
    pub const Pcma: Self = Self(u32::from_be_bytes(*b"alaw"));
    pub const Pcmu: Self = Self(u32::from_be_bytes(*b"ulaw"));
    pub const Opus: Self = Self(u32::from_be_bytes(*b"Opus"));
    pub const Vp8: Self = Self(u32::from_be_bytes(*b"vp08"));
    pub const Vp9: Self = Self(u32::from_be_bytes(*b"vp09"));
    /// MPEG-1/2 Audio (MP3), RFC 2250/5219.
    pub const Mp3: Self = Self(u32::from_be_bytes(*b".mp3"));
    /// AC-3 audio, RFC 4184.
    pub const Ac3: Self = Self(u32::from_be_bytes(*b"ac-3"));
    /// Enhanced AC-3 audio, RFC 4598.
    pub const Eac3: Self = Self(u32::from_be_bytes(*b"ec-3"));
    /// G.726 at 16 kbit/s (RFC 3551). Private tag: no standard
    /// BMFF FourCC exists for G.726 rates.
    pub const G726_16: Self = Self(u32::from_be_bytes(*b"g716"));
    /// G.726 at 24 kbit/s.
    pub const G726_24: Self = Self(u32::from_be_bytes(*b"g724"));
    /// G.726 at 32 kbit/s.
    pub const G726_32: Self = Self(u32::from_be_bytes(*b"g732"));
    /// G.726 at 40 kbit/s.
    pub const G726_40: Self = Self(u32::from_be_bytes(*b"g740"));
    /// G.722 wideband audio (RFC 3551; RTP clock 8000 Hz).
    pub const G722: Self = Self(u32::from_be_bytes(*b"g722"));
    /// AV1 video (draft-ietf-payload-av1).
    pub const Av1: Self = Self(u32::from_be_bytes(*b"av01"));
    /// Motion JPEG (RFC 2435).
    pub const Jpeg: Self = Self(u32::from_be_bytes(*b"jpeg"));
    /// H.263 (RFC 4629, H263-1998).
    pub const H263: Self = Self(u32::from_be_bytes(*b"h263"));
    /// MPEG-4 Part 2 Visual (RFC 3016, MP4V-ES).
    pub const Mpeg4: Self = Self(u32::from_be_bytes(*b"mp4v"));
    /// SCTE-35 splice information (stream_type 0x86 sections).
    /// Private tag.
    pub const Scte35: Self = Self(u32::from_be_bytes(*b"scte"));
    /// Timed-text subtitle samples (plain cue text). Private tag;
    /// deliberately distinct from the tx3g sample-entry format.
    pub const Text: Self = Self(u32::from_be_bytes(*b"text"));

    /// Every codec with a built-in constant.
    pub const KNOWN: [Self; 22] = [
        Self::H264,
        Self::H265,
        Self::Aac,
        Self::Pcma,
        Self::Pcmu,
        Self::Opus,
        Self::Vp8,
        Self::Vp9,
        Self::Mp3,
        Self::Ac3,
        Self::Eac3,
        Self::G726_16,
        Self::G726_24,
        Self::G726_32,
        Self::G726_40,
        Self::G722,
        Self::Av1,
        Self::Jpeg,
        Self::H263,
        Self::Mpeg4,
        Self::Scte35,
        Self::Text,
    ];

    /// Canonical FourCC bytes of this codec (big-endian order as
    /// written into BMFF sample entries / Enhanced-RTMP tags).
    pub const fn fourcc(self) -> [u8; 4] {
        self.0.to_be_bytes()
    }

    /// Wrap any FourCC as a Codec. Unknown codes are preserved
    /// as-is; container aliases (avc2/avc3/avc4, hev1) stay
    /// distinct values and demuxers map them onto the canonical
    /// codec themselves.
    pub const fn from_fourcc(fourcc: [u8; 4]) -> Self {
        Self(u32::from_be_bytes(fourcc))
    }

    /// Whether this codec is one of the built-in constants.
    pub fn is_known(self) -> bool {
        Self::KNOWN.contains(&self)
    }

    /// Conventional short name (used by probe/admin surfaces).
    /// Unknown codes fall back to their FourCC text.
    pub fn name(self) -> String {
        match self {
            Self::H264 => "h264".to_string(),
            Self::H265 => "h265".to_string(),
            Self::Aac => "aac".to_string(),
            Self::Pcma => "pcma".to_string(),
            Self::Pcmu => "pcmu".to_string(),
            Self::Opus => "opus".to_string(),
            Self::Vp8 => "vp8".to_string(),
            Self::Vp9 => "vp9".to_string(),
            Self::Mp3 => "mp3".to_string(),
            Self::Ac3 => "ac-3".to_string(),
            Self::Eac3 => "e-ac-3".to_string(),
            Self::G726_16 => "g726-16".to_string(),
            Self::G726_24 => "g726-24".to_string(),
            Self::G726_32 => "g726-32".to_string(),
            Self::G726_40 => "g726-40".to_string(),
            Self::G722 => "g722".to_string(),
            Self::Av1 => "av1".to_string(),
            Self::Jpeg => "jpeg".to_string(),
            Self::H263 => "h263".to_string(),
            Self::Mpeg4 => "mpeg4".to_string(),
            Self::Scte35 => "scte35".to_string(),
            Self::Text => "text".to_string(),
            _ => String::from_utf8_lossy(&self.fourcc()).into_owned(),
        }
    }
}

impl std::fmt::Debug for Codec {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let bytes = self.fourcc();
        let text = String::from_utf8_lossy(&bytes);
        write!(formatter, "Codec({text})")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum MediaKind {
    Video,
    Audio,
    Subtitle,
    /// Timed metadata (e.g. SCTE-35 splice events).
    Metadata,
}

/// SDP media direction (`a=sendonly`/`a=recvonly`/`a=sendrecv`/`a=inactive`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SdpDirection {
    SendOnly,
    RecvOnly,
    SendRecv,
    Inactive,
}

impl SdpDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SendOnly => "sendonly",
            Self::RecvOnly => "recvonly",
            Self::SendRecv => "sendrecv",
            Self::Inactive => "inactive",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "sendonly" => Some(Self::SendOnly),
            "recvonly" => Some(Self::RecvOnly),
            "sendrecv" => Some(Self::SendRecv),
            "inactive" => Some(Self::Inactive),
            _ => None,
        }
    }
}

/// SDP `a=rtcp:<port> [address]` override.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RtcpAddress {
    pub port: u16,
    pub address: Option<std::net::IpAddr>,
}
#[derive(Clone, Debug)]
pub struct AccessUnit {
    pub track_id: TrackId,
    pub codec: Codec,
    pub pts: Duration,
    pub dts: Option<Duration>,
    pub rtp_timestamp: RtpTimestamp,
    pub is_keyframe: bool,
    pub data: Bytes,
    /// 帧内 NAL 边界（每个 NAL 的起始偏移，末尾带 len 哨兵）。
    /// 硬件编码器（HiSilicon VENC）直接给出时填 `Some`，下游 RTP 打包按偏移切分，
    /// 不必扫描 Annex-B 起始码。一帧内所有 NAL 共享同一 pts/rtp_timestamp。
    pub nal_offsets: Option<std::sync::Arc<[u32]>>,
}

impl AccessUnit {
    /// Determine the media kind from the codec.
    pub fn kind(&self) -> MediaKind {
        match self.codec {
            Codec::H264
            | Codec::H265
            | Codec::Vp8
            | Codec::Vp9
            | Codec::Av1
            | Codec::Jpeg
            | Codec::H263
            | Codec::Mpeg4 => MediaKind::Video,
            Codec::Aac
            | Codec::Pcma
            | Codec::Pcmu
            | Codec::Opus
            | Codec::Mp3
            | Codec::G726_16
            | Codec::G726_24
            | Codec::G726_32
            | Codec::G726_40
            | Codec::Ac3
            | Codec::Eac3
            | Codec::G722 => MediaKind::Audio,
            Codec::Text => MediaKind::Subtitle,
            Codec::Scte35 => MediaKind::Metadata,
            _ => MediaKind::Audio,
        }
    }

    /// Construct a video access unit. `data` is an Annex-B H.264/H.265
    /// access unit (start codes included, as produced by HiMPP VENC).
    pub fn video(
        track_id: TrackId,
        codec: Codec,
        pts: Duration,
        rtp_timestamp: RtpTimestamp,
        is_keyframe: bool,
        data: Bytes,
    ) -> Self {
        Self {
            track_id,
            codec,
            pts,
            dts: None,
            rtp_timestamp,
            is_keyframe,
            data,
            nal_offsets: None,
        }
    }

    /// 构造一帧“带 NAL 边界”的视频访问单元（硬件编码器多 packet 输出）。
    ///
    /// `data` 是整帧连续缓冲（可来自 DMA/MMZ），`nal_offsets` 是帧内每个 NAL 的
    /// 起始偏移加末尾哨兵。下游 RTP 打包按偏移切片，**不再扫描 Annex-B 起始码**。
    /// 一帧内所有 NAL（SPS/PPS/SEI/slice）共享同一个 `pts` / `rtp_timestamp`。
    pub fn video_with_nal_offsets(
        track_id: TrackId,
        codec: Codec,
        pts: Duration,
        rtp_timestamp: RtpTimestamp,
        is_keyframe: bool,
        data: Bytes,
        nal_offsets: std::sync::Arc<[u32]>,
    ) -> Self {
        Self {
            track_id,
            codec,
            pts,
            dts: None,
            rtp_timestamp,
            is_keyframe,
            data,
            nal_offsets: Some(nal_offsets),
        }
    }

    /// Construct an audio access unit (raw AAC frame or 8 kHz G.711
    /// sample block; the caller supplies the RTP timestamp).
    pub fn audio(
        track_id: TrackId,
        codec: Codec,
        pts: Duration,
        rtp_timestamp: RtpTimestamp,
        data: Bytes,
    ) -> Self {
        Self {
            track_id,
            codec,
            pts,
            dts: None,
            rtp_timestamp,
            is_keyframe: true,
            data,
            nal_offsets: None,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackDescription {
    pub id: TrackId,
    pub kind: MediaKind,
    pub codec: Codec,
    pub clock_rate: u32,
    pub channels: Option<u8>,
    pub payload_type: u8,
    pub fmtp: Option<Arc<str>>,
    pub control: Arc<str>,
    /// Video width in pixels (if known).
    pub width: Option<u32>,
    /// Video height in pixels (if known).
    pub height: Option<u32>,
    /// Video frame rate as (numerator, denominator) (if known).
    pub frame_rate: Option<(u32, u32)>,
    /// SDP media direction; `None` means unspecified.
    pub direction: Option<SdpDirection>,
    /// SDP `a=ptime` packetization interval in milliseconds.
    pub ptime: Option<u32>,
    /// SDP `a=rtcp` RTCP port/address override.
    pub rtcp: Option<RtcpAddress>,
    /// SDP `b=AS` bandwidth in kbit/s.
    pub bandwidth_as: Option<u32>,
    /// RFC 4588 RTX mapping when the SDP advertised a retransmission stream.
    pub rtx: Option<RtxConfig>,
    /// Simulcast group identifier shared by the layers of one source
    /// media section (e.g. WHIP simulcast ingest); `None` for an
    /// ordinary track. Layers of a group share kind and codec and
    /// differ in resolution/bitrate; grouping is by equality of this id.
    pub simulcast_id: Option<Arc<str>>,
    /// SRTP crypto parameters from SDP `a=crypto:` attribute.
    pub crypto: Option<crate::crypto::SdpCrypto>,
    /// Decoder configuration record bytes, normalized once at the source
    /// boundary (SDP/FLV/file demux): ISO avcC/hvcC payload for H.264/H.265,
    /// AudioSpecificConfig for AAC. Empty when unknown; consumers must fall
    /// back to learning parameter sets from the first keyframe.
    pub extradata: Bytes,
}
impl TrackDescription {
    /// H.264 video track from encoder parameter sets.
    ///
    /// `sps`/`pps` are the NAL bodies *without* start codes (extract them
    /// with [`bitstream::h264_parameter_sets`] from an Annex-B IDR).
    /// `sps`/`pps` may be empty for raw single-NAL setups, in which case
    /// the fmtp is a plain `packetization-mode=1` (the mount auto-injects
    /// `sprop-parameter-sets` once a keyframe with parameter sets arrives).
    pub fn h264_video(
        id: TrackId,
        sps: &[u8],
        pps: &[u8],
        width: u32,
        height: u32,
        frame_rate: u32,
    ) -> Self {
        // Empty parameter sets → no fmtp yet: the mount auto-injects
        // sprop-parameter-sets from the first keyframe that carries them
        // (hardware encoders with separated SPS/PPS), which DESCRIBE then
        // merges in. A stream without any parameter sets still works when
        // every IDR carries them inline (single-NAL packaging is valid
        // under the default packetization-mode=0).
        let fmtp = if sps.is_empty() || pps.is_empty() {
            None
        } else {
            Some(Arc::from(bitstream::h264_fmtp(sps, pps)))
        };
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Video,
            codec: Codec::H264,
            clock_rate: crate::clock::VIDEO_CLOCK_RATE,
            channels: None,
            payload_type: 96,
            fmtp,
            control: Arc::from(format!("track{id}")),
            width: Some(width),
            height: Some(height),
            frame_rate: Some((frame_rate, 1)),
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: bitstream::build_avc_config_record(sps, pps).unwrap_or_default(),
        }
    }

    /// H.265 video track from encoder parameter sets (VPS/SPS/PPS NAL
    /// bodies without start codes).
    pub fn h265_video(
        id: TrackId,
        vps: &[u8],
        sps: &[u8],
        pps: &[u8],
        width: u32,
        height: u32,
        frame_rate: u32,
    ) -> Self {
        let fmtp = if vps.is_empty() || sps.is_empty() || pps.is_empty() {
            None
        } else {
            Some(Arc::from(bitstream::h265_fmtp(vps, sps, pps)))
        };
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Video,
            codec: Codec::H265,
            clock_rate: crate::clock::VIDEO_CLOCK_RATE,
            channels: None,
            payload_type: 96,
            fmtp,
            control: Arc::from(format!("track{id}")),
            width: Some(width),
            height: Some(height),
            frame_rate: Some((frame_rate, 1)),
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: bitstream::build_hevc_config_record(vps, sps, pps).unwrap_or_default(),
        }
    }

    /// AAC-LC audio track (MPEG4-GENERIC, RFC 3640 fmtp with an
    /// auto-generated `config=` AudioSpecificConfig).
    pub fn aac_audio(id: TrackId, sample_rate: u32, channels: u8) -> Self {
        let fmtp = bitstream::aac_audio_specific_config(sample_rate, channels)
            .map(|config| Arc::from(bitstream::aac_fmtp(&config)));
        let extradata = fmtp
            .as_ref()
            .map(|_| bitstream::aac_audio_specific_config_bytes(sample_rate, channels))
            .unwrap_or_default();
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Audio,
            codec: Codec::Aac,
            clock_rate: sample_rate,
            channels: Some(channels),
            payload_type: 97,
            fmtp,
            control: Arc::from(format!("track{id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata,
        }
    }

    /// Opus audio track (RFC 7587: 48 kHz clock, stereo by default, PT 96).
    pub fn opus_audio(id: TrackId, channels: u8) -> Self {
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Audio,
            codec: Codec::Opus,
            clock_rate: 48_000,
            channels: Some(channels.max(1)),
            payload_type: 96,
            fmtp: None,
            control: Arc::from(format!("track{id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: Some(20),
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }
    }

    /// G.711 A-law audio track (8 kHz, 1 channel; no fmtp needed).
    pub fn pcma_audio(id: TrackId, sample_rate: u32, channels: u8) -> Self {
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Audio,
            codec: Codec::Pcma,
            clock_rate: sample_rate,
            channels: Some(channels),
            payload_type: 8,
            fmtp: None,
            control: Arc::from(format!("track{id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }
    }

    /// MPEG-1/2 Audio (MP3) track: 90 kHz clock, static payload type 14.
    pub fn mp3_audio(id: TrackId) -> Self {
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Audio,
            codec: Codec::Mp3,
            clock_rate: 90_000,
            channels: Some(2),
            payload_type: 14,
            fmtp: None,
            control: Arc::from(format!("track{id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }
    }

    /// G.726 audio track (8 kHz, 1 channel); `codec` selects the bit rate.
    fn g726_audio(id: TrackId, codec: Codec) -> Self {
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Audio,
            codec,
            clock_rate: 8_000,
            channels: Some(1),
            payload_type: 96u8.saturating_add(id),
            fmtp: None,
            control: Arc::from(format!("track{id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }
    }

    pub fn g726_16_audio(id: TrackId) -> Self {
        Self::g726_audio(id, Codec::G726_16)
    }

    pub fn g726_24_audio(id: TrackId) -> Self {
        Self::g726_audio(id, Codec::G726_24)
    }

    pub fn g726_32_audio(id: TrackId) -> Self {
        Self::g726_audio(id, Codec::G726_32)
    }

    pub fn g726_40_audio(id: TrackId) -> Self {
        Self::g726_audio(id, Codec::G726_40)
    }

    /// AV1 video track (90 kHz clock, dynamic payload type).
    pub fn av1_video(id: TrackId, width: u32, height: u32) -> Self {
        Self::video_track(id, Codec::Av1, width, height)
    }

    /// VP8 video track (90 kHz clock, dynamic payload type).
    pub fn vp8_video(id: TrackId, width: u32, height: u32) -> Self {
        Self::video_track(id, Codec::Vp8, width, height)
    }

    /// VP9 video track (90 kHz clock, dynamic payload type).
    pub fn vp9_video(id: TrackId, width: u32, height: u32) -> Self {
        Self::video_track(id, Codec::Vp9, width, height)
    }

    /// Motion JPEG video track (90 kHz clock, dynamic payload type).
    pub fn jpeg_video(id: TrackId, width: u32, height: u32) -> Self {
        Self::video_track(id, Codec::Jpeg, width, height)
    }

    /// H.263 video track (`H263-1998`, 90 kHz clock).
    pub fn h263_video(id: TrackId, width: u32, height: u32) -> Self {
        Self::video_track(id, Codec::H263, width, height)
    }

    /// MPEG-4 Part 2 Visual track (`MP4V-ES`, 90 kHz clock).
    pub fn mpeg4_video(id: TrackId, width: u32, height: u32) -> Self {
        Self::video_track(id, Codec::Mpeg4, width, height)
    }

    fn video_track(id: TrackId, codec: Codec, width: u32, height: u32) -> Self {
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Video,
            codec,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96u8.saturating_add(id),
            fmtp: None,
            control: Arc::from(format!("track{id}")),
            width: Some(width),
            height: Some(height),
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }
    }

    /// G.711 μ-law audio track (8 kHz, 1 channel; no fmtp needed).
    pub fn pcmu_audio(id: TrackId, sample_rate: u32, channels: u8) -> Self {
        Self {
            simulcast_id: None,
            id,
            kind: MediaKind::Audio,
            codec: Codec::Pcmu,
            clock_rate: sample_rate,
            channels: Some(channels),
            payload_type: 0,
            fmtp: None,
            control: Arc::from(format!("track{id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
            extradata: Bytes::new(),
        }
    }
}

impl MediaDescription {
    /// Build a description from tracks (ids must be contiguous from 0).
    pub fn from_tracks(session_name: impl Into<Arc<str>>, tracks: Vec<TrackDescription>) -> Self {
        Self {
            session_name: session_name.into(),
            tracks,
            connection: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MediaDescription {
    pub session_name: Arc<str>,
    pub tracks: Vec<TrackDescription>,
    /// SDP connection information (`c=` line). None if not present.
    pub connection: Option<crate::connection::SdpConnection>,
}
impl MediaDescription {
    /// Build a description with no SDP session connection. Protocol servers
    /// add the negotiated `c=` information when encoding.
    pub fn new(session_name: impl Into<Arc<str>>, tracks: Vec<TrackDescription>) -> Self {
        Self {
            session_name: session_name.into(),
            tracks,
            connection: None,
        }
    }

    pub fn track(&self, id: TrackId) -> Option<&TrackDescription> {
        self.tracks.iter().find(|t| t.id == id)
    }
}

/// RTX (RFC 4588) parameters derived for one video track. RTX is advertised
/// only when the server enables it; the payload type is allocated from the
/// dynamic range so it never collides with a media PT.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RtxConfig {
    pub payload_type: u8,
    pub ssrc: u32,
    pub apt: u8,
}

impl RtxConfig {
    /// Create RTX parameters for one video track.
    pub const fn new(payload_type: u8, ssrc: u32, apt: u8) -> Self {
        Self {
            payload_type,
            ssrc,
            apt,
        }
    }
}

/// Allocate one RTX PT/SSRC per video track without colliding with any media
/// payload type in the description.
pub fn rtx_configs(description: &MediaDescription) -> std::collections::HashMap<u8, RtxConfig> {
    let used = description
        .tracks
        .iter()
        .map(|track| track.payload_type)
        .collect::<std::collections::HashSet<_>>();
    let mut assigned = std::collections::HashSet::new();
    let mut configs = std::collections::HashMap::new();
    for track in &description.tracks {
        if track.kind != MediaKind::Video || track.payload_type < 96 {
            continue;
        }
        let mut candidates = (96u8..=127).rev();
        let payload_type = candidates
            .find(|pt| !used.contains(pt) && !assigned.contains(pt) && *pt != track.payload_type);
        let Some(payload_type) = payload_type else {
            continue;
        };
        assigned.insert(payload_type);
        configs.insert(
            track.id,
            RtxConfig {
                payload_type,
                ssrc: 0x5254_0000
                    ^ (u32::from(track.id).wrapping_mul(0x9e37_79b9))
                    ^ u32::from(track.payload_type),
                apt: track.payload_type,
            },
        );
    }
    configs
}

#[cfg(test)]
mod rtx_tests {
    use super::*;

    #[test]
    fn rtx_payload_types_are_distinct_and_do_not_collide() {
        let description = MediaDescription::new(
            "rtx",
            vec![
                TrackDescription::h264_video(0, &[], &[], 640, 360, 30),
                TrackDescription::h264_video(1, &[], &[], 320, 180, 30),
            ],
        );
        let configs = rtx_configs(&description);
        assert_eq!(configs.len(), 2);
        let first = configs.get(&0).unwrap();
        let second = configs.get(&1).unwrap();
        assert_ne!(first.payload_type, second.payload_type);
        assert_eq!(first.apt, 96);
        assert!(first.payload_type >= 96 && first.payload_type <= 127);
        assert_ne!(first.ssrc, second.ssrc);
    }

    #[test]
    fn srtp_tracks_get_rtx_config() {
        let mut track = TrackDescription::h264_video(0, &[], &[], 640, 360, 30);
        track.crypto = Some(crate::crypto::SdpCrypto {
            tag: 1,
            crypto_suite: "AES_128_CM_HMAC_SHA1_80".into(),
            key_params: "inline:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
            session_params: None,
        });
        let description = MediaDescription::new("srtp", vec![track]);
        assert_eq!(rtx_configs(&description).len(), 1);
    }
}

#[cfg(test)]
mod fourcc_tests {
    use super::Codec;

    #[test]
    fn fourcc_roundtrip_and_known_values() {
        for codec in [
            Codec::H264,
            Codec::H265,
            Codec::Aac,
            Codec::Opus,
            Codec::Vp8,
            Codec::Vp9,
            Codec::Av1,
            Codec::Ac3,
            Codec::Eac3,
            Codec::Mp3,
            Codec::Pcma,
            Codec::Pcmu,
            Codec::G722,
            Codec::Jpeg,
            Codec::H263,
            Codec::Mpeg4,
            Codec::Text,
            Codec::Scte35,
        ] {
            assert_eq!(Codec::from_fourcc(codec.fourcc()), codec);
        }
        assert_eq!(Codec::H264.fourcc(), *b"avc1");
        assert_eq!(Codec::H265.fourcc(), *b"hvc1");
        assert_eq!(Codec::Aac.fourcc(), *b"mp4a");
        assert_eq!(
            Codec::from_fourcc(*b"avc2"),
            Codec(u32::from_be_bytes(*b"avc2"))
        );
        assert!(!Codec::from_fourcc(*b"xxxx").is_known());
    }
}
