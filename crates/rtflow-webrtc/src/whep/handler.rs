//! WHEP POST：浏览器 offer → 媒体引擎协商 → answer SDP（201）。

use std::sync::Arc;

use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodingParameters, RTCRtpEncodingParameters, RtpCodecKind,
};
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::{MediaStreamId, MediaStreamTrack, MediaStreamTrackId};
use webrtc::peer_connection::{RTCIceServer, RTCIceTransportPolicy, RTCSessionDescription};

use crate::session::{SessionRegistry, SessionType};
use crate::transport::{
    GATHER_TIMEOUT, PcHandler, PcState, build_peer_connection, sender_payload_type,
};
use rtflow_core::error::{Error, Result};
use rtflow_http::ResponseWriter;
use rtflow_media::Codec;
use rtflow_mount::MountRegistry;

use super::WhepConfig;
use super::media::{SUBTITLE_CHANNEL_LABEL, rand_ssrc, spawn_play_task, spawn_subtitle_cue_task};
use super::respond_plain;
use super::sdp::{
    assemble_answer_sdp, codec_encoding, codec_fmtp, kind_str, live_h264_profile_level_id,
    mime_for, offered_encodings, rewrite_h264_profile_level_id,
};

/// Tracks forming one simulcast group for `track`: all tracks sharing
/// its `simulcast_id` when that yields more than one video track with
/// the same codec; otherwise just the track itself.
fn simulcast_members<'a>(
    tracks: &'a [rtflow_media::TrackDescription],
    track: &'a rtflow_media::TrackDescription,
) -> Vec<&'a rtflow_media::TrackDescription> {
    let Some(group_id) = &track.simulcast_id else {
        return vec![track];
    };
    if track.kind != rtflow_media::MediaKind::Video {
        return vec![track];
    }
    let members: Vec<_> = tracks
        .iter()
        .filter(|t| t.simulcast_id.as_deref() == Some(group_id.as_ref()))
        .collect();
    if members.len() > 1
        && members
            .iter()
            .all(|t| t.kind == track.kind && t.codec == track.codec)
    {
        members
    } else {
        vec![track]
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

    // 任何失败都必须回状态码：handler 返回 Err 时 HTTP 层一个字节都不写就断连，
    // 客户端只看到"空响应"（浏览器报 ERR_EMPTY_RESPONSE），连"是不是 404"都判断不了。
    let offer = match std::str::from_utf8(body) {
        Ok(v) => v,
        Err(_) => return respond_plain(writer, 400, "offer must be UTF-8 SDP").await,
    };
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
    let Some(mount) = mounts.get_handle(&path) else {
        // 挂载点不存在 → 404（网页端靠这个状态码回退到抓图预览）
        return respond_plain(writer, 404, "mount not found").await;
    };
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
        _ => false,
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
    let data_channels = session.read().await.data_channels.clone();
    let handler = Arc::new(PcHandler::with_data_channels(
        pc_state.clone(),
        data_channels.clone(),
    ));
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
    let send_buffer_limit = sessions.data_channel_config().send_buffer_limit;
    let pc = build_peer_connection(
        config.udp_addrs.clone(),
        handler,
        ice_servers,
        ice_policy,
        send_buffer_limit,
    )
    .await?;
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
    for candidate in crate::transport::candidates_from_sdp(offer) {
        if let Err(e) = pc.add_ice_candidate(candidate).await {
            tracing::debug!("WHEP: add_ice_candidate failed: {e}");
        }
    }
    data_channels.create_server_channels(&pc, offer).await;
    // 有字幕轨时额外建一条服务端字幕数据通道，cue 经独立任务以
    // JSON {start_ms,end_ms,text} 推送给播放器渲染。
    let has_subtitles = mount
        .description()
        .tracks
        .iter()
        .any(|track| track.kind == rtflow_media::MediaKind::Subtitle);
    if has_subtitles && crate::data_channel::offer_has_data_channel(offer) {
        let spec = crate::data_channel::DataChannelSpec::new(SUBTITLE_CHANNEL_LABEL)
            .with_protocol("rtflow-subtitles");
        match data_channels.create_local_channel(&pc, &spec).await {
            Ok(_) => {
                let cancel = session.read().await.cancel.clone();
                spawn_subtitle_cue_task(
                    mounts.clone(),
                    path.clone(),
                    data_channels.clone(),
                    cancel,
                );
            }
            Err(error) => {
                tracing::warn!(%error, "WHEP: subtitle data channel failed");
            }
        }
    }

    /// offer 里是否有「只发不收」的音频段（语音对讲：浏览器 sendonly，我们要 recvonly 接住）。
    // SDP 的方向默认是 sendrecv（RFC 4566）：没有方向行等于双方都收发。
    // 所以「浏览器会在发音频」的判定是：该音频段**不是** recvonly / inactive。
    // 只认显式 a=sendonly 会漏判（Chrome 常用 sendrecv 或缺省），漏判就会走进
    // 「给浏览器发音频」的老路径 —— 实测 remote-outbound-rtp 有 741 个 PCMA 包。
    fn offer_sends_audio(offer: &str) -> bool {
        let mut in_audio = false;
        let mut sends = false;
        for line in offer.lines() {
            let line = line.trim_end_matches('\r');
            if line.starts_with("m=") {
                in_audio = line.starts_with("m=audio");
                if in_audio {
                    sends = true;
                }
                continue;
            }
            if !in_audio {
                continue;
            }
            if line == "a=recvonly" || line == "a=inactive" {
                sends = false;
            } else if line == "a=sendonly" || line == "a=sendrecv" {
                sends = true;
            }
        }
        sends
    }

    // Only add tracks whose codec the browser actually offered. This avoids
    // `add_track failed` for source-only codecs such as AAC/HEVC.
    let offered = offered_encodings(offer);
    // 对讲：浏览器 offer 里有 sendonly/sendrecv 音频段时，加一条 recvonly 音频转接器，
    // 引擎就会答 recvonly；RTP 到达后走 on_track → talkback 解码 → AO。
    // 诊断：把 offer 里音频段的方向打出来 —— 检测不到 talkback 时要能看出为什么。
    {
        let mut in_audio = false;
        for line in offer.lines() {
            let l = line.trim_end_matches('\r');
            if l.starts_with("m=") {
                in_audio = l.starts_with("m=audio");
                if in_audio {
                    tracing::debug!("WHEP offer: {l}");
                }
                continue;
            }
            if in_audio
                && (l.starts_with("a=sendonly")
                    || l.starts_with("a=recvonly")
                    || l.starts_with("a=sendrecv")
                    || l.starts_with("a=inactive"))
            {
                tracing::debug!("WHEP offer: {l}");
            }
        }
    }
    tracing::info!(
        "WHEP talkback={} sink={}",
        offer_sends_audio(offer),
        crate::talkback::has_sink()
    );
    let talkback = offer_sends_audio(offer) && crate::talkback::has_sink();
    // 注意：音频转接器**必须加在视频之后**（见下面的 senders 循环之后），
    // 否则 answer 的 m-line 顺序会变成 audio 在 video 前，与浏览器 offer 对不上，
    // 实测后果是「WHEP 协商成功但没有收到视频轨」。
    let mut senders = Vec::new();
    let description = mount.description();
    let mut done_simulcast: std::collections::HashSet<std::sync::Arc<str>> =
        std::collections::HashSet::new();
    for track in &description.tracks {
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
        // 注：对讲时仍然挂上 mount 的音频轨 —— 它让引擎建立 sendrecv 的音频转接器，
        // 浏览器的麦克风音频因此能通过 on_track 到达（实测不挂音频轨时收不到上行音频）。
        // 代价是这条连接会同时收服务端音频（音频播放时钟会把视频 playout 抬高），
        // 这是「要看画面又要说话」时的取舍，见 docs/lessons.md。
        // 对讲模式下**不挂** mount 的音频发送轨：浏览器 offer 里音频是 sendonly，
        // 按 RFC 3264 answer 必须是 recvonly；若我们仍挂发送轨，answer 会变成 sendonly，
        // 浏览器直接报「Incompatible receive direction」拒绝整个 answer。
        if talkback && track.kind == rtflow_media::MediaKind::Audio {
            continue;
        }
        // AAC is for RTSP/recording. Browser WebRTC audio only negotiates
        // Opus/PCMA/PCMU; adding an AAC track here makes Chrome either reject
        // the answer or leave the preview without a usable video/audio pair.
        // C's whep_pick_audio() has the same guard; keep both sides aligned.
        if track.kind == rtflow_media::MediaKind::Audio && track.codec == Codec::Aac {
            tracing::debug!("WHEP: AAC 音频轨浏览器不支持，跳过（仅视频）");
            continue;
        }
        let (kind, codec) = match track.kind {
            rtflow_media::MediaKind::Video => (RtpCodecKind::Video, track.codec),
            rtflow_media::MediaKind::Audio
                if matches!(
                    track.codec,
                    Codec::Opus | Codec::Pcma | Codec::Pcmu | Codec::Aac | Codec::G722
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
                | Codec::Av1
                | Codec::Opus
                | Codec::Pcma
                | Codec::Pcmu
                | Codec::G722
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
        // Simulcast layers go out as one transceiver with one encoding
        // (SSRC + RID) per layer; the browser picks a layer itself. The
        // group is created when its first layer is reached and every
        // layer gets its own play task feeding the shared sender.
        let members = simulcast_members(&description.tracks, track);
        if members.len() > 1
            && let Some(group_id) = &track.simulcast_id
            && !done_simulcast.insert(group_id.clone())
        {
            continue;
        }
        let track_id = format!("rtflow-{}-{}", kind_str(kind), track.id);
        let mut layer_meta: Vec<(u32, Option<String>)> = Vec::with_capacity(members.len());
        let mut encodings = Vec::with_capacity(members.len());
        for (index, member) in members.iter().enumerate() {
            let layer_ssrc = rand_ssrc();
            let layer_rid = if members.len() > 1 {
                Some(format!("l{index}"))
            } else {
                None
            };
            // Explicit SSRC so the answer carries it (a=ssrc) and the browser
            // can match inbound packets to this layer. Reliable assignment
            // is preferable to reading it back from the sender mid-negotiation.
            encodings.push(RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(layer_ssrc),
                    rid: layer_rid.clone().unwrap_or_default(),
                    ..Default::default()
                },
                active: true,
                codec: RTCRtpCodec {
                    mime_type: mime_for(codec).to_string(),
                    clock_rate: member.clock_rate.max(1),
                    channels: if kind == RtpCodecKind::Audio {
                        if codec == Codec::Pcma || codec == Codec::Pcmu {
                            1
                        } else {
                            2
                        }
                    } else {
                        0
                    },
                    sdp_fmtp_line: codec_fmtp(codec, member.fmtp.as_deref()),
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
                    ],
                },
                ..Default::default()
            });
            layer_meta.push((layer_ssrc, layer_rid));
        }
        let media_track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            MediaStreamId::from("rtflow-whep".to_string()),
            MediaStreamTrackId::from(track_id.clone()),
            track_id.clone(),
            kind,
            encodings,
        )));

        match pc.add_track(media_track.clone()).await {
            Ok(sender) => {
                for (member, (layer_ssrc, layer_rid)) in members.iter().zip(layer_meta.iter()) {
                    senders.push((
                        media_track.clone(),
                        sender.clone(),
                        kind,
                        codec,
                        *layer_ssrc,
                        member.id,
                        layer_rid.clone(),
                    ));
                }
            }
            Err(e) => {
                tracing::warn!("WHEP: add_track failed: {e}");
            }
        }
    }
    if senders.is_empty() {
        let _ = session.write().await.close().await;
        // 406 在 WHEP 里是保留给 counter-offer 的，这里用 415（不支持的媒体类型）
        return respond_plain(writer, 415, "no offered WebRTC codec").await;
    }

    // 语音对讲**不额外加音频转接器**：mount 的音频轨已经让引擎建出 sendrecv 的
    // 音频转接器，浏览器的麦克风音频因此能通过 on_track 到达。
    // 再加一条 recvonly 音频会造成 answer 里出现两个 audio m-line，实测后果是
    // 「WHEP 协商成功但没有收到视频轨」（视频段与 offer 的对应关系被打乱）。
    // 视频轨都加完之后再加 recvonly 音频转接器：保证 answer 的 m-line 顺序与 offer
    // 一致（video 在前、audio 在后），且音频方向是 recvonly（对应浏览器的 sendonly）。
    if talkback {
        match pc
            .add_transceiver_from_kind(RtpCodecKind::Audio, None)
            .await
        {
            Ok(_) => tracing::info!("WHEP: 语音对讲模式（回 recvonly 收浏览器音频）"),
            Err(e) => tracing::warn!("WHEP: 对讲音频转接器添加失败: {e}"),
        }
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

    // 同 PATCH 路径：先看状态位，避免 gathering 早已完成时白等满超时
    if !pc_state.gathered.load(std::sync::atomic::Ordering::SeqCst) {
        tokio::time::timeout(GATHER_TIMEOUT, pc_state.gather_done.notified())
            .await
            .ok();
    }
    let answer_sdp = assemble_answer_sdp(pc_state.clone(), &answer).await;
    // Keep the answer truthful to the bitstream (RFC 6184 allows a different
    // level; the offered profile is kept when the stream uses another one).
    let answer_sdp = match &h264_profile_level {
        Some(profile) => rewrite_h264_profile_level_id(&answer_sdp, profile),
        None => answer_sdp,
    };
    // 诊断：answer 的 media 段与方向（对讲时确认 audio=recvonly、video 在前）。
    for line in answer_sdp.lines().take(80) {
        let l = line.trim_end_matches('\r');
        if l.starts_with("m=")
            || l.starts_with("a=sendonly")
            || l.starts_with("a=recvonly")
            || l.starts_with("a=sendrecv")
            || l.starts_with("a=inactive")
        {
            tracing::debug!("WHEP answer: {l}");
        }
    }
    // playout-delay：摄像头预览要求低延迟，`min=max=0` 让浏览器「收到就播」，
    // 不让抖动缓冲随着时间越积越多（连续预览 600 s 涨到 250 ms 的根因在接收端）。
    // 注意：**不要**在这里往 RTP 头里手工塞 playout-delay 扩展。SDP 里的
    // a=extmap 只是字符串，真正序列化扩展的是媒体引擎；自己拼 Header 会让浏览器
    // 把包判成畸形，表现为「WHEP 协商成功但没有视频轨」（实测）。要做必须做进
    // 引擎的扩展表。见 docs/lessons.md。

    // One transport-cc sequence space per session (across SSRCs).
    let twcc_counter = std::sync::Arc::new(std::sync::atomic::AtomicU16::new(0));
    // Start the play pipeline: mount → packetizer → RTP sender.
    for (track, sender, kind, codec, ssrc, track_id, rid) in &senders {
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
            rid.clone(),
            twcc_counter.clone(),
            sessions.clone(),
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
    let ice_link = crate::transport::ice_server_link(
        &config.ice_servers,
        &config.ice_username,
        &config.ice_credential,
    );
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

#[cfg(test)]
mod tests {
    use super::simulcast_members;
    use rtflow_media::{Codec, MediaKind, TrackDescription};
    use std::sync::Arc;

    fn td(id: u8, kind: MediaKind, codec: Codec, sim: Option<&str>) -> TrackDescription {
        TrackDescription {
            simulcast_id: sim.map(Arc::from),
            extradata: Default::default(),
            id,
            kind,
            codec,
            clock_rate: 90_000,
            channels: None,
            payload_type: 96,
            fmtp: None,
            control: Arc::from(format!("trackID={id}")),
            width: None,
            height: None,
            frame_rate: None,
            direction: None,
            ptime: None,
            rtcp: None,
            bandwidth_as: None,
            rtx: None,
            crypto: None,
        }
    }

    #[test]
    fn simulcast_members_group_layers_only() {
        let tracks = vec![
            td(0, MediaKind::Video, Codec::H264, Some("g1")),
            td(1, MediaKind::Video, Codec::H264, Some("g1")),
            td(2, MediaKind::Audio, Codec::Opus, None),
            td(3, MediaKind::Video, Codec::Vp9, Some("g2")),
            td(4, MediaKind::Video, Codec::H264, Some("g2")),
        ];
        let first = simulcast_members(&tracks, &tracks[0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[1].id, 1);
        // Audio, ungrouped and mixed-codec groups stay singletons.
        assert_eq!(simulcast_members(&tracks, &tracks[2]).len(), 1);
        assert_eq!(simulcast_members(&tracks, &tracks[3]).len(), 1);
    }
}
