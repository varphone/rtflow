use super::*;

/// Build a MediaDescription from a WHIP offer SDP for dynamic mount
/// creation (audio/video sections only; rtx/application skipped).
pub(super) fn description_from_whip_offer(offer: &str) -> Option<rtflow_media::MediaDescription> {
    use std::collections::HashMap;
    #[derive(Default)]
    struct Section {
        kind: Option<rtflow_media::MediaKind>,
        formats: Vec<String>,
        rtpmap: HashMap<String, (String, u32, Option<u8>)>,
        fmtp: HashMap<String, String>,
        sim_ssrcs: Vec<u32>,
    }
    let mut sections: Vec<Section> = Vec::new();
    for line in offer.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("m=") {
            let mut parts = rest.split_whitespace();
            let kind = match parts.next() {
                Some("video") => Some(rtflow_media::MediaKind::Video),
                Some("audio") => Some(rtflow_media::MediaKind::Audio),
                _ => None,
            };
            let formats = parts.skip(2).map(str::to_string).collect();
            sections.push(Section {
                kind,
                formats,
                ..Default::default()
            });
            continue;
        }
        let Some(section) = sections.last_mut() else {
            continue;
        };
        if let Some(rest) = line.strip_prefix("a=rtpmap:") {
            let (pt, desc) = rest.split_once(' ').unwrap_or((rest, ""));
            let mut it = desc.split('/');
            let encoding = it.next().unwrap_or("").to_string();
            let clock_rate = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let channels = it.next().and_then(|v| v.parse().ok());
            section
                .rtpmap
                .insert(pt.to_string(), (encoding, clock_rate, channels));
        } else if let Some(rest) = line.strip_prefix("a=fmtp:") {
            let (pt, params) = rest.split_once(' ').unwrap_or((rest, ""));
            section.fmtp.insert(pt.to_string(), params.to_string());
        } else if let Some(rest) = line.strip_prefix("a=ssrc-group:SIM") {
            section.sim_ssrcs = rest
                .split_whitespace()
                .filter_map(|token| token.parse().ok())
                .collect();
        }
    }
    let mut tracks = Vec::new();
    for (section_idx, section) in sections.iter().enumerate() {
        let Some(kind) = section.kind else { continue };
        for pt in &section.formats {
            let Some((encoding, clock_rate, channels)) = section.rtpmap.get(pt) else {
                continue;
            };
            let name = encoding.to_ascii_lowercase();
            let codec = [
                ("h264", Codec::H264),
                ("h265", Codec::H265),
                ("hevc", Codec::H265),
                ("vp8", Codec::VP8),
                ("vp9", Codec::VP9),
                ("av1", Codec::AV1),
                ("g722", Codec::G722),
                ("opus", Codec::OPUS),
                ("pcma", Codec::PCMA),
                ("alaw", Codec::PCMA),
                ("pcmu", Codec::PCMU),
                ("ulaw", Codec::PCMU),
                ("mp4a", Codec::AAC),
                ("aac", Codec::AAC),
            ]
            .into_iter()
            .find(|(needle, _)| name.contains(needle))
            .map(|(_, codec)| codec);
            let Some(codec) = codec else { continue };
            // Simulcast: one mount track per SIM-group layer (single
            // format sections only); layers share one simulcast_id.
            let layer_count = if kind == rtflow_media::MediaKind::Video
                && section.formats.len() == 1
                && section.sim_ssrcs.len() > 1
            {
                section.sim_ssrcs.len()
            } else {
                1
            };
            for _layer in 0..layer_count {
                tracks.push(rtflow_media::TrackDescription {
                    simulcast_id: if layer_count > 1 {
                        Some(Arc::from(format!("whip-simulcast-{section_idx}")))
                    } else {
                        None
                    },
                    extradata: Default::default(),
                    id: tracks.len() as u8,
                    kind,
                    codec,
                    clock_rate: if *clock_rate > 0 { *clock_rate } else { 90_000 },
                    channels: *channels,
                    payload_type: pt.parse().unwrap_or(96),
                    fmtp: section.fmtp.get(pt).map(|f| Arc::from(f.as_str())),
                    control: Arc::from(format!("trackID={}", tracks.len())),
                    width: None,
                    height: None,
                    frame_rate: None,
                    direction: None,
                    ptime: None,
                    rtcp: None,
                    bandwidth_as: None,
                    rtx: None,
                    crypto: None,
                });
            }
            break;
        }
    }
    if tracks.is_empty() {
        return None;
    }
    Some(rtflow_media::MediaDescription {
        session_name: Arc::from("whip"),
        tracks,
        connection: None,
    })
}

/// Map the negotiated remote-track codec to the shared [`Codec`] enum.
pub(super) async fn negotiated_codec(
    track: &Arc<dyn TrackRemote>,
) -> Option<(Codec, u32, Vec<u32>)> {
    let ssrcs = track.ssrcs().await;
    let primary = *ssrcs.first()?;
    if ssrcs.len() > 1 {
        tracing::info!(
            layers = ssrcs.len(),
            "WHIP: simulcast track advertises multiple SSRC layers; ingesting all"
        );
    }
    let codec = track.codec(primary).await?;
    let name = codec.mime_type.to_ascii_lowercase();
    let mapped = if name.contains("h264") {
        Some(Codec::H264)
    } else if name.contains("h265") || name.contains("hevc") {
        Some(Codec::H265)
    } else if name.contains("vp8") {
        Some(Codec::VP8)
    } else if name.contains("vp9") {
        Some(Codec::VP9)
    } else if name.contains("av1") {
        Some(Codec::AV1)
    } else if name.contains("g722") {
        Some(Codec::G722)
    } else if name.contains("opus") {
        Some(Codec::OPUS)
    } else if name.contains("pcma") || name.ends_with("pcm-a") || name.contains("alaw") {
        Some(Codec::PCMA)
    } else if name.contains("pcmu") || name.ends_with("pcm-u") || name.contains("ulaw") {
        Some(Codec::PCMU)
    } else if name.contains("mp4a") || name.contains("aac") {
        Some(Codec::AAC)
    } else {
        tracing::warn!(mime = %codec.mime_type, "WHIP: unsupported codec, track skipped");
        None
    };
    mapped.map(|c| (c, codec.clock_rate.max(1), ssrcs))
}
