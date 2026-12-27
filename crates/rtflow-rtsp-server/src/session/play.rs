use super::*;
use crate::TimelineMode;
use rtflow_media::TrackDescription;

fn timeline_ntp_anchor(state: &State, timeline: TimelineMode) -> Option<u64> {
    let seconds = match timeline {
        TimelineMode::Relative | TimelineMode::Unix => return None,
        TimelineMode::ServerUptime => state.timeline_epoch.elapsed(),
        TimelineMode::Absolute { offset } => offset
            .checked_add(state.timeline_epoch.elapsed())
            .unwrap_or(offset),
        // `TimelineMode` is `#[non_exhaustive]`: unknown modes have no anchor.
        _ => return None,
    };
    const NTP_UNIX_OFFSET: u64 = 2_208_988_800;
    let secs = seconds.as_secs().saturating_add(NTP_UNIX_OFFSET);
    let frac = (u64::from(seconds.subsec_nanos()) << 32) / 1_000_000_000;
    Some((secs << 32) | frac)
}

/// Wall clock as UTC.
///
/// The device clock stores local time (`settimeofday(utc + offset)`), while
/// RTSP `clock=` ranges are UTC, so the configured offset is subtracted.
fn utc_now(utc_offset_secs: i64) -> std::time::Duration {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let shift = std::time::Duration::from_secs(utc_offset_secs.unsigned_abs());
    if utc_offset_secs >= 0 {
        now.saturating_sub(shift)
    } else {
        now.saturating_add(shift)
    }
}

/// The sender identity for a track, created on demand.
///
/// SETUP normally creates it so the response can advertise the SSRC; this
/// fallback keeps PLAY working for a connection whose SETUP raced an error.
/// The SSRC comes from the mount, exactly as DESCRIBE advertised it.
fn track_runtime(tracks: &mut HashMap<u8, TrackRuntime>, ssrc: u32, track_id: u8) -> TrackRuntime {
    tracks
        .entry(track_id)
        .or_insert_with(|| TrackRuntime::new(ssrc))
        .clone()
}

/// PLAY: start senders for the negotiated tracks (live or VOD).
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_play(
    req: &rtsp::Request,
    state: &Arc<State>,
    writer: &ConnWriter,
    session_id: &str,
    cseq: String,
    setups: &[(
        Arc<Mount>,
        UdpPair,
        SocketAddr,
        SocketAddr,
        TrackDescription,
    )],
    interleaved: &[(Arc<Mount>, u8, u8, TrackDescription)],
    multicast_tracks: &[(Arc<Mount>, TrackDescription)],
    resources: &mut ConnectionResources,
    rtp_tracks: &mut HashMap<u8, TrackRuntime>,
    vod_cursor: &mut std::time::Duration,
    phase: &mut ConnectionPhase,
    vod_end: &Arc<tokio::sync::Notify>,
) -> Result<()> {
    // Scale/Speed are optional RTSP 1.0 extensions: for VOD mounts they set
    // the playback rate multiplier (product when both are present);
    // unparsable or non-positive values are rejected with 551 instead of
    // being silently ignored.
    let mut playback_speed = 1.0f64;
    for header in ["scale", "speed"] {
        if let Some(value) = req.headers.get(header) {
            match value.trim().parse::<f64>() {
                Ok(parsed) if parsed > 0.0 && parsed.is_finite() => {
                    playback_speed *= parsed;
                }
                _ => {
                    writer
                        .lock()
                        .await
                        .write_all(&rtsp::encode_response(&simple_response(
                            551,
                            "Option Not Supported",
                            cseq,
                        )))
                        .await?;
                    return Ok(());
                }
            }
        }
    }

    // Wall-clock values (NPT anchors, `clock=` validation, RTCP SR NTP) are
    // UTC while the device clock stores local time. Read the process-wide
    // correction now: the value captured here is what this PLAY's senders
    // anchor on, so a timezone change afterwards does not make a running
    // session jump (a new PLAY picks up the new value).
    let utc_offset_secs = rtflow_rtsp::utc_offset_secs();
    let vod_source = interleaved
        .iter()
        .map(|(mount, ..)| mount)
        .chain(setups.iter().map(|(mount, ..)| mount))
        .find_map(|mount| match &mount.config {
            MountConfig::Vod { source } => Some(source.clone()),
            _ => None,
        });
    if vod_source.is_none() && playback_speed != 1.0 {
        writer
            .lock()
            .await
            .write_all(&rtsp::encode_response(&simple_response(
                551,
                "Option Not Supported",
                cseq,
            )))
            .await?;
        return Ok(());
    }

    // A clock= range (absolute time) is parsed separately: it can only be
    // mapped once the mount timeline mode is known (below).
    let mut requested_clock: Option<rtsp::ClockRange> = None;
    let requested_range = match req.headers.get("range") {
        Some(value) if value.trim_start().starts_with("clock=") => {
            match rtsp::ClockRange::parse(value) {
                Ok(range) => {
                    requested_clock = Some(range);
                    None
                }
                Err(_) => {
                    writer
                        .lock()
                        .await
                        .write_all(&rtsp::encode_response(&simple_response(
                            457,
                            "Invalid Range",
                            cseq,
                        )))
                        .await?;
                    return Ok(());
                }
            }
        }
        Some(value) => match NptRange::parse(value) {
            Ok(range) => Some(range),
            Err(_) => {
                writer
                    .lock()
                    .await
                    .write_all(&rtsp::encode_response(&simple_response(
                        457,
                        "Invalid Range",
                        cseq,
                    )))
                    .await?;
                return Ok(());
            }
        },
        None => None,
    };
    // Live mounts have no seekable timeline: `npt=now-` and bounded
    // `npt=0-<end>` (e.g. openRTSP `-d <seconds>`) both mean "play from
    // the live edge"; the end is advisory for live sources and is ignored
    // (the client enforces its own duration). A non-zero start is a seek
    // the live mount cannot honor.
    let live_range_supported = requested_range.is_none_or(|range| {
        matches!(range.start, NptPosition::Now)
            || matches!(range.start, NptPosition::Time(position) if position == std::time::Duration::ZERO)
    });
    if vod_source.is_none() && !live_range_supported {
        writer
            .lock()
            .await
            .write_all(&rtsp::encode_response(&simple_response(
                457,
                "Invalid Range",
                cseq,
            )))
            .await?;
        return Ok(());
    }
    for task in resources.senders.drain(..) {
        task.abort();
        // Wait for the old sender to actually stop before a new
        // one starts, so the two never interleave on the wire.
        let _ = task.await;
    }
    if let Some(position) = resources.stop_vod() {
        *vod_cursor = position;
    }
    let timeline_mode = interleaved
        .iter()
        .map(|(mount, ..)| mount.timeline)
        .chain(setups.iter().map(|(mount, ..)| mount.timeline))
        .chain(multicast_tracks.iter().map(|(mount, _)| mount.timeline))
        .flatten()
        .next()
        .unwrap_or(state.config.timeline);
    let timeline_ntp_anchor = timeline_ntp_anchor(state, timeline_mode);
    let timeline_position = match timeline_mode {
        TimelineMode::Relative => None,
        TimelineMode::ServerUptime => Some(NptPosition::Time(state.timeline_epoch.elapsed())),
        // Wall-clock ranges are UTC, not the board's local time.
        TimelineMode::Unix => Some(NptPosition::Time(utc_now(utc_offset_secs))),
        TimelineMode::Absolute { offset } => Some(NptPosition::Time(
            offset
                .checked_add(state.timeline_epoch.elapsed())
                .unwrap_or(offset),
        )),
        // `TimelineMode` is `#[non_exhaustive]`.
        _ => None,
    };
    // A clock range maps onto Normal Play Time only when the presentation has
    // an absolute anchor. Live playback cannot rewind, so a past start means
    // "start now"; a future start, a relative timeline or a VOD source (which
    // has no clock anchor here) is rejected with 457.
    if let Some(clock) = requested_clock {
        let position = match timeline_position {
            Some(NptPosition::Time(position)) if vod_source.is_none() => position,
            _ => {
                writer
                    .lock()
                    .await
                    .write_all(&rtsp::encode_response(&simple_response(
                        457,
                        "Invalid Range",
                        cseq,
                    )))
                    .await?;
                return Ok(());
            }
        };
        let now = utc_now(utc_offset_secs).as_secs();
        if clock.start.is_none_or(|start| start > now) {
            writer
                .lock()
                .await
                .write_all(&rtsp::encode_response(&simple_response(
                    457,
                    "Invalid Range",
                    cseq,
                )))
                .await?;
            return Ok(());
        }
        // In the past (or now): live playback starts from the live edge.
        let _ = position;
    }
    let start = requested_range
        .map(|range| match range.start {
            NptPosition::Time(position) => position,
            NptPosition::Now => *vod_cursor,
        })
        .unwrap_or(*vod_cursor);
    let end = requested_range.and_then(|range| range.end);
    let vod_output = vod_source.as_ref().map(|_| {
        rtflow_mount::FrameBus::new(
            state.config.consumer_queue_capacity,
            state.config.resource_limits.max_queued_bytes_per_session,
        )
    });
    let mut live_interleaved_inputs = Vec::new();
    let mut live_udp_inputs = Vec::new();
    let mut rtp_info = Vec::new();
    if vod_output.is_none() {
        for (mount, _, _, track) in interleaved {
            let runtime = track_runtime(rtp_tracks, mount.ssrc_for(track.id), track.id);
            let input = live_sender_input(
                mount,
                track.id,
                runtime.sequence,
                runtime.ssrc,
                state.config.startup_replay,
                state.config.startup_window,
            );
            if let Some(entry) = rtp_info_entry(mount, &req.uri, track, &input) {
                rtp_info.push(entry);
            }
            live_interleaved_inputs.push(input);
        }
        for (mount, _, _, _, track) in setups {
            let runtime = track_runtime(rtp_tracks, mount.ssrc_for(track.id), track.id);
            let input = live_sender_input(
                mount,
                track.id,
                runtime.sequence,
                runtime.ssrc,
                state.config.startup_replay,
                state.config.startup_window,
            );
            if let Some(entry) = rtp_info_entry(mount, &req.uri, track, &input) {
                rtp_info.push(entry);
            }
            live_udp_inputs.push(input);
        }
    }
    if interleaved.is_empty() && setups.is_empty() && multicast_tracks.is_empty() {
        writer
            .lock()
            .await
            .write_all(&rtsp::encode_response(&simple_response(
                455,
                "Method Not Valid in This State",
                cseq,
            )))
            .await?;
    } else {
        // **PLAY 时主动要一个 IDR**：新观众的第一帧必须是关键帧，否则要等自然 GOP
        // （30fps/GOP30 ⇒ 最坏 1 秒）。WHEP 建立会话时也是这么做的；
        // RTSP 这条路径以前没要，实测首帧中位 152 ms、最坏接近一个 GOP。
        for (mount, _, _, track) in interleaved {
            if track.kind == rtflow_media::MediaKind::Video {
                mount.request_keyframe(track.id);
            }
        }
        for (mount, _, _, _, track) in setups {
            if track.kind == rtflow_media::MediaKind::Video {
                mount.request_keyframe(track.id);
            }
        }
        for (mount, track) in multicast_tracks {
            if track.kind == rtflow_media::MediaKind::Video {
                mount.request_keyframe(track.id);
            }
        }
        *phase = ConnectionPhase::Playing;
        tracing::info!(
            session = %session_id,
            uri = %req.uri.split('?').next().unwrap_or(&req.uri),
            udp_tracks = setups.len(),
            interleaved_tracks = interleaved.len(),
            multicast_tracks = multicast_tracks.len(),
            vod = vod_source.is_some(),
            "RTSP PLAY started"
        );
        resources.register_play(
            interleaved
                .iter()
                .map(|(mount, _, _, _)| mount)
                .chain(setups.iter().map(|(mount, _, _, _, _)| mount))
                .chain(multicast_tracks.iter().map(|(mount, _)| mount)),
        );
        let mut response = simple_response(200, "OK", cseq);
        response.headers.insert(
            "session".into(),
            session_header(session_id, state.config.session_timeout),
        );
        if vod_source.is_some() {
            response.headers.insert(
                "range".into(),
                NptRange {
                    start: NptPosition::Time(start),
                    end,
                }
                .render(),
            );
        } else {
            // A live presentation has no finite endpoint, but PLAY still
            // confirms the effective Normal Play Time range. This lets
            // RTSP clients distinguish a live stream from a response
            // that omitted range semantics altogether.
            let rendered_range = if requested_clock.is_some() {
                // Echo the absolute range the client asked for; live playback
                // itself starts at the live edge.
                req.headers
                    .get("range")
                    .map(|value| value.trim().to_string())
                    .unwrap_or_else(|| "clock=-".to_string())
            } else {
                timeline_position
                    .map(|start| NptRange { start, end: None })
                    .or(requested_range)
                    .unwrap_or(NptRange {
                        start: NptPosition::Now,
                        end: None,
                    })
                    .render()
            };
            response.headers.insert("range".into(), rendered_range);
        }
        if !rtp_info.is_empty() {
            response
                .headers
                .insert("rtp-info".into(), rtp_info.join(","));
        }
        writer
            .lock()
            .await
            .write_all(&rtsp::encode_response(&response))
            .await?;
        for (mount, rtp_channel, rtcp_channel, track) in interleaved.iter().cloned() {
            let runtime = track_runtime(rtp_tracks, mount.ssrc_for(track.id), track.id);
            let rtx = state
                .config
                .rtx
                .then(|| {
                    let description = mount.description_snapshot();
                    rtflow_media::rtx_configs(&description)
                        .get(&track.id)
                        .copied()
                })
                .flatten();
            resources.senders.push(if let Some(output) = &vod_output {
                spawn_interleaved_sender_from(
                    mount.clone(),
                    SenderInput {
                        receiver: output.subscribe(),
                        startup: Vec::new(),
                        sequence: runtime.sequence,
                        ssrc: runtime.ssrc,
                        crypto: MediaCrypto::from_track(&track)?,
                    },
                    rtp_channel,
                    rtcp_channel,
                    track,
                    writer.clone(),
                    timeline_ntp_anchor,
                    utc_offset_secs,
                    state.config.rtcp_report_interval,
                    rtx,
                )
            } else {
                let mut input = live_interleaved_inputs.remove(0);
                input.crypto = MediaCrypto::from_track(&track)?;
                spawn_interleaved_sender_from(
                    mount.clone(),
                    input,
                    rtp_channel,
                    rtcp_channel,
                    track,
                    writer.clone(),
                    timeline_ntp_anchor,
                    utc_offset_secs,
                    state.config.rtcp_report_interval,
                    rtx,
                )
            });
            start_proxy_if_idle(
                mount,
                state.cancel.clone(),
                state.supervisor.clone(),
                state.config.no_subscriber_grace,
                false,
            );
        }
        for (mount, socket, rtp_target, rtcp_target, track) in setups.iter().cloned() {
            let runtime = track_runtime(rtp_tracks, mount.ssrc_for(track.id), track.id);
            let rtx = state
                .config
                .rtx
                .then(|| {
                    let description = mount.description_snapshot();
                    rtflow_media::rtx_configs(&description)
                        .get(&track.id)
                        .copied()
                })
                .flatten();
            resources.senders.push(if let Some(output) = &vod_output {
                spawn_udp_sender_from(
                    mount.clone(),
                    SenderInput {
                        receiver: output.subscribe(),
                        startup: Vec::new(),
                        sequence: runtime.sequence,
                        ssrc: runtime.ssrc,
                        crypto: MediaCrypto::default(),
                    },
                    socket,
                    rtp_target,
                    rtcp_target,
                    track,
                    None,
                    utc_offset_secs,
                    state.config.rtcp_report_interval,
                    rtx,
                )
            } else {
                let mut input = live_udp_inputs.remove(0);
                input.crypto = MediaCrypto::from_track(&track)?;
                spawn_udp_sender_from(
                    mount.clone(),
                    input,
                    socket,
                    rtp_target,
                    rtcp_target,
                    track,
                    timeline_ntp_anchor,
                    utc_offset_secs,
                    state.config.rtcp_report_interval,
                    rtx,
                )
            });
            start_proxy_if_idle(
                mount,
                state.cancel.clone(),
                state.supervisor.clone(),
                state.config.no_subscriber_grace,
                false,
            );
        }
        if let (Some(source), Some(output)) = (vod_source, vod_output) {
            resources.vod = Some(spawn_vod_playback(VodPlaybackParams {
                supervisor: &state.supervisor,
                source,
                output,
                start,
                end,
                prefetch: state.config.consumer_queue_capacity,
                speed: playback_speed,
                done: vod_end.clone(),
            })?);
        }
    }
    Ok(())
}
