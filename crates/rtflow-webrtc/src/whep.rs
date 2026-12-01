//! WHEP (WebRTC-HTTP Egress Protocol) playback.
//!
//! The browser POSTs an SDP offer; the server creates a peer connection,
//! answers with the negotiated SDP (including gathered ICE candidates),
//! and streams the mount's media as RTP (H.264 video; Opus audio when the
//! source provides it — WebRTC has no AAC/G.711, so other audio codecs
//! are skipped until transcoding exists).

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rtc::peer_connection::state::RTCIceConnectionState;
use rtc::rtp::header::EXTENSION_PROFILE_ONE_BYTE;
use rtc::rtp::header::Extension as RtpExtension;
use rtc::rtp::header::Header as RtpHeader;
use rtc::rtp::packet::Packet as RtpPacket;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use tokio::sync::RwLock;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::media_stream::{MediaStreamId, MediaStreamTrack, MediaStreamTrackId};
use webrtc::peer_connection::{
    PeerConnection, RTCIceServer, RTCIceTransportPolicy, RTCSessionDescription,
};

use super::session::{SessionRegistry, SessionState, SessionType, WebrtcSession};
use super::transport::{
    GATHER_TIMEOUT, PcHandler, PcState, build_peer_connection, sender_payload_type,
};
use rtc::rtcp::payload_feedbacks::{
    full_intra_request::FullIntraRequest, picture_loss_indication::PictureLossIndication,
};
use rtc::rtp_transceiver::rtp_sender::RTCPFeedback;
use rtc_rtcp::sender_report::SenderReport;
use rtc_rtcp::transport_feedbacks::transport_layer_nack::TransportLayerNack;
use rtflow_core::error::{Error, Result};
use rtflow_http::ResponseWriter;
use rtflow_media::Codec;
use rtflow_media::bitstream::{h264_parameter_sets, h264_profile_level_id as sps_profile_level_id};
use rtflow_mount::{MountHandle, MountRegistry};
use rtflow_rtp::Packetizer;

/// WHEP endpoint configuration.
#[derive(Clone, Debug)]
pub struct WhepConfig {
    /// ICE server URLs (STUN/TURN). Empty for LAN host-candidate only.
    pub ice_servers: Vec<String>,
    /// TURN username/credential.
    pub ice_username: String,
    pub ice_credential: String,
    /// `all` or `relay`.
    pub ice_transport_policy: String,
    /// Maximum media tracks accepted for one session.
    pub max_tracks: usize,
    /// Maximum local ICE candidates kept for the answer.
    pub max_ice_candidates: usize,
    /// Local UDP addresses to bind (e.g. `["0.0.0.0:0"]`).
    pub udp_addrs: Vec<String>,
    /// RTP packetization MTU (bytes, including headers).
    pub mtu: usize,
}

impl Default for WhepConfig {
    fn default() -> Self {
        Self {
            ice_servers: vec![],
            ice_username: String::new(),
            ice_credential: String::new(),
            ice_transport_policy: "all".into(),
            max_tracks: 2,
            max_ice_candidates: 64,
            udp_addrs: vec!["0.0.0.0:0".to_string()],
            mtu: 1200,
        }
    }
}

/// Handle a WHEP POST: browser offer → server answer (201 + SDP).
pub async fn handle_whep_post(
    req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
    body: &[u8],
    mounts: Arc<MountRegistry>,
    config: &WhepConfig,
    sessions: Arc<SessionRegistry>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    let path = req
        .path
        .trim_end_matches('/')
        .strip_prefix("/whep")
        .unwrap_or(req.path.trim_end_matches('/'))
        .to_string();
    if path.is_empty() || path == "/whep" {
        return respond_plain(writer, 400, "missing stream path").await;
    }

    let offer = std::str::from_utf8(body)
        .map_err(|_| Error::Http("WHEP: offer must be UTF-8 SDP".into()))?;
    if !offer.contains("m=") {
        return respond_plain(writer, 400, "invalid SDP offer").await;
    }
    if !req
        .header("content-type")
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/sdp"))
    {
        return respond_plain(writer, 415, "Content-Type must be application/sdp").await;
    }

    // The mount must exist and offer at least one playable track.
    let mount = mounts
        .get_handle(&path)
        .ok_or_else(|| Error::Http("WHEP: mount not found".into()))?;
    // At least one WebRTC-playable track (video, or Opus/G.711/AAC audio)
    // must exist; audio-only mounts are valid (e.g. voice intercom).
    let playable = mount.description().tracks.iter().any(|t| match t.kind {
        rtflow_media::MediaKind::Video => true,
        rtflow_media::MediaKind::Audio => {
            matches!(
                t.codec,
                Codec::Opus | Codec::Pcma | Codec::Pcmu | Codec::Aac
            )
        }
    });
    if !playable {
        return respond_plain(writer, 404, "no playable track on mount").await;
    }

    // The answer must carry the H.264 profile/level of the bitstream we are
    // about to send, not the media engine's default (Baseline 3.1). The
    // mount knows its real SPS from the first keyframe.
    let h264_profile_level = mount
        .description()
        .tracks
        .iter()
        .find(|track| track.codec == Codec::H264)
        .and_then(|track| live_h264_profile_level_id(&mount, track.id, track.fmtp.as_deref()));
    if let Some(profile) = &h264_profile_level {
        tracing::debug!(profile = %profile, "WHEP: live H.264 profile-level-id");
    }

    let session = match sessions
        .create_session(SessionType::Play, path.clone())
        .await
    {
        Ok(session) => session,
        Err(e) => return respond_plain(writer, 503, &e.to_string()).await,
    };

    // Build the peer connection with the shared handler.
    let pc_state = PcState::new_with_max(config.max_ice_candidates);
    let handler = Arc::new(PcHandler::new(pc_state.clone()));
    let ice_servers = config
        .ice_servers
        .iter()
        .map(|url| RTCIceServer {
            urls: vec![url.clone()],
            username: config.ice_username.clone(),
            credential: config.ice_credential.clone(),
        })
        .collect();
    let ice_policy = if config.ice_transport_policy.eq_ignore_ascii_case("relay") {
        RTCIceTransportPolicy::Relay
    } else {
        RTCIceTransportPolicy::All
    };
    let pc =
        build_peer_connection(config.udp_addrs.clone(), handler, ice_servers, ice_policy).await?;
    {
        let mut s = session.write().await;
        s.attach(pc.clone(), pc_state.clone());
        s.h264_profile_level_id = h264_profile_level.clone();
    }

    // Accept the browser's offer.
    let remote = RTCSessionDescription::offer(offer.to_string())
        .map_err(|e| Error::Http(format!("WHEP: invalid offer: {e}")))?;
    if let Err(e) = pc.set_remote_description(remote).await {
        let id = session.read().await.id.clone();
        sessions.remove_session(&id).await;
        return Err(Error::Http(format!("WHEP: set_remote_description: {e}")));
    }
    // webrtc 0.20 does not auto-feed remote candidates found in the SDP
    // into ICE; add them explicitly (non-trickle offers carry them inline).
    for candidate in super::transport::candidates_from_sdp(offer) {
        if let Err(e) = pc.add_ice_candidate(candidate).await {
            tracing::debug!("WHEP: add_ice_candidate failed: {e}");
        }
    }

    // Only add tracks whose codec the browser actually offered. This avoids
    // `add_track failed` for source-only codecs such as AAC/HEVC.
    let offered = offered_encodings(offer);
    let mut senders = Vec::new();
    for track in &mount.description().tracks {
        if senders.len() >= config.max_tracks {
            break;
        }
        // 是否发音频**由对端协商决定**：页面不带 audio 转接器，offer 里就没有音频
        // m-line，下面的 `offered` 判断会自然跳过，不必在这里拦。
        //
        // 为什么默认让页面不要声音：WebRTC 的播放延迟由音频抖动缓冲主导 —— G.711 是
        // 60 ms 一包，Chrome 的 NetEq 至少留 2~3 包（实测目标 152 ms），而音视频同步以
        // 音频播放时钟为基准，视频的 minPlayoutDelay 就被抬到 185 ms；画面本身只需 33 ms。
        // 用户勾选网页上的「声音」时才会加音频轨，届时延迟回到那个水平是可接受的取舍。
        // `HI_WHEP_NO_AUDIO=1` 可强制不发（排查用）。
        if track.kind == rtflow_media::MediaKind::Audio && std::env::var("HI_WHEP_NO_AUDIO").is_ok()
        {
            tracing::debug!("WHEP: HI_WHEP_NO_AUDIO 已设置，跳过音频轨");
            continue;
        }
        let (kind, codec) = match track.kind {
            rtflow_media::MediaKind::Video => (RtpCodecKind::Video, track.codec),
            rtflow_media::MediaKind::Audio
                if matches!(
                    track.codec,
                    Codec::Opus | Codec::Pcma | Codec::Pcmu | Codec::Aac
                ) =>
            {
                (RtpCodecKind::Audio, track.codec)
            }
            _ => continue,
        };
        if !matches!(
            codec,
            Codec::H264
                | Codec::H265
                | Codec::Vp8
                | Codec::Vp9
                | Codec::Opus
                | Codec::Pcma
                | Codec::Pcmu
                | Codec::Aac
        ) {
            tracing::warn!(
                ?codec,
                "WHEP: codec not supported by WebRTC, skipping track"
            );
            continue;
        }
        if !offered.contains(codec_encoding(codec).as_str()) {
            tracing::debug!(?codec, "WHEP: browser did not offer codec, skipping");
            continue;
        }
        let track_id = format!("rtflow-{}-{}", kind_str(kind), track.id);
        // Explicit SSRC so the answer carries it (a=ssrc) and the browser
        // can match inbound packets to this track. Reliable assignment is
        // preferable to reading it back from the sender mid-negotiation.
        let track_ssrc = rand_ssrc();
        let media_track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            MediaStreamId::from("rtflow-whep".to_string()),
            MediaStreamTrackId::from(track_id.clone()),
            track_id.clone(),
            kind,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(track_ssrc),
                    ..Default::default()
                },
                active: true,
                codec: RTCRtpCodec {
                    mime_type: mime_for(codec).to_string(),
                    clock_rate: track.clock_rate.max(1),
                    channels: if kind == RtpCodecKind::Audio {
                        if codec == Codec::Pcma || codec == Codec::Pcmu {
                            1
                        } else {
                            2
                        }
                    } else {
                        0
                    },
                    sdp_fmtp_line: codec_fmtp(codec, track.fmtp.as_deref()),
                    rtcp_feedback: vec![
                        RTCPFeedback {
                            typ: "nack".into(),
                            parameter: String::new(),
                        },
                        RTCPFeedback {
                            typ: "nack".into(),
                            parameter: "pli".into(),
                        },
                        RTCPFeedback {
                            typ: "ccm".into(),
                            parameter: "fir".into(),
                        },
                        RTCPFeedback {
                            typ: "goog-remb".into(),
                            parameter: String::new(),
                        },
                    ],
                },
                ..Default::default()
            }],
        )));
        match pc.add_track(media_track.clone()).await {
            Ok(sender) => senders.push((media_track, sender, kind, codec, track_ssrc, track.id)),
            Err(e) => {
                tracing::warn!("WHEP: add_track failed: {e}");
            }
        }
    }
    if senders.is_empty() {
        let _ = session.write().await.close().await;
        return respond_plain(writer, 406, "no offered WebRTC codec").await;
    }

    // Answer and wait for ICE gathering so the SDP carries candidates.
    let answer = match pc.create_answer(None).await {
        Ok(a) => a,
        Err(e) => {
            let id = session.read().await.id.clone();
            sessions.remove_session(&id).await;
            return Err(Error::Http(format!("WHEP: create_answer: {e}")));
        }
    };
    if let Err(e) = pc.set_local_description(answer.clone()).await {
        let id = session.read().await.id.clone();
        sessions.remove_session(&id).await;
        return Err(Error::Http(format!("WHEP: set_local_description: {e}")));
    }

    tokio::time::timeout(GATHER_TIMEOUT, pc_state.gather_done.notified())
        .await
        .ok();
    let answer_sdp = assemble_answer_sdp(pc_state.clone(), &answer).await;
    // Keep the answer truthful to the bitstream (RFC 6184 allows a different
    // level; the offered profile is kept when the stream uses another one).
    let mut answer_sdp = match &h264_profile_level {
        Some(profile) => rewrite_h264_profile_level_id(&answer_sdp, profile),
        None => answer_sdp,
    };
    // playout-delay：摄像头预览要求低延迟，`min=max=0` 让浏览器「收到就播」，
    // 不让抖动缓冲随着时间越积越多（连续预览 600 s 涨到 250 ms 的根因在接收端）。
    // **默认不启用**：手工往 RTP 头里塞扩展会被浏览器判成畸形包，
    // 表现是「WHEP 协商成功但没有视频轨」（实测）。要试验时用环境变量打开：
    //   HI_WHEP_PLAYOUT_DELAY=1  →  answer 里声明扩展并给每包挂 min=max=0
    let playout_ext = if std::env::var("HI_WHEP_PLAYOUT_DELAY").is_ok() {
        offer_playout_delay_id(offer)
    } else {
        None
    };
    if let Some(id) = playout_ext {
        answer_sdp = add_playout_delay_extmap(&answer_sdp, id);
    }

    // Start the play pipeline: mount → packetizer → RTP sender.
    for (track, sender, kind, codec, ssrc, track_id) in &senders {
        let Some(pt) = sender_payload_type(sender, mime_for(*codec)).await else {
            tracing::warn!("WHEP: sender has no negotiated payload type");
            continue;
        };

        spawn_play_task(
            &session,
            pc.clone(),
            pc_state.clone(),
            mounts.clone(),
            path.clone(),
            *kind,
            *codec,
            pt,
            Some(*ssrc),
            track.clone(),
            config.mtu,
            *track_id,
            playout_ext,
        )
        .await;
    }

    // Touch the session and answer.
    {
        let mut s = session.write().await;
        s.touch();
    }
    let mut writer = writer;
    let answer_len = answer_sdp.len().to_string();
    let ice_link = config
        .ice_servers
        .iter()
        .map(|url| format!("<{url}>; rel=\"ice-server\""))
        .collect::<Vec<_>>()
        .join(", ");
    writer
        .write_headers(
            201,
            &[
                (
                    "Location",
                    &format!("/whep{}/{}", path, session.read().await.id),
                ),
                ("Access-Control-Expose-Headers", "Location, ETag, Link"),
                ("Access-Control-Allow-Origin", "*"),
                ("ETag", &format!("\"{}\"", session.read().await.id)),
                ("Cache-Control", "no-store"),
                ("Content-Type", "application/sdp"),
                ("Content-Length", &answer_len),
                ("Link", &ice_link),
            ],
        )
        .await?;
    tracing::info!(mount = %path, "WHEP session established");
    writer.write_raw(answer_sdp.as_bytes()).await?;
    writer.flush().await?;
    Ok(writer)
}

/// Random 32-bit SSRC for a sent track (RFC 3550: chosen uniformly so
/// collisions are unlikely in a single session).
fn rand_ssrc() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    // SplitMix64-style mixing for a decent spread without a rand dep.
    let mut z = u64::from(seed).wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    (z ^ (z >> 31)) as u32 & 0x7fff_ffff
}

/// MIME type for a WebRTC-capable codec (H.264/H.265/VP8/VP9, Opus,
/// G.711 PCMA/PCMU, AAC-LC).
fn offered_encodings(sdp: &str) -> HashSet<String> {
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

fn codec_encoding(codec: Codec) -> String {
    match codec {
        Codec::H264 => "H264".into(),
        Codec::H265 => "H265".into(),
        Codec::Vp8 => "VP8".into(),
        Codec::Vp9 => "VP9".into(),
        Codec::Opus => "OPUS".into(),
        Codec::Pcma => "PCMA".into(),
        Codec::Pcmu => "PCMU".into(),
        Codec::Aac => "MP4A.40.2".into(),
        Codec::Av1 => "AV1".into(),
        _ => String::new(),
    }
}

fn codec_fmtp(codec: Codec, source_fmtp: Option<&str>) -> String {
    match codec {
        Codec::H264 => h264_negotiation_fmtp(source_fmtp),
        Codec::Opus => "minptime=10;useinbandfec=1".to_string(),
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
    let mut out = String::with_capacity(fmtp.len() + 8);
    let mut rest = fmtp;
    while let Some(at) = rest.find(KEY) {
        // Only replace a whole parameter name (guards against a future
        // `x-profile-level-id=` style key).
        let boundary =
            at == 0 || rest.as_bytes()[at - 1] == b';' || rest.as_bytes()[at - 1] == b' ';
        if !boundary {
            out.push_str(&rest[..at + KEY.len()]);
            rest = &rest[at + KEY.len()..];
            continue;
        }
        let after = &rest[at + KEY.len()..];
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

/// Playout delay 扩展（webrtc.org 实验扩展，SDP: a=extmap:<id> playout-delay）。
///
/// 语义：**发送方**告诉接收方「这一帧最早/最晚应当在多久之后渲染」。接收方的抖动
/// 缓冲把它当作上下界：`min=max=0` 就是「收到就尽快播，不要做平滑」。
///
/// 摄像头预览是交互式场景，可以用它把浏览器侧不断上涨的缓冲钉住 —— 实测连续预览
/// 600 s 后延迟涨到约 250 ms，而服务端时间戳是稳的（180 s 实测只差 40 ms 固定相位），
/// 说明涨的是浏览器侧。
///
/// 报文格式（one-byte 扩展，len=2，共 3 字节）：MIN 12 bit + MAX 12 bit，单位 10 ms。
const PLAYOUT_DELAY_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";

/// 从 offer 里找 playout-delay 的 extmap id（浏览器只认它自己 offer 过的 id）。
fn offer_playout_delay_id(offer: &str) -> Option<u8> {
    for line in offer.lines() {
        let line = line.trim_end_matches('\r');
        let Some(rest) = line.strip_prefix("a=extmap:") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let id_part = parts.next()?.split('/').next()?;
        if parts.next()?.trim() == PLAYOUT_DELAY_URI {
            return id_part.trim().parse::<u8>().ok();
        }
    }
    None
}

/// 把 playout-delay 的 extmap 加进 answer：插在 `m=video` 行之后（SDP 里
/// extmap 的位置不限，只要在该 media 段内即可）。
fn add_playout_delay_extmap(answer: &str, id: u8) -> String {
    if answer.contains(PLAYOUT_DELAY_URI) {
        return answer.to_owned();
    }
    let line = format!("a=extmap:{id} {PLAYOUT_DELAY_URI}");
    let mut out = String::with_capacity(answer.len() + line.len() + 2);
    let mut inserted = false;
    for raw in answer.split_inclusive('\n') {
        out.push_str(raw);
        if !inserted && raw.trim_end_matches(['\r', '\n']).starts_with("m=video") {
            out.push_str(&line);
            out.push('\n');
            inserted = true;
        }
    }
    out
}

/// 4 位最小/最大延迟 → 3 字节扩展载荷（单位 10 ms，各 12 bit）。
fn playout_delay_payload(min_ms: u16, max_ms: u16) -> bytes::Bytes {
    let min = (min_ms / 10).min(0x0FFF) as u32;
    let max = (max_ms / 10).min(0x0FFF) as u32;
    let v: u32 = (min << 12) | max;
    bytes::Bytes::copy_from_slice(&v.to_be_bytes()[1..])
}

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
fn rewrite_h264_profile_level_id(sdp: &str, actual: &str) -> String {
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
fn live_h264_profile_level_id(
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

fn mime_for(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "video/H264",
        Codec::H265 => "video/H265",
        Codec::Vp8 => "video/VP8",
        Codec::Vp9 => "video/VP9",
        Codec::Opus => "audio/opus",
        Codec::Pcma => "audio/PCMA",
        Codec::Pcmu => "audio/PCMU",
        Codec::Aac => "audio/mp4a.40.2",
        Codec::Mp3 | Codec::G726_16 | Codec::G726_24 | Codec::G726_32 | Codec::G726_40 => {
            "application/octet-stream"
        }
        Codec::Av1 => "video/AV1",
        Codec::Jpeg => "image/JPEG",
        Codec::H263 => "video/H263",
        Codec::Mpeg4 => "video/MP4V-ES",
        _ => "application/octet-stream",
    }
}

fn kind_str(kind: RtpCodecKind) -> &'static str {
    match kind {
        RtpCodecKind::Video => "video",
        RtpCodecKind::Audio => "audio",
        _ => "unknown",
    }
}

/// Append the gathered ICE candidates to the answer SDP.
async fn assemble_answer_sdp(pc_state: Arc<PcState>, answer: &RTCSessionDescription) -> String {
    let candidates = pc_state.candidates.read().await;
    super::transport::append_candidates(&answer.sdp, &candidates)
}

fn ntp_now() -> u64 {
    const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs().saturating_add(NTP_EPOCH_OFFSET);
    let fraction = (u64::from(now.subsec_nanos()) << 32) / 1_000_000_000;
    (seconds << 32) | fraction
}

/// Keep only a short, keyframe-aligned startup window. Replaying a full
/// cached GOP would add its whole duration to the first displayed frame.
fn trim_startup(frames: &mut Vec<Arc<rtflow_media::AccessUnit>>, codec: Codec, max: Duration) {
    let Some(last) = frames.iter().rfind(|frame| frame.codec == codec) else {
        return;
    };
    let cutoff = last.pts.saturating_sub(max);
    let Some(position) = frames
        .iter()
        .position(|frame| frame.codec == codec && frame.is_keyframe && frame.pts >= cutoff)
    else {
        frames.clear();
        return;
    };
    frames.drain(..position);
}

/// The play loop: subscribe to the mount, packetize access units and
/// write them to the RTP sender. H.264/H.265/VP8/VP9 Annex-B frames are
/// converted by the shared packetizer; RTP timestamps come from the
/// access unit's RTP clock (90 kHz video / 48 kHz Opus).
#[allow(clippy::too_many_arguments)]
async fn spawn_play_task(
    session: &Arc<RwLock<WebrtcSession>>,
    pc: Arc<dyn PeerConnection>,
    // ICE 状态：**没连上之前不要往 track 写 RTP**。写了会触发对端地址还是占位符
    // （`127.0.0.1:65535`），底层 SRTP 每个包打一条 `local_srtp_context is not set yet`
    // 的 WARN —— 一个观众就能把日志刷满。
    pc_state: Arc<PcState>,
    mounts: Arc<MountRegistry>,
    mount_path: String,
    _kind: RtpCodecKind,
    codec: Codec,
    payload_type: u8,
    ssrc: Option<u32>,
    track: Arc<TrackLocalStaticRTP>,
    mtu: usize,
    track_id: u8,
    // playout-delay 扩展 id（浏览器 offer 过才有）；Some 时每个 RTP 包都带
    // 「尽早渲染」的提示，把接收端抖动缓冲钉在低位。
    playout_ext: Option<u8>,
) {
    let cancel = session.read().await.cancel.clone();
    let ssrc_value = ssrc.unwrap_or(0);

    let task_session = session.clone();
    let task = tokio::spawn(async move {
        let mut publisher = None;
        let (mut rx, mut startup) = match mounts.get_handle(&mount_path) {
            Some(mount) => {
                let (rx, startup) = mount.subscribe_with_startup();
                if let Ok(handle) = mount.publisher() {
                    handle.request_keyframe(track_id);
                    publisher = Some(handle);
                }
                (rx, startup)
            }
            None => {
                tracing::error!("WHEP: mount vanished: {mount_path}");
                return;
            }
        };
        let mut packetizer = match Packetizer::new(codec, payload_type, ssrc_value, mtu) {
            Ok(p) => p,
            Err(e) => {
                tracing::error!("WHEP: packetizer init failed: {e}");
                return;
            }
        };
        let mut last_keyframe_request = Instant::now();
        if matches!(
            codec,
            rtflow_media::Codec::H264
                | rtflow_media::Codec::H265
                | rtflow_media::Codec::Vp8
                | rtflow_media::Codec::Vp9
                | rtflow_media::Codec::Av1
        ) {
            // 起播**默认不回放缓存的旧帧**（对齐 C 版）：
            // 之前回放最近 150 ms 的 startup 帧，客户端会把这 150 ms 当积压播出去，
            // WebRTC 预览因此比 C 版多约 100 ms 延时。现在默认 0（只请求 IDR 后从当前帧开始），
            // 需要时用 HI_IPC_WHEP_STARTUP_MS 调回。
            let startup_ms: u64 = std::env::var("HI_IPC_WHEP_STARTUP_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            trim_startup(&mut startup, codec, Duration::from_millis(startup_ms));
        }
        let mut startup_iter = startup.into_iter();
        let mut sent_packets: VecDeque<RtpPacket> = VecDeque::new();
        let mut last_sr = Instant::now();
        let mut last_rtp_timestamp = 0u32;
        let mut packet_count = 0u32;
        let mut octet_count = 0u32;
        // 发送节奏（pacing）：一帧的 NAL 包原来是**连续瞬间打出去**的，浏览器把这
        // 种突发当成抖动，jitter buffer 逐秒抬高（实测 600 s 后 250 ms）。这里把一帧
        // 的包按帧间隔均摊发送，到达节奏接近恒定码率，浏览器的缓冲就不再增长。
        // 帧间隔用相邻两帧 PTS 差估计；拿不到时用 33 ms（30 fps）。
        let mut last_pts: Option<Duration> = None;
        let mut frame_interval = Duration::from_millis(33);
        // playout-delay 扩展：值在整个会话里不变，预先构好，每包直接挂上。
        // min=max=0 → 接收方「收到就尽早渲染」，不做缓冲平滑（见 PLAYOUT_DELAY_URI）。
        // 发送节流默认关闭（见下面的注释：摊开会造成只进不出的积压）。
        let pacing = std::env::var("HI_WHEP_PACING").is_ok();
        let playout_extension: Option<RtpExtension> = playout_ext.map(|id| RtpExtension {
            id,
            payload: playout_delay_payload(0, 0),
        });
        let mut awaiting_key = codec == rtflow_media::Codec::H264
            || codec == rtflow_media::Codec::H265
            || codec == rtflow_media::Codec::Vp8
            || codec == rtflow_media::Codec::Vp9
            || codec == rtflow_media::Codec::Av1;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                event = track.poll() => {
                    let Some(TrackLocalEvent::OnRtcpPacket(packets)) = event else {
                        break;
                    };
                    for packet in &packets {
                        if let Some(nack) = packet
                            .as_any()
                            .downcast_ref::<TransportLayerNack>()
                        {
                            for pair in &nack.nacks {
                                for sequence in pair.packet_list() {
                                    if let Some(rtp) = sent_packets
                                        .iter()
                                        .find(|rtp| rtp.header.sequence_number == sequence)
                                    {
                                        let _ = track.write_rtp(rtp.clone()).await;
                                    }
                                }
                            }
                        }
                    }
                    let wants_keyframe = packets.iter().any(|packet| {
                        packet.as_any().downcast_ref::<PictureLossIndication>().is_some()
                            || packet.as_any().downcast_ref::<FullIntraRequest>().is_some()
                    });
                    if wants_keyframe
                        && last_keyframe_request.elapsed() >= Duration::from_millis(500)
                    {
                        if let Some(publisher) = &publisher {
                            publisher.request_keyframe(track_id);
                        }
                        last_keyframe_request = Instant::now();
                    }
                }
                frame = async {
                    if let Some(unit) = startup_iter.next() {
                        Ok(unit)
                    } else {
                        rx.recv().await
                    }
                } => {
                    let unit = match frame {
                        Ok(unit) => unit,
                        Err(rtflow_mount::FrameRecvError::Lagged(count)) => {
                            tracing::debug!(count, "WHEP lagged; waiting for a keyframe");
                            awaiting_key = true;
                            if let Some(mount) = mounts.get_handle(&mount_path)
                                && let Ok(publisher) = mount.publisher()
                            {
                                publisher.request_keyframe(track_id);
                            }
                            continue;
                        }
                        Err(rtflow_mount::FrameRecvError::Closed) => break,
                    };

                    if unit.codec != codec {
                        continue;
                    }
                    if awaiting_key && unit.kind() == rtflow_media::MediaKind::Video {
                        if !unit.is_keyframe {
                            continue;
                        }
                        awaiting_key = false;
                    }
                    let packets = match packetizer.packetize(&unit) {
                        Ok(pkts) => pkts,
                        Err(e) => {
                            tracing::debug!("WHEP: packetize error: {e}");
                            continue;
                        }
                    };
                    // **ICE 没连上就不要写 RTP**：对端地址还是 127.0.0.1:65535，
                    // SRTP 上下文还没建好，底层每个包都会打一条 WARN（实测能把日志刷满）。
                    if !matches!(
                        *pc_state.ice_state.read().await,
                        RTCIceConnectionState::Connected | RTCIceConnectionState::Completed
                    ) {
                        continue;
                    }
                    // 估计帧间隔（只接受 5~200 ms 的差值，异常值忽略）
                    if let Some(prev) = last_pts {
                        let d = unit.pts.saturating_sub(prev);
                        if d >= Duration::from_millis(5) && d <= Duration::from_millis(200) {
                            frame_interval = d;
                        }
                    }
                    last_pts = Some(unit.pts);
                    let frame_started = Instant::now();
                    let n_packets = packets.len().max(1);
                    for (idx, p) in packets.into_iter().enumerate() {
                        // 均摊：第 idx 个包应在一帧间隔的 idx/n 处发出。
                        // 只等「还差多少」，已经落后就不补偿（避免追帧造成新的突发）。
                        // **默认不 pace**：均匀摊开会把每帧的发送时间拉到接近一个帧间隔，
                        // 消费速度和产出一模一样甚至更慢，队列只进不出 —— 浏览器
                        // jitterBufferDelay 会一路涨到秒级（实测 2 s+）。原样立即发送反而
                        // 不会累积。留着代码是因为限速场景可能有用，但要显式开。
                        if pacing {
                            let target = frame_started
                                + frame_interval.mul_f64(idx as f64 / n_packets as f64);
                            let now = Instant::now();
                            if target > now {
                                tokio::time::sleep(target - now).await;
                            }
                        }
                        last_rtp_timestamp = p.header.timestamp;
                        packet_count = packet_count.saturating_add(1);
                        octet_count = octet_count.saturating_add(p.payload.len() as u32);
                        let rtp = RtpPacket {
                            header: RtpHeader {
                                version: 2,
                                marker: p.header.marker,
                                payload_type: p.header.payload_type,
                                sequence_number: p.header.sequence,
                                timestamp: p.header.timestamp,
                                ssrc: p.header.ssrc,
                                // playout-delay：告诉浏览器这一帧应当尽快渲染
                                extension: playout_extension.is_some(),
                                extension_profile: if playout_extension.is_some() {
                                    EXTENSION_PROFILE_ONE_BYTE
                                } else {
                                    0
                                },
                                extensions: playout_extension.clone().into_iter().collect(),
                                ..Default::default()
                            },
                            payload: p.payload,
                        };
                        sent_packets.push_back(rtp.clone());
                        if sent_packets.len() > 256 {
                            sent_packets.pop_front();
                        }
                        // 出口码率统计（SRTP 之后真正写出的字节）。
                        rtflow_security::guard::global()
                            .note_egress(rtp.payload.len() as u64 + 12);
                        if track.write_rtp(rtp).await.is_err() {
                            break;
                        }
                    }
                    if last_sr.elapsed() >= Duration::from_secs(1) {
                        let sr = SenderReport {
                            ssrc: ssrc_value,
                            ntp_time: ntp_now(),
                            rtp_time: last_rtp_timestamp,
                            packet_count,
                            octet_count,
                            ..Default::default()
                        };
                        let _ = track.write_rtcp(vec![Box::new(sr)]).await;
                        last_sr = Instant::now();
                    }
                }
            }
        }
        tracing::debug!("WHEP: play task ended ({mount_path})");
        // The media pipeline ended: mark the session closed so the idle
        // sweep reclaims its peer connection and UDP socket.
        if let Ok(mut s) = task_session.try_write() {
            s.state = SessionState::Closed;
        }
        let _ = pc;
    });
    session.write().await.spawn_media_task(task);
}

/// Handle WHEP PATCH: add trickled ICE candidates to a session.
pub async fn handle_whep_patch(
    req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
    body: &[u8],
    sessions: Arc<SessionRegistry>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    let Some(id) = session_id_from_path(&req.path) else {
        return respond_plain(writer, 400, "missing session id").await;
    };
    if let Some(expected) = req.header("if-match")
        && expected.trim_matches('"') != id
    {
        return respond_plain(writer, 412, "etag mismatch").await;
    }
    let Some(session) = sessions.get_session(&id).await else {
        return respond_plain(writer, 404, "session not found").await;
    };
    let (pc, pc_state, h264_profile_level) = {
        let s = session.read().await;
        let Some(pc) = s.pc.clone() else {
            return respond_plain(writer, 409, "session has no peer connection").await;
        };
        (pc, s.pc_state.clone(), s.h264_profile_level_id.clone())
    };
    let text = String::from_utf8_lossy(body);
    if text.contains("\r\nm=") || text.contains("\nm=") {
        let remote = RTCSessionDescription::offer(text.to_string())
            .map_err(|e| Error::Http(format!("WHEP: PATCH invalid offer: {e}")))?;
        if let Err(e) = pc.set_remote_description(remote).await {
            return respond_plain(writer, 400, &format!("set_remote_description: {e}")).await;
        }
        for candidate in super::transport::candidates_from_sdp(&text) {
            let _ = pc.add_ice_candidate(candidate).await;
        }
        let answer = match pc.create_answer(None).await {
            Ok(answer) => answer,
            Err(e) => return respond_plain(writer, 500, &format!("create_answer: {e}")).await,
        };
        if let Err(e) = pc.set_local_description(answer.clone()).await {
            return respond_plain(writer, 500, &format!("set_local_description: {e}")).await;
        }
        if let Some(pc_state) = &pc_state {
            tokio::time::timeout(GATHER_TIMEOUT, pc_state.gather_done.notified())
                .await
                .ok();
        }
        let sdp = match &pc_state {
            Some(pc_state) => {
                let candidates = pc_state.candidates.read().await;
                super::transport::append_candidates(&answer.sdp, &candidates)
            }
            None => answer.sdp,
        };
        let sdp = match &h264_profile_level {
            Some(profile) => rewrite_h264_profile_level_id(&sdp, profile),
            None => sdp,
        };
        let length = sdp.len().to_string();
        session.write().await.touch();
        let mut writer = writer;
        writer
            .write_headers(
                200,
                &[
                    ("Content-Type", "application/sdp"),
                    ("Content-Length", &length),
                    ("Access-Control-Allow-Origin", "*"),
                    ("Cache-Control", "no-store"),
                ],
            )
            .await?;
        writer.write_raw(sdp.as_bytes()).await?;
        writer.flush().await?;
        return Ok(writer);
    }
    for candidate in super::transport::candidates_from_sdp(&text) {
        if let Err(e) = pc.add_ice_candidate(candidate).await {
            tracing::debug!("WHEP: PATCH add_ice_candidate failed: {e}");
        }
    }
    session.write().await.touch();
    let mut writer = writer;
    writer
        .write_headers(
            204,
            &[
                ("Access-Control-Allow-Origin", "*"),
                ("Content-Length", "0"),
                ("Cache-Control", "no-store"),
            ],
        )
        .await?;
    Ok(writer)
}

/// Handle WHEP DELETE: release the session.
pub async fn handle_whep_delete(
    req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
    sessions: Arc<SessionRegistry>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    if let Some(id) = session_id_from_path(&req.path) {
        if let Some(expected) = req.header("if-match")
            && expected.trim_matches('"') != id
        {
            return respond_plain(writer, 412, "etag mismatch").await;
        }
        sessions.remove_session(&id).await;
    }
    let mut writer = writer;
    writer.write_body(200, "text/plain", b"ok").await?;
    Ok(writer)
}

/// Handle WHEP OPTIONS (CORS preflight).
pub async fn handle_whep_options(
    _req: &rtflow_http::HttpRequest,
    writer: ResponseWriter<rtflow_http::ConnWriter>,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    let mut writer = writer;
    writer
        .write_headers(
            204,
            &[
                ("Access-Control-Allow-Origin", "*"),
                (
                    "Access-Control-Allow-Methods",
                    "POST, PATCH, DELETE, OPTIONS",
                ),
                (
                    "Access-Control-Allow-Headers",
                    "Content-Type, If-Match, Authorization",
                ),
                ("Access-Control-Expose-Headers", "Location, ETag, Link"),
                ("Access-Control-Max-Age", "86400"),
                ("Content-Length", "0"),
            ],
        )
        .await?;
    Ok(writer)
}

fn session_id_from_path(path: &str) -> Option<String> {
    path.rsplit('/')
        .next()
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

async fn respond_plain(
    mut writer: ResponseWriter<rtflow_http::ConnWriter>,
    status: u16,
    msg: &str,
) -> Result<ResponseWriter<rtflow_http::ConnWriter>> {
    writer
        .write_body(status, "text/plain", msg.as_bytes())
        .await?;
    Ok(writer)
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
#[cfg(test)]
mod playout_delay_tests {
    use super::*;

    const OFFER: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=extmap:1 urn:ietf:params:rtp-hdrext:sdes:mid\r\na=extmap:5 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\na=sendrecv\r\n";

    #[test]
    fn finds_offered_playout_delay_id() {
        assert_eq!(offer_playout_delay_id(OFFER), Some(5));
    }

    #[test]
    fn missing_when_peer_did_not_offer() {
        let offer = OFFER.replace(
            "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay",
            "urn:other",
        );
        assert_eq!(offer_playout_delay_id(&offer), None);
    }

    #[test]
    fn answer_gets_extmap_once() {
        let answer = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=sendonly\r\n";
        let with = add_playout_delay_extmap(answer, 5);
        assert!(
            with.contains("a=extmap:5 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay")
        );
        // 幂等：重复调用不会插两次
        let twice = add_playout_delay_extmap(&with, 5);
        assert_eq!(twice.matches("playout-delay").count(), 1);
    }

    #[test]
    fn payload_encodes_min_max_in_10ms_units() {
        // min=0,max=0 → 全 0
        assert_eq!(&playout_delay_payload(0, 0)[..], &[0, 0, 0]);
        // min=100ms(=10) → 高 12 位, max=400ms(=40) → 低 12 位: 0xA028
        assert_eq!(&playout_delay_payload(100, 400)[..], &[0x00, 0xA0, 0x28]);
    }
}
