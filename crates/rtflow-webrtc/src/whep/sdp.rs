//! SDP/codec 协商辅助：浏览器 offer 里有哪些编码、`add_track` 用的 fmtp、
//! H.264 `profile-level-id` 校正，以及把 gathered ICE 候选拼进 answer。

use std::collections::HashSet;
use std::sync::Arc;

use rtc::rtp_transceiver::rtp_sender::RtpCodecKind;
use webrtc::peer_connection::RTCSessionDescription;

use crate::transport::{PcState, append_candidates};
use rtflow_media::Codec;
use rtflow_media::bitstream::{h264_parameter_sets, h264_profile_level_id as sps_profile_level_id};
use rtflow_mount::MountHandle;

/// MIME type for a WebRTC-capable codec (H.264/H.265/VP8/VP9, Opus,
/// G.711 PCMA/PCMU, AAC-LC).
pub(super) fn offered_encodings(sdp: &str) -> HashSet<String> {
    let mut offered = HashSet::new();
    for line in sdp.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("a=rtpmap:")
            && let Some((_pt, encoding)) = rest.split_once(' ')
            && let Some(name) = encoding.split('/').next()
        {
            offered.insert(name.to_ascii_uppercase());
        }
    }
    offered
}

pub(super) fn codec_encoding(codec: Codec) -> String {
    match codec {
        Codec::H264 => "H264".into(),
        Codec::H265 => "H265".into(),
        Codec::VP8 => "VP8".into(),
        Codec::VP9 => "VP9".into(),
        Codec::OPUS => "OPUS".into(),
        Codec::PCMA => "PCMA".into(),
        Codec::PCMU => "PCMU".into(),
        Codec::AAC => "MP4A.40.2".into(),
        Codec::AV1 => "AV1".into(),
        Codec::G722 => "G722".into(),
        _ => String::new(),
    }
}

pub(super) fn codec_fmtp(codec: Codec, source_fmtp: Option<&str>) -> String {
    match codec {
        Codec::H264 => h264_negotiation_fmtp(source_fmtp),
        Codec::OPUS => "minptime=10;useinbandfec=1".to_string(),
        // The media engine registers exactly one AV1 profile (profile-id=0);
        // a source track with another profile cannot be added and is skipped
        // by the caller with a warning.
        Codec::AV1 => match source_fmtp.and_then(|fmtp| fmtp_param(fmtp, "profile-id")) {
            Some("0") => "profile-id=0".to_string(),
            _ => "profile-id=0".to_string(),
        },
        _ => String::new(),
    }
}

/// H.264 fmtp used for `add_track` (media-engine codec matching).
///
/// The track's codec must be one the media engine registered, otherwise
/// `add_track` fails with `ErrRTPTransceiverCodecUnsupported`. Keep the
/// stream's profile when the engine knows it (it ignores only the level
/// byte), and fall back to the engine's Baseline configuration otherwise.
/// The SDP answer itself is corrected from the live SPS after negotiation,
/// see [`rewrite_h264_profile_level_id`].
fn h264_negotiation_fmtp(source_fmtp: Option<&str>) -> String {
    const DEFAULT: &str = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";
    let Some(profile) = source_fmtp.and_then(|fmtp| fmtp_param(fmtp, "profile-level-id")) else {
        return DEFAULT.to_string();
    };
    // Profiles registered by `MediaEngine::register_default_codecs`: baseline
    // (42 00), constrained baseline (42 e0) and high (64 00). Matching is on
    // the first two bytes, so the level may be anything.
    let prefix = profile.get(..4).unwrap_or("");
    let known = ["4200", "42e0", "6400"]
        .iter()
        .any(|known| prefix.eq_ignore_ascii_case(known));
    if known {
        format!("level-asymmetry-allowed=1;packetization-mode=1;profile-level-id={profile}")
    } else {
        DEFAULT.to_string()
    }
}

/// One `key=value` parameter of an SDP fmtp value.
fn fmtp_param<'a>(fmtp: &'a str, key: &str) -> Option<&'a str> {
    fmtp.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name.trim() == key).then_some(value.trim())
    })
}

/// Replace `profile-level-id=...` inside an SDP fmtp value.
///
/// The answer may only change the level byte when the stream uses a
/// different profile than the one the browser offered (RFC 6184 keeps the
/// profile symmetric); when both have the same `profile_idc` (baseline
/// here) the whole live value is used so the SDP matches the SPS.
fn replace_profile_level_id(fmtp: &str, actual: &str) -> String {
    const KEY: &str = "profile-level-id=";
    let mut out = String::with_capacity(fmtp.len().saturating_add(8));
    let mut rest = fmtp;
    while let Some(at) = rest.find(KEY) {
        // Only replace a whole parameter name (guards against a future
        // `x-profile-level-id=` style key).
        let boundary = at == 0
            || rest.as_bytes().get(at.saturating_sub(1)) == Some(&b';')
            || rest.as_bytes().get(at.saturating_sub(1)) == Some(&b' ');
        if !boundary {
            out.push_str(&rest[..at.saturating_add(KEY.len())]);
            rest = &rest[at.saturating_add(KEY.len())..];
            continue;
        }
        let after = &rest[at.saturating_add(KEY.len())..];
        let end = after.find(';').unwrap_or(after.len());
        let current = &after[..end];
        let replacement = if current.len() >= 2
            && actual.len() >= 2
            && current[..2].eq_ignore_ascii_case(&actual[..2])
        {
            actual.to_string()
        } else if current.len() == 6 && actual.len() == 6 {
            format!("{}{}", &current[..4], &actual[4..])
        } else {
            actual.to_string()
        };

        out.push_str(&rest[..at]);
        out.push_str(KEY);
        out.push_str(&replacement);
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

// 关于 playout-delay：不要手工往 RTP 头里塞扩展。SDP 里的 a=extmap 只是字符串，
// 真正序列化扩展的是媒体引擎；自己拼 Header 会让浏览器把包判成畸形，表现为
// 「WHEP 协商成功但没有视频轨」（实测）。要做得扩进引擎的扩展表。见 docs/lessons.md。

/// Rewrite every H.264 `profile-level-id` in an SDP answer so it describes
/// the bitstream that is actually sent.
///
/// The answer is generated from the media engine (and the browser offer),
/// which fixes the value at Baseline 3.1 (`42e01f`) regardless of the
/// encoder's real SPS (a 5 MP stream is usually level 4.x). Negotiation
/// itself is untouched: the PTs were already matched against the media engine
/// before this point. The profile byte is kept when the stream uses a
/// different profile than the answer (RFC 6184 requires symmetry); in the
/// common same-profile case the whole value follows the live SPS.
pub(super) fn rewrite_h264_profile_level_id(sdp: &str, actual: &str) -> String {
    if actual.len() != 6 || !actual.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        // Never emit a malformed fmtp parameter.
        return sdp.to_owned();
    }
    let mut h264_payload_types = HashSet::new();
    for line in sdp.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("a=rtpmap:")
            && let Some((payload_type, encoding)) = rest.split_once(' ')
            && encoding.to_ascii_uppercase().starts_with("H264/")
        {
            h264_payload_types.insert(payload_type.trim().to_string());
        }
    }
    if h264_payload_types.is_empty() {
        return sdp.to_owned();
    }

    let mut out = String::with_capacity(sdp.len());
    for line in sdp.split_inclusive('\n') {
        let body = line
            .strip_suffix("\r\n")
            .or_else(|| line.strip_suffix('\n'))
            .unwrap_or(line);
        if let Some(rest) = body.strip_prefix("a=fmtp:")
            && let Some((payload_type, params)) = rest.split_once(' ')
            && h264_payload_types.contains(payload_type.trim())
            && params.contains("profile-level-id=")
        {
            out.push_str("a=fmtp:");
            out.push_str(payload_type);
            out.push(' ');
            out.push_str(&replace_profile_level_id(params, actual));
            if line.ends_with("\r\n") {
                out.push_str("\r\n");
            } else if line.ends_with('\n') {
                out.push('\n');
            }
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Actual H.264 `profile-level-id` of the stream on this mount/track.
///
/// Sources, freshest first:
/// 1. the startup-cache snapshot (covers SPS changes after an encoder
///    restart, and a session opened before `announce_fmtp` was filled);
/// 2. `announce_fmtp`, filled from the SPS in the first keyframe by
///    [`rtflow_mount::Mount::auto_inject_fmtp`];
/// 3. the mount's static description (e.g. an RTSP ANNOUNCE with SPS/PPS).
pub(super) fn live_h264_profile_level_id(
    mount: &MountHandle,
    track_id: u8,
    static_fmtp: Option<&str>,
) -> Option<String> {
    let (receiver, startup) = mount.subscribe_with_startup();
    drop(receiver);
    if let Some(profile) = startup.iter().rev().find_map(|frame| {
        if frame.track_id != track_id || frame.codec != Codec::H264 {
            return None;
        }
        let sets = h264_parameter_sets(&frame.data);
        sps_profile_level_id(sets.sps.as_deref()?)
    }) {
        return Some(profile.to_ascii_lowercase());
    }

    if let Some(fmtp) = mount.announce_fmtp().get(&track_id)
        && let Some(profile) = fmtp_param(fmtp, "profile-level-id")
    {
        return Some(profile.to_ascii_lowercase());
    }

    static_fmtp
        .and_then(|fmtp| fmtp_param(fmtp, "profile-level-id"))
        .map(str::to_ascii_lowercase)
}

pub(super) fn mime_for(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "video/H264",
        Codec::H265 => "video/H265",
        Codec::VP8 => "video/VP8",
        Codec::VP9 => "video/VP9",
        Codec::OPUS => "audio/opus",
        Codec::PCMA => "audio/PCMA",
        Codec::G722 => "audio/G722",
        Codec::PCMU => "audio/PCMU",
        Codec::AAC => "audio/mp4a.40.2",
        Codec::MP3 | Codec::G726_16 | Codec::G726_24 | Codec::G726_32 | Codec::G726_40 => {
            "application/octet-stream"
        }
        Codec::AV1 => "video/AV1",
        Codec::JPEG => "image/JPEG",
        Codec::H263 => "video/H263",
        Codec::MPEG4 => "video/MP4V-ES",
        _ => "application/octet-stream",
    }
}

pub(super) fn kind_str(kind: RtpCodecKind) -> &'static str {
    match kind {
        RtpCodecKind::Video => "video",
        RtpCodecKind::Audio => "audio",
        _ => "unknown",
    }
}

/// Append the gathered ICE candidates to the answer SDP.
pub(super) async fn assemble_answer_sdp(
    pc_state: Arc<PcState>,
    answer: &RTCSessionDescription,
) -> String {
    let candidates = pc_state.candidates.read().await;
    append_candidates(&answer.sdp, &candidates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_only_h264_fmtp_profile_level_id() {
        let sdp = concat!(
            "v=0\r\n",
            "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n",
            "a=rtpmap:96 H264/90000\r\n",
            "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n",
            "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n",
            "a=rtpmap:111 opus/48000/2\r\n",
            "a=fmtp:111 minptime=10;useinbandfec=1\r\n",
        );
        let out = rewrite_h264_profile_level_id(sdp, "42c02a");
        assert!(out.contains(
            "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42c02a\r\n"
        ));
        assert!(!out.contains("42e01f"));
        // Non-H.264 fmtp and CRLF line endings are untouched.
        assert!(out.contains("a=fmtp:111 minptime=10;useinbandfec=1\r\n"));
        assert_eq!(out.matches("\r\n").count(), sdp.matches("\r\n").count());
    }

    #[test]
    fn rewrite_is_a_noop_without_h264() {
        let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=rtpmap:111 opus/48000/2\r\n";
        assert_eq!(rewrite_h264_profile_level_id(sdp, "42c02a"), sdp);
    }

    #[test]
    fn keeps_offered_profile_when_stream_profile_differs() {
        // A High-profile answer must not be relabelled as Baseline (or the
        // other way round); only the level byte follows the live SPS.
        let sdp = concat!(
            "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n",
            "a=rtpmap:96 H264/90000\r\n",
            "a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640c1f\r\n",
        );
        let out = rewrite_h264_profile_level_id(sdp, "42c02a");
        assert!(out.contains("profile-level-id=640c2a"));
    }

    #[test]
    fn negotiation_fmtp_stays_inside_media_engine_profiles() {
        assert_eq!(
            h264_negotiation_fmtp(Some("profile-level-id=42c02a;sprop-parameter-sets=x,y")),
            "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
        );
        assert!(h264_negotiation_fmtp(Some("profile-level-id=42001e")).contains("42001e"));
        assert!(h264_negotiation_fmtp(None).contains("42e01f"));
    }

    #[test]
    fn fmtp_param_extracts_and_ignores_prefixes() {
        let fmtp = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42c02a";
        assert_eq!(fmtp_param(fmtp, "profile-level-id"), Some("42c02a"));
        assert_eq!(fmtp_param(fmtp, "packetization-mode"), Some("1"));
        assert_eq!(fmtp_param("x-profile-level-id=1", "profile-level-id"), None);
    }
}
