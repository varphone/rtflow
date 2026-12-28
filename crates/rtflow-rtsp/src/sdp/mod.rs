use rtflow_core::error::{Error, Result};
use rtflow_media::{
    Codec, MediaDescription, MediaKind, RtcpAddress, RtxConfig, SdpDirection, TrackDescription,
};
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::Arc,
};

/// SDP connection information (RFC 4566 §5.7).
pub use rtflow_media::connection::SdpConnection;

/// SDP crypto attribute (RFC 4568).
pub use rtflow_media::crypto::SdpCrypto;

/// Bounds applied while parsing an SDP description.
#[derive(Clone, Copy, Debug)]
pub struct SdpLimits {
    /// Maximum number of media sections (tracks) accepted.
    pub max_tracks: usize,
}

impl Default for SdpLimits {
    fn default() -> Self {
        Self { max_tracks: 64 }
    }
}

/// RFC 4570 source-specific multicast filter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceFilter {
    /// true = incl (only these sources), false = excl.
    pub include: bool,
    pub nettype: String,
    pub addrtype: String,
    pub destination: IpAddr,
    pub sources: Vec<IpAddr>,
}

/// One `a=ssrc:<id> <name>[:<value>]` attribute (RFC 5576).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SsrcAttribute {
    pub ssrc: u32,
    pub name: String,
    pub value: Option<String>,
}

/// RFC 4145 a=setup role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupRole {
    Active,
    Passive,
    ActPass,
}

/// SDP attributes that are not represented in MediaDescription.
///
/// The RTSP media model only keeps what senders need; these attributes are
/// exposed separately so existing consumers are unaffected. Malformed
/// individual attributes are skipped rather than rejecting the stream.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SdpExtras {
    /// Session-level a=rtcp-mux (RFC 5761).
    pub session_rtcp_mux: bool,
    /// Media sections (track ids) advertising a=rtcp-mux.
    pub rtcp_mux_tracks: HashSet<u8>,
    /// Session-level a=source-filter (RFC 4570).
    ///
    /// Media-level `a=source-filter` is currently not represented by the media
    /// model and is ignored; only the session-level filter is exposed here.
    pub source_filters: Vec<SourceFilter>,
    /// Per-track a=ssrc attributes.
    pub ssrc_attributes: HashMap<u8, Vec<SsrcAttribute>>,
    /// Per-track a=setup role.
    pub setup_roles: HashMap<u8, SetupRole>,
}

impl SdpExtras {
    /// Whether a=rtcp-mux applies to this track.
    pub fn rtcp_mux_for(&self, track_id: u8) -> bool {
        self.session_rtcp_mux || self.rtcp_mux_tracks.contains(&track_id)
    }

    /// The first SSRC advertised for a track, if any.
    pub fn ssrc_for(&self, track_id: u8) -> Option<u32> {
        self.ssrc_attributes
            .get(&track_id)
            .and_then(|attributes| attributes.first())
            .map(|attribute| attribute.ssrc)
    }
}

pub fn parse(data: &[u8]) -> Result<MediaDescription> {
    parse_with_limits(data, SdpLimits::default())
}

/// Parse SDP with explicit resource bounds.
pub fn parse_with_limits(data: &[u8], limits: SdpLimits) -> Result<MediaDescription> {
    parse_with_extras(data, limits).map(|(description, _)| description)
}

/// Parse SDP and return the attributes the media model does not carry.
pub fn parse_with_extras(data: &[u8], limits: SdpLimits) -> Result<(MediaDescription, SdpExtras)> {
    if limits.max_tracks == 0 {
        return Err(Error::Limit("SDP tracks"));
    }
    let text = std::str::from_utf8(data).map_err(|_| Error::Rtsp("SDP is not UTF-8".into()))?;
    let mut name = Arc::<str>::from("RTSP stream");
    // Session-level a=control (RFC 2326) seen before any m= line; media
    // controls are resolved relative to it.
    let mut session_control: Option<String> = None;
    let mut connection: Option<SdpConnection> = None;
    let mut tracks = Vec::new();
    let mut extras = SdpExtras::default();
    let mut current: Option<TrackDescription> = None;
    let mut mapped_payloads = HashSet::new();
    let mut payload_candidates: HashSet<u8> = HashSet::new();
    for line in text.lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("s=") {
            name = Arc::from(value)
        } else if let Some(_value) = line.strip_prefix("c=") {
            connection = Some(parse_connection(_value)?);
        } else if let Some(value) = line.strip_prefix("b=AS:") {
            if let Some(track) = current.as_mut()
                && let Ok(bandwidth) = value.trim().parse::<u32>()
            {
                track.bandwidth_as = Some(bandwidth);
            }
        } else if let Some(value) = line.strip_prefix("m=") {
            if tracks.len().saturating_add(usize::from(current.is_some())) >= limits.max_tracks {
                return Err(Error::Limit("SDP tracks"));
            }
            if let Some(track) = current.take() {
                tracks.push(track)
            }
            let fields: Vec<_> = value.split_whitespace().collect();
            if fields.len() < 4 {
                continue;
            }
            let kind = match fields.first().copied() {
                Some("video") => MediaKind::Video,
                Some("audio") => MediaKind::Audio,
                Some("text") => MediaKind::Subtitle,
                _ => continue,
            };
            // RTSP uses RTP/AVP; RTP/SAVP appears when SRTP is offered. Other
            // profiles (e.g. WebRTC UDP/TLS/RTP/SAVPF) are not RTSP media.
            let protocol = fields
                .get(2)
                .map_or_else(String::new, |value| value.to_ascii_uppercase());
            if !matches!(protocol.as_str(), "RTP/AVP" | "RTP/SAVP") {
                continue;
            }
            let payloads: Vec<u8> = fields
                .get(3..)
                .unwrap_or_default()
                .iter()
                .filter_map(|value| value.parse::<u8>().ok())
                .filter(|payload| *payload <= 127)
                .collect();
            let Some(&payload_type) = payloads.first() else {
                continue;
            };
            if let Some(connection) = connection.as_mut()
                && connection.address.is_multicast()
                && connection.port.is_none()
                && let Some(port) = fields
                    .get(1)
                    .and_then(|value| value.parse::<u16>().ok())
                    .filter(|port| *port > 0)
            {
                connection.port = Some(port);
            }
            payload_candidates = payloads.into_iter().collect();
            let (codec, clock_rate, channels) = match (kind, payload_type) {
                (MediaKind::Audio, 0) => (Codec::Pcmu, 8_000, Some(1)),
                (MediaKind::Audio, 8) => (Codec::Pcma, 8_000, Some(1)),
                (MediaKind::Audio, 14) => (Codec::Mp3, 90_000, None),
                (MediaKind::Audio, 9) => (Codec::G722, 8_000, Some(1)),
                (MediaKind::Video, 34) => (Codec::H263, 90_000, None),
                (MediaKind::Video, 26) => (Codec::Jpeg, 90_000, None),
                (MediaKind::Video, value) if value >= 96 => (Codec::H264, 90_000, None),
                (MediaKind::Audio, value) if value >= 96 => (Codec::Aac, 48_000, Some(2)),
                (MediaKind::Subtitle, _) => (Codec::Text, 1_000, None),
                _ => {
                    return Err(Error::Rtsp(format!(
                        "unsupported static RTP payload type {payload_type} for {kind:?}"
                    )));
                }
            };
            current = Some(TrackDescription {
                simulcast_id: None,
                extradata: Default::default(),
                id: tracks.len() as u8,
                kind,
                codec,
                clock_rate,
                channels,
                payload_type,
                fmtp: None,
                control: Arc::from(""),
                width: None,
                height: None,
                frame_rate: None,
                crypto: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
            });
        } else if let Some(value) = line.strip_prefix("a=rtpmap:") {
            let (pt, encoding) = value
                .split_once(' ')
                .ok_or_else(|| Error::Rtsp("bad rtpmap".into()))?;
            let parts: Vec<_> = encoding.split('/').collect();
            let pt: u8 = pt
                .parse()
                .map_err(|_| Error::Rtsp("invalid rtpmap payload type".into()))?;
            if let Some(track) = current.as_mut()
                && payload_candidates.contains(&pt)
            {
                let encoding_name = parts.first().copied().unwrap_or("");
                if encoding_name.eq_ignore_ascii_case("RTX") {
                    track.rtx = Some(RtxConfig::new(pt, 0, 0));
                    continue;
                }
                track.payload_type = pt;
                track.codec = match encoding_name.to_ascii_uppercase().as_str() {
                    "H264" => Codec::H264,
                    "H265" | "HEVC" => Codec::H265,
                    "MPEG4-GENERIC" => Codec::Aac,
                    "PCMA" => Codec::Pcma,
                    "PCMU" => Codec::Pcmu,
                    "OPUS" => Codec::Opus,
                    "VP8" => Codec::Vp8,
                    "VP9" => Codec::Vp9,
                    "MPA" | "MP3" | "MPEG-AUDIO" => Codec::Mp3,
                    "AC3" => Codec::Ac3,
                    "EAC3" => Codec::Eac3,
                    "G726-16" => Codec::G726_16,
                    "G726-24" => Codec::G726_24,
                    "G726-32" => Codec::G726_32,
                    "G726-40" => Codec::G726_40,
                    "G722" => Codec::G722,
                    "AV1" => Codec::Av1,
                    "JPEG" => Codec::Jpeg,
                    "H263-1998" | "H263" | "H263-2000" => Codec::H263,
                    "MP4V-ES" => Codec::Mpeg4,
                    "T140" | "TEXT" => Codec::Text,
                    _ => return Err(Error::Rtsp("unsupported SDP codec".into())),
                };
                track.clock_rate = parts
                    .get(1)
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(track.clock_rate);
                track.channels = parts.get(2).and_then(|value| value.parse().ok());
                mapped_payloads.insert(track.payload_type);
            }
        } else if let Some(value) = line.strip_prefix("a=") {
            let value = value.trim();
            if let Some(track) = current.as_mut() {
                if value.eq_ignore_ascii_case("rtcp-mux") {
                    extras.rtcp_mux_tracks.insert(track.id);
                } else if let Some(rest) = value.strip_prefix("ssrc:") {
                    if let Some(attribute) = parse_ssrc(rest) {
                        extras
                            .ssrc_attributes
                            .entry(track.id)
                            .or_default()
                            .push(attribute);
                    }
                } else if let Some(role) = value.strip_prefix("setup:").and_then(parse_setup_role) {
                    extras.setup_roles.insert(track.id, role);
                }
                if let Some(direction) = SdpDirection::parse(value) {
                    track.direction = Some(direction);
                } else if let Some(ptime) = value.strip_prefix("ptime:") {
                    track.ptime = ptime.trim().parse::<u32>().ok().filter(|value| *value > 0);
                } else if let Some(rtcp) = value.strip_prefix("rtcp:") {
                    let mut fields = rtcp.split_whitespace();
                    if let Some(port) = fields.next().and_then(|value| value.parse::<u16>().ok()) {
                        let address = fields
                            .find(|field| field.parse::<std::net::IpAddr>().is_ok())
                            .and_then(|field| field.parse::<std::net::IpAddr>().ok());
                        track.rtcp = Some(RtcpAddress { port, address });
                    }
                } else if let Some(framerate) = value.strip_prefix("framerate:") {
                    if let Ok(fps) = framerate.trim().parse::<f64>()
                        && fps.is_finite()
                        && fps > 0.0
                        && fps <= 1_000.0
                    {
                        let numerator = (fps * 1_000.0).round() as u32;
                        let divisor = gcd(numerator, 1_000);
                        track.frame_rate = Some((
                            numerator.checked_div(divisor).unwrap_or(0),
                            1_000u32.checked_div(divisor).unwrap_or(0),
                        ));
                    }
                } else if let Some(framesize) = value.strip_prefix("framesize:") {
                    let mut fields = framesize.split_whitespace();
                    if let (Some(_pt), Some(size)) = (fields.next(), fields.next())
                        && let Some((width, height)) = size.split_once('-')
                    {
                        track.width = width.parse().ok();
                        track.height = height.parse().ok();
                    }
                } else if let Some(dimensions) = value.strip_prefix("x-dimensions:") {
                    // Hikvision (and the C implementation) advertise the video
                    // resolution this way, also for H.264 where `a=framesize`
                    // is not defined.
                    if let Some((width, height)) = dimensions.trim().split_once(',') {
                        track.width = width.trim().parse().ok().or(track.width);
                        track.height = height.trim().parse().ok().or(track.height);
                    }
                } else if let Some(fmtp) = value.strip_prefix("fmtp:") {
                    let (payload_type, fmtp) = fmtp
                        .split_once(' ')
                        .ok_or_else(|| Error::Rtsp("bad fmtp".into()))?;
                    let parsed_pt = payload_type.parse::<u8>().ok();
                    if let Some(rtx) = track.rtx.as_mut()
                        && parsed_pt == Some(rtx.payload_type)
                    {
                        if let Some(apt) = fmtp
                            .split(';')
                            .find_map(|part| part.trim().strip_prefix("apt="))
                            .and_then(|value| value.parse::<u8>().ok())
                        {
                            rtx.apt = apt;
                        }
                    } else if parsed_pt == Some(track.payload_type) {
                        track.fmtp = Some(Arc::from(fmtp));
                    }
                } else if let Some(control) = value.strip_prefix("control:") {
                    // Media control URLs are relative to the session-level
                    // control when one exists (RFC 2326 §C.1).
                    let control = match &session_control {
                        Some(base)
                            if !control.starts_with('/')
                                && !control.contains("://")
                                && control != "*"
                                && base != "*" =>
                        {
                            format!("{}/{}", base.trim_end_matches('/'), control)
                        }
                        _ => control.to_string(),
                    };
                    track.control = Arc::from(control);
                }
            } else if value.eq_ignore_ascii_case("rtcp-mux") {
                extras.session_rtcp_mux = true;
            } else if let Some(filter) = value.strip_prefix("source-filter:") {
                if let Some(filter) = parse_source_filter(filter) {
                    extras.source_filters.push(filter);
                }
            } else if let Some(control) = value.strip_prefix("control:")
                && session_control.is_none()
            {
                session_control = Some(control.to_string());
            }
            if let Some(crypto) = value.strip_prefix("crypto:")
                && let Some(track) = current.as_mut()
            {
                let mut parts = crypto.splitn(4, ' ');
                let tag = parts
                    .next()
                    .and_then(|t| t.parse::<u32>().ok())
                    .ok_or_else(|| Error::Rtsp("bad SDP crypto tag".into()))?;
                let crypto_suite = parts
                    .next()
                    .ok_or_else(|| Error::Rtsp("bad SDP crypto suite".into()))?
                    .to_owned();
                let key_params = parts
                    .next()
                    .ok_or_else(|| Error::Rtsp("bad SDP crypto key-params".into()))?
                    .to_owned();
                let session_params = parts.next().map(str::to_owned);
                track.crypto = Some(SdpCrypto {
                    tag,
                    crypto_suite,
                    key_params,
                    session_params,
                });
            }
        }
    }
    if let Some(track) = current {
        tracks.push(track)
    }
    if tracks.is_empty() {
        return Err(Error::Rtsp("SDP has no supported tracks".into()));
    }
    for track in &mut tracks {
        if track.payload_type >= 96 && !mapped_payloads.contains(&track.payload_type) {
            return Err(Error::Rtsp(format!(
                "dynamic payload type {} has no rtpmap",
                track.payload_type
            )));
        }
        if let Some(rtx) = track.rtx.as_mut()
            && rtx.apt == 0
        {
            rtx.apt = track.payload_type;
        }
        if track.control.is_empty() {
            track.control = Arc::from(format!("trackID={}", track.id));
        }
        if track.extradata.is_empty() {
            track.extradata = extradata::extradata_from_fmtp(track);
        }
    }
    Ok((
        MediaDescription {
            session_name: name,
            tracks,
            connection,
        },
        extras,
    ))
}

/// Parse the remainder of an `a=ssrc` line: `<id> <name>[:<value>]`.
fn parse_ssrc(rest: &str) -> Option<SsrcAttribute> {
    let (ssrc, rest) = rest.split_once(char::is_whitespace)?;
    let ssrc = ssrc.trim().parse::<u32>().ok()?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let (name, value) = match rest.split_once(':') {
        Some((name, value)) => (name, Some(value.trim().to_string())),
        None => (rest, None),
    };
    Some(SsrcAttribute {
        ssrc,
        name: name.trim().to_string(),
        value,
    })
}

/// Parse an a=setup role (RFC 4145).
fn parse_setup_role(value: &str) -> Option<SetupRole> {
    match value.trim().to_ascii_lowercase().as_str() {
        "active" => Some(SetupRole::Active),
        "passive" => Some(SetupRole::Passive),
        "actpass" => Some(SetupRole::ActPass),
        _ => None,
    }
}

/// Parse an a=source-filter value (RFC 4570):
/// <incl|excl> <nettype> <addrtype> <dest> <src>...
fn parse_source_filter(value: &str) -> Option<SourceFilter> {
    let mut fields = value.split_whitespace();
    let mode = fields.next()?.to_ascii_lowercase();
    let include = match mode.as_str() {
        "incl" | "include" => true,
        "excl" | "exclude" => false,
        _ => return None,
    };
    let nettype = fields.next()?.to_string();
    let addrtype = fields.next()?.to_string();
    let destination = fields.next()?.parse::<IpAddr>().ok()?;
    let sources = fields
        .filter_map(|field| field.parse::<IpAddr>().ok())
        .collect();
    Some(SourceFilter {
        include,
        nettype,
        addrtype,
        destination,
        sources,
    })
}

fn parse_connection(value: &str) -> Result<SdpConnection> {
    let parts: Vec<_> = value.split_whitespace().collect();
    if parts.len() < 3 {
        return Err(Error::Rtsp("SDP c= line too short".into()));
    }
    let addr_type = parts
        .get(1)
        .copied()
        .ok_or_else(|| Error::Rtsp("SDP c= line too short".into()))?
        .to_owned();
    let addr_part = parts
        .get(2)
        .copied()
        .ok_or_else(|| Error::Rtsp("SDP c= line too short".into()))?;
    let (addr_str, ttl) = if let Some((addr, ttl_str)) = addr_part.split_once('/') {
        let ttl: u8 = ttl_str
            .parse()
            .map_err(|_| Error::Rtsp("invalid SDP connection TTL".into()))?;
        (addr, Some(ttl))
    } else {
        (addr_part, None)
    };
    let address: std::net::IpAddr = addr_str
        .parse()
        .map_err(|_| Error::Rtsp("invalid SDP connection address".into()))?;
    Ok(SdpConnection {
        addr_type,
        address,
        ttl,
        port: None,
    })
}

pub fn control_uri(base: &str, control: &str) -> Result<String> {
    if control == "*" || control.is_empty() {
        return Ok(base.to_owned());
    }
    if let Ok(absolute) = url::Url::parse(control) {
        return Ok(absolute.into());
    }
    let mut base = url::Url::parse(base)
        .map_err(|error| Error::Rtsp(format!("invalid SDP control base: {error}")))?;
    base.set_query(None);
    base.set_fragment(None);
    if control.starts_with('/') {
        base.set_path(control);
        return Ok(base.into());
    }
    if !base.path().ends_with('/') {
        let path = format!("{}/", base.path());
        base.set_path(&path);
    }
    base.join(control)
        .map(Into::into)
        .map_err(|error| Error::Rtsp(format!("invalid SDP control URI: {error}")))
}

fn gcd(mut left: u32, mut right: u32) -> u32 {
    while right != 0 {
        let remainder = left.checked_rem(right).unwrap_or(0);
        left = right;
        right = remainder;
    }
    left.max(1)
}

pub fn encode(description: &MediaDescription) -> String {
    encode_to(description, None)
}

/// Encode SDP, choosing the `c=` address family from `local_ip`.
///
/// `None` keeps the historical `c=IN IP4 0.0.0.0` (valid for IPv4 and
/// accepted by most clients); an IPv6 local address emits `c=IN IP6 ::`.
pub fn encode_to(description: &MediaDescription, local_ip: Option<std::net::IpAddr>) -> String {
    encode_with(description, local_ip, false)
}

/// Encode SDP with optional `a=rtcp-mux` advertisement.
pub fn encode_with(
    description: &MediaDescription,
    local_ip: Option<std::net::IpAddr>,
    rtcp_mux: bool,
) -> String {
    encode_with_options(description, local_ip, rtcp_mux, false, &HashMap::new())
}

/// Encode SDP with optional RTX (RFC 4588) advertisement.
pub fn encode_with_rtx(
    description: &MediaDescription,
    local_ip: Option<std::net::IpAddr>,
    rtcp_mux: bool,
    rtx: bool,
) -> String {
    encode_with_options(description, local_ip, rtcp_mux, rtx, &HashMap::new())
}

/// Encode SDP with per-track `a=ssrc` advertisements (RFC 5576).
///
/// A DESCRIBE can arrive before SETUP, and RFC 5576 exists so a gateway can
/// bind the RTP stream before the first packet arrives: the server passes
/// the exact SSRC its SETUP response will echo and its sender will write
/// into the RTP header, so the SDP never promises a different stream.
/// (`a=ssrc:<id> cname:<cname>`; RFC 3550 §6.5.1 wants the SDP CNAME to be
/// the same identity the RTCP SDES chunk carries.)
pub fn encode_with_ssrc(
    description: &MediaDescription,
    local_ip: Option<std::net::IpAddr>,
    rtcp_mux: bool,
    rtx: bool,
    ssrc: &HashMap<u8, Vec<SsrcAttribute>>,
) -> String {
    encode_with_options(description, local_ip, rtcp_mux, rtx, ssrc)
}

fn encode_with_options(
    description: &MediaDescription,
    local_ip: Option<std::net::IpAddr>,
    rtcp_mux: bool,
    rtx: bool,
    ssrc: &HashMap<u8, Vec<SsrcAttribute>>,
) -> String {
    let rtx_configs = if rtx {
        rtflow_media::rtx_configs(description)
    } else {
        std::collections::HashMap::new()
    };
    let mut output = format!(
        "v=0\r\no=- 0 0 IN IP4 0.0.0.0\r\ns={}\r\nt=0 0\r\n",
        description.session_name
    );
    // RFC 2326 §C.1: a unicast SDP should carry a c= line too (0.0.0.0
    // means "this host"); multicast uses the explicit connection.
    let connection = description.connection.as_ref().map(|conn| {
        let ttl_str = conn.ttl.map(|t| format!("/{t}")).unwrap_or_default();
        format!("c=IN {} {}{}\r\n", conn.addr_type, conn.address, ttl_str)
    });
    if let Some(connection) = connection {
        output.push_str(&connection);
    } else if matches!(local_ip, Some(std::net::IpAddr::V6(_))) {
        output.push_str("c=IN IP6 ::\r\n");
    } else {
        output.push_str("c=IN IP4 0.0.0.0\r\n");
    }
    // Aggregate control + live range (as ZLMediaKit announces): some
    // demuxers treat their presence as "presentation ready" and skip
    // lengthy stream-info probing on PLAY.
    output.push_str("a=control:*\r\na=range:npt=now-\r\n");
    for track in &description.tracks {
        let media = match track.kind {
            MediaKind::Video => "video",
            MediaKind::Audio => "audio",
            MediaKind::Subtitle => "text",
            _ => continue,
        };
        let codec = match track.codec {
            Codec::H264 => "H264",
            Codec::H265 => "H265",
            Codec::Aac => "MPEG4-GENERIC",
            Codec::Pcma => "PCMA",
            Codec::Pcmu => "PCMU",
            Codec::Opus => "opus",
            Codec::Vp8 => "VP8",
            Codec::Vp9 => "VP9",
            Codec::Mp3 => "MPA",
            Codec::Ac3 => "AC3",
            Codec::Eac3 => "EAC3",
            Codec::G726_16 => "G726-16",
            Codec::G726_24 => "G726-24",
            Codec::G726_32 => "G726-32",
            Codec::G726_40 => "G726-40",
            Codec::G722 => "G722",
            Codec::Av1 => "AV1",
            Codec::Jpeg => "JPEG",
            Codec::H263 => "H263",
            Codec::Mpeg4 => "MP4V-ES",
            Codec::Text => "T140",
            // `Codec` is `#[non_exhaustive]`: unknown codecs fall back to a
            // dynamic payload name so the SDP stays parseable.
            _ => "unknown",
        };
        let media_port = description
            .connection
            .as_ref()
            .filter(|connection| connection.address.is_multicast())
            .and_then(|connection| connection.port)
            .unwrap_or(0);
        let profile = if track.crypto.is_some() {
            "RTP/SAVP"
        } else {
            "RTP/AVP"
        };
        if let Some(rtx) = rtx_configs.get(&track.id) {
            output.push_str(&format!(
                "m={media} {media_port} {profile} {} {}\r\n",
                track.payload_type, rtx.payload_type
            ));
        } else {
            output.push_str(&format!(
                "m={media} {media_port} {profile} {}\r\n",
                track.payload_type
            ));
        }
        // PT 14 is the static MPEG audio payload; adding an rtpmap makes
        // FFmpeg treat the stream as dynamic MPA (MP2) instead of MP3.
        if !(track.codec == Codec::Mp3 && track.payload_type == 14) {
            output.push_str(&format!(
                "a=rtpmap:{} {codec}/{}{}\r\n",
                track.payload_type,
                track.clock_rate,
                if track.kind == MediaKind::Subtitle {
                    String::new()
                } else {
                    track
                        .channels
                        .map(|value| format!("/{value}"))
                        .unwrap_or_default()
                }
            ));
        }
        if let Some(bandwidth) = track.bandwidth_as {
            output.push_str(&format!("b=AS:{bandwidth}\r\n"));
        }
        if let (Some(width), Some(height)) = (track.width, track.height)
            && matches!(track.codec, Codec::Jpeg | Codec::H263)
        {
            output.push_str(&format!(
                "a=framesize:{} {width}-{height}\r\n",
                track.payload_type
            ));
        }
        if let (Some(width), Some(height)) = (track.width, track.height) {
            // Hikvision NVRs and the C implementation read the resolution from
            // `a=x-dimensions:<w>,<h>`; keep `a=framesize` above for the codecs
            // RFC 2326 defines it for.
            output.push_str(&format!("a=x-dimensions:{width},{height}\r\n"));
        }
        if let Some(direction) = track.direction {
            output.push_str(&format!("a={}\r\n", direction.as_str()));
        }
        if let Some(ptime) = track.ptime {
            output.push_str(&format!("a=ptime:{ptime}\r\n"));
        }
        if let Some(rtcp) = track.rtcp {
            if let Some(address) = rtcp.address {
                let family = if address.is_ipv6() { "IP6" } else { "IP4" };
                output.push_str(&format!("a=rtcp:{} IN {family} {address}\r\n", rtcp.port));
            } else {
                output.push_str(&format!("a=rtcp:{}\r\n", rtcp.port));
            }
        }
        if let Some(fmtp) = &track.fmtp {
            output.push_str(&format!("a=fmtp:{} {}\r\n", track.payload_type, fmtp))
        } else if track.codec == Codec::Aac {
            // Ts/SRT-derived mounts carry no fmtp of their own; synthesize
            // the AudioSpecificConfig so strict demuxers (ffprobe aborts
            // with "Error parsing AU headers" otherwise) can init AAC.
            let channels = track.channels.unwrap_or(2);
            let asc = rtflow_media::bitstream::aac_audio_specific_config_bytes(
                track.clock_rate,
                channels,
            );
            let hex: String = asc.iter().map(|b| format!("{b:02x}")).collect();
            // Full RFC 3640 parameter set (as ffmpeg announces): some
            // demuxers refuse short-form fmtp during probing and stall
            // stream-info until analyzeduration expires.
            output.push_str(&format!(
                "a=fmtp:{} profile-level-id=1;mode=AAC-hbr;sizelength=13;indexlength=3;indexdeltalength=3;config={hex}\r\n",
                track.payload_type
            ));
        }
        if let Some(rtx) = rtx_configs.get(&track.id) {
            output.push_str(&format!(
                "a=rtpmap:{} rtx/{}\r\n",
                rtx.payload_type, track.clock_rate
            ));
            output.push_str(&format!(
                "a=fmtp:{} apt={}\r\n",
                rtx.payload_type, track.payload_type
            ));
        }
        if rtcp_mux {
            output.push_str("a=rtcp-mux\r\n");
        }
        if let Some((numerator, denominator)) = track.frame_rate
            && numerator > 0
            && denominator > 0
        {
            let mut rate = format!("{:.3}", f64::from(numerator) / f64::from(denominator));
            while rate.ends_with('0') {
                rate.pop();
            }
            if rate.ends_with('.') {
                rate.pop();
            }
            output.push_str(&format!("a=framerate:{rate}\r\n"));
        }
        if let Some(crypto) = &track.crypto {
            output.push_str(&format!(
                "a=crypto:{} {} {}",
                crypto.tag, crypto.crypto_suite, crypto.key_params
            ));
            if let Some(params) = &crypto.session_params {
                output.push_str(&format!(" {params}"));
            }
            output.push_str("\r\n");
        }
        output.push_str(&format!("a=control:{}\r\n", track.control));
        // RFC 5576 pre-anchoring: name the stream this server will send, so a
        // receiver can bind it before SETUP/the first RTP packet. Emitted
        // last (after a=control) to keep the media section readable.
        for attribute in ssrc.get(&track.id).into_iter().flatten() {
            match &attribute.value {
                Some(value) => output.push_str(&format!(
                    "a=ssrc:{} {}:{}\r\n",
                    attribute.ssrc, attribute.name, value
                )),
                None => {
                    output.push_str(&format!("a=ssrc:{} {}\r\n", attribute.ssrc, attribute.name))
                }
            }
        }
    }
    output
}

mod extradata;

#[cfg(test)]
mod tests;
