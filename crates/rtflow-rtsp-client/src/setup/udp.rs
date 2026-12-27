use super::*;

struct ReceiverSpec {
    pair: UdpPair,
    track: rtflow_media::TrackDescription,
    rtp_target: std::net::SocketAddr,
    rtcp_target: std::net::SocketAddr,
    rtcp_mux: bool,
    rtp_info: super::RtpInfo,
    pts_base: std::time::Duration,
    #[cfg(feature = "srtp")]
    srtp: Option<rtflow_srtp::SrtpContext>,
    #[cfg(feature = "srtp")]
    srtcp: Option<rtflow_srtp::SrtcpContext>,
    #[cfg(feature = "srtp")]
    srtcp_rr: Option<rtflow_srtp::SrtcpContext>,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn connect_udp(
    mut stream: ControlConnection,
    uri: String,
    setup_base: String,
    description: MediaDescription,
    capabilities: crate::ServerCapabilities,
    options: ClientOptions,
    id: SessionId,
    keyframe_tx: tokio::sync::broadcast::Sender<u8>,
    expected_ssrc: &std::collections::HashMap<u8, u32>,
) -> std::result::Result<PlaySession, Box<SetupFailure>> {
    #[cfg(feature = "multicast")]
    if let Some(connection) = &description.connection
        && connection.address.is_multicast()
    {
        return super::multicast::connect_multicast(
            stream,
            uri,
            setup_base,
            description,
            capabilities,
            options,
            id,
            keyframe_tx,
            expected_ssrc,
        )
        .await;
    }
    let mut cseq = 3u32;
    let mut session_id = None;
    let mut session_timeout = None;
    let mut receivers = Vec::new();
    let track_list: Vec<_> = description.tracks.to_vec();
    for track in track_list {
        if matches!(
            track.direction,
            Some(rtflow_media::SdpDirection::RecvOnly | rtflow_media::SdpDirection::Inactive)
        ) {
            continue;
        }
        let bind_ip = match stream.local_addr().ip() {
            std::net::IpAddr::V4(_) => std::net::Ipv4Addr::UNSPECIFIED.into(),
            std::net::IpAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
        };
        let request_mux = options.rtcp_mux == Some(true);
        let bind_result = if request_mux {
            // RTCP-mux uses a single socket; binding a separate adjacent RTP/RTCP
            // pair here would waste a port and could fail where only one port is
            // available even though the negotiated transport needs just one.
            UdpPair::bind_mux(
                bind_ip,
                None,
                options.udp_recv_buffer.unwrap_or(4 * 1024 * 1024),
            )
            .await
        } else {
            match options.udp_recv_buffer {
                Some(recv_buffer) => {
                    UdpPair::bind_with_recv_buffer(bind_ip, None, recv_buffer).await
                }
                None => UdpPair::bind(bind_ip, None).await,
            }
        };
        let pair = match bind_result {
            Ok(pair) => pair,
            Err(error) => {
                return Err(Box::new(SetupFailure {
                    error,
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        let port = match pair.rtp_port() {
            Ok(port) => port,
            Err(error) => {
                return Err(Box::new(SetupFailure {
                    error,
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        let setup_uri = match rtflow_rtsp::sdp::control_uri(&setup_base, &track.control) {
            Ok(uri) => uri,
            Err(error) => {
                return Err(Box::new(SetupFailure {
                    error,
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        #[cfg(feature = "srtp")]
        let secure = track.crypto.is_some();
        #[cfg(not(feature = "srtp"))]
        let secure = false;
        let profile = if secure { "RTP/SAVP" } else { "RTP/AVP" };
        let require = options.require_headers();
        let mut extra = if request_mux {
            format!("Transport: {profile};unicast;client_port={port};rtcp-mux\r\n")
        } else {
            format!(
                "Transport: {profile};unicast;client_port={}-{}\r\n",
                port,
                port.saturating_add(1)
            )
        };
        if let Some(require) = require.as_deref() {
            extra.push_str(require);
        }
        if let Some(session) = &session_id {
            extra.push_str(&format!("Session: {session}\r\n"));
        }
        let response = match request(
            &mut stream,
            "SETUP",
            &setup_uri,
            cseq,
            Some(&extra),
            options.request_timeout,
            options.credentials.as_ref(),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                return Err(Box::new(SetupFailure {
                    error,
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        cseq = cseq.wrapping_add(1);
        if response.status != 200 {
            return Err(Box::new(SetupFailure {
                error: Error::RtspStatus {
                    method: "SETUP",
                    status: response.status,
                },
                stream,
                setup_base,
                description,
            }));
        }
        let received = match response_session_id(&response) {
            Ok(value) => value,
            Err(error) => {
                return Err(Box::new(SetupFailure {
                    error,
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        if session_id.as_ref().is_some_and(|value| value != &received) {
            return Err(Box::new(SetupFailure {
                error: Error::Rtsp("server changed Session during SETUP".into()),
                stream,
                setup_base,
                description,
            }));
        }
        session_id = Some(received);
        if session_timeout.is_none() {
            session_timeout = response_session_timeout(&response);
        }
        let transport_spec = match response
            .headers
            .get("transport")
            .map(String::as_str)
            .map(TransportSpec::parse)
            .transpose()
        {
            Ok(spec) => spec,
            Err(error) => {
                return Err(Box::new(SetupFailure {
                    error,
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        let server_rtp = match &transport_spec {
            Some(TransportSpec::Udp {
                server_rtp: Some(port),
                ..
            }) => *port,
            _ => {
                return Err(Box::new(SetupFailure {
                    error: Error::Rtsp("SETUP response has no server RTP port".into()),
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        let server_rtcp = match &transport_spec {
            Some(TransportSpec::Udp {
                server_rtcp: Some(port),
                ..
            }) => *port,
            _ => {
                return Err(Box::new(SetupFailure {
                    error: Error::Rtsp("SETUP response has no server RTCP port".into()),
                    stream,
                    setup_base,
                    description,
                }));
            }
        };
        let peer_ip = stream.peer_addr().ip();
        let negotiated_mux = matches!(
            &transport_spec,
            Some(TransportSpec::Udp { rtcp_mux: true, .. })
        );
        let rtp_target = std::net::SocketAddr::new(peer_ip, server_rtp);
        let rtcp_target = track.rtcp.map_or_else(
            || std::net::SocketAddr::new(peer_ip, server_rtcp),
            |rtcp| std::net::SocketAddr::new(rtcp.address.unwrap_or(peer_ip), rtcp.port),
        );
        #[cfg(feature = "srtp")]
        let (srtp, srtcp, srtcp_rr) = match &track.crypto {
            Some(crypto) => {
                let first = rtflow_srtp::from_sdp_crypto(crypto);
                let second = rtflow_srtp::from_sdp_crypto(crypto);
                match (first, second) {
                    (Ok((srtp, srtcp)), Ok((_, srtcp_rr))) => {
                        (Some(srtp), Some(srtcp), Some(srtcp_rr))
                    }
                    (Err(error), _) | (_, Err(error)) => {
                        return Err(Box::new(SetupFailure {
                            error,
                            stream,
                            setup_base,
                            description,
                        }));
                    }
                }
            }
            None => (None, None, None),
        };
        receivers.push(ReceiverSpec {
            pair,
            track,
            rtp_target,
            rtcp_target,
            rtcp_mux: negotiated_mux,
            rtp_info: super::RtpInfo::default(),
            pts_base: std::time::Duration::ZERO,
            #[cfg(feature = "srtp")]
            srtp,
            #[cfg(feature = "srtp")]
            srtcp,
            #[cfg(feature = "srtp")]
            srtcp_rr,
        });
    }
    let Some(session_id) = session_id else {
        return Err(Box::new(SetupFailure {
            error: Error::Rtsp("SDP has no tracks".into()),
            stream,
            setup_base,
            description,
        }));
    };
    let mut extra = format!("Session: {session_id}\r\n");
    if let Some(require) = options.require_headers() {
        extra.push_str(&require);
    }
    if let Some(range) = options.play_range {
        extra.push_str(&format!("Range: {}\r\n", range.render()));
    }
    let response = match request(
        &mut stream,
        "PLAY",
        &uri,
        cseq,
        Some(&extra),
        options.request_timeout,
        options.credentials.as_ref(),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            return Err(Box::new(SetupFailure {
                error,
                stream,
                setup_base,
                description,
            }));
        }
    };
    cseq = cseq.wrapping_add(1);
    if response.status != 200 {
        return Err(Box::new(SetupFailure {
            error: Error::RtspStatus {
                method: "PLAY",
                status: response.status,
            },
            stream,
            setup_base,
            description,
        }));
    }
    let rtp_info = super::parse_rtp_info(&response, &description, &setup_base);
    let pts_base = super::play_pts_base(&response);
    for spec in &mut receivers {
        if let Some(info) = rtp_info.get(&spec.track.id) {
            spec.rtp_info = *info;
        }
        spec.pts_base = pts_base;
    }
    let (tx, rx) =
        crate::queue::FrameReceiver::new(options.output_queue_capacity, options.max_output_bytes);
    let cancel = CancellationToken::new();
    let quality = Arc::new(super::QualityTracker::new());
    let mut tasks = Vec::new();
    for spec in receivers {
        let ReceiverSpec {
            pair,
            track,
            rtp_target,
            rtcp_target,
            rtcp_mux,
            rtp_info,
            pts_base,
            #[cfg(feature = "srtp")]
            srtp,
            #[cfg(feature = "srtp")]
            srtcp,
            #[cfg(feature = "srtp")]
            srtcp_rr,
        } = spec;
        #[cfg(feature = "srtp")]
        let mut srtp = srtp;
        #[cfg(feature = "srtp")]
        let mut srtcp = srtcp;
        #[cfg(feature = "srtp")]
        let mut srtcp_rr = srtcp_rr;
        let tx = tx.clone();
        let jitter_config = options.jitter.clone();
        let rtcp_pair = pair.clone();
        let rtp_cancel = cancel.clone();
        let rtp_quality = quality.clone();
        let track_id = track.id;
        let mux_rtcp_target = rtcp_target;
        let mux = rtcp_mux;
        let clock_rate = track.clock_rate;
        let local_ssrc = client_ssrc(id, track_id);
        let mut keyframe_rx = keyframe_tx.subscribe();
        let mut rtcp_keyframe_rx = keyframe_tx.subscribe();
        let (nack_tx, mut nack_rx) = mpsc::channel::<Vec<u16>>(8);
        let mut rtcp_fir_sequence = 0u8;
        let ssrc_hint = expected_ssrc.get(&track_id).copied();
        // RFC 5576 a=ssrc tells us the sender SSRC before the first packet, so
        // a keyframe request emitted during PLAY (or right after) can reach
        // the sender without waiting for media to arrive first.
        let media_ssrc =
            std::sync::Arc::new(std::sync::atomic::AtomicU32::new(ssrc_hint.unwrap_or(0)));
        let rtcp_media_ssrc = media_ssrc.clone();
        tasks.push(tokio::spawn(async move {
            let mut jitter = JitterBuffer::new(jitter_config);
            // Server SSRC is not signaled in SETUP; anchor on the first
            // packet and reject any later SSRC change (RFC 3550 conflict
            // handling — a restarted server reconnects instead of mixing).
            // RFC 5576 a=ssrc pre-anchors the sender SSRC; a stream that
            // keeps advertising a different one is adopted after a grace
            // period (quirky encoders) instead of never playing.
            let mut expected_ssrc: Option<u32> = ssrc_hint;
            let mut adopted = expected_ssrc.is_none();
            let mut fir_sequence = 0u8;
            let started = std::time::Instant::now();
            let mut nack = super::NackTracker::new(options.nack_first_delay, options.nack_retry);
            let mut depacketizer = Depacketizer::new(track.codec, track.id, track.clock_rate);
            if let Some(sequence) = rtp_info.sequence {
                jitter.prime(sequence);
            }
            if pts_base > std::time::Duration::ZERO
                && let Some(rtptime) = rtp_info.rtptime
            {
                depacketizer.set_time_base(rtptime, pts_base);
            }
            let mut buffer = bytes::BytesMut::with_capacity(65_536);
            let mut ready_packets: Vec<RtpPacket> = Vec::new();
            let mut ready_units: Vec<AccessUnit> = Vec::new();
            let mut dropped = 0u64;
            let mut jitter_timer = DeadlineTimer::new();
            let mut nack_timer = DeadlineTimer::new();
            loop {
                // Event-driven jitter release (audit RT-17): sleep until the
                // buffered deadline instead of polling every 1-10ms.
                buffer.reserve(65_536);
                let deadline = jitter.next_deadline();
                let nack_deadline = nack.next_deadline();
                jitter_timer.set(deadline);
                nack_timer.set(nack_deadline);
                let received = tokio::select! {
                    _ = rtp_cancel.cancelled() => return,
                    _ = nack_timer.wait() => {
                        let missing = nack.flush(std::time::Instant::now());
                        if !missing.is_empty() {
                            let ssrc = media_ssrc.load(std::sync::atomic::Ordering::Relaxed);
                            if ssrc != 0 {
                                if mux {
                                    if let Some(bytes) =
                                        super::encode_nack(local_ssrc, ssrc, &missing)
                                    {
                                        #[cfg(feature = "srtp")]
                                        let bytes = match srtcp.as_mut() {
                                            Some(context) => match context.protect(&bytes) {
                                                Ok(bytes) => bytes,
                                                Err(_) => bytes,
                                            },
                                            None => bytes,
                                        };
                                        let _ = pair.rtp.send_to(&bytes, mux_rtcp_target).await;
                                    }
                                } else {
                                    let _ = nack_tx.try_send(missing);
                                }
                            }
                        }
                        continue;
                    }
                    request = keyframe_rx.recv() => {
                        // rtcp-mux carries RTCP on the RTP socket; the
                        // non-multiplexed path signals from the RTCP task.
                        if mux && matches!(request, Ok(track) if track == track_id) {
                            let ssrc = media_ssrc.load(std::sync::atomic::Ordering::Relaxed);
                            tracing::debug!(track = track_id, ssrc, "client: RTCP PLI (udp-mux)");
                            if ssrc != 0 {
                                for bytes in super::encode_keyframe_request(
                                    local_ssrc,
                                    ssrc,
                                    &mut fir_sequence,
                                ) {
                                    #[cfg(feature = "srtp")]
                                    let bytes = match srtcp.as_mut() {
                                        Some(context) => match context.protect(&bytes) {
                                            Ok(bytes) => bytes,
                                            Err(_) => continue,
                                        },
                                        None => bytes,
                                    };
                                    let _ = pair.rtp.send_to(&bytes, mux_rtcp_target).await;
                                }
                            }
                        }
                        continue;
                    }
                    _ = jitter_timer.wait() => {
                        if !process_expired_jitter(
                            &mut jitter,
                            &mut depacketizer,
                            &mut ready_packets,
                            &mut ready_units,
                            &mut |result| try_deliver(&tx, result, &mut dropped),
                        ) {
                            return;
                        }
                        continue;
                    }
                    result = pair.rtp.recv_buf_from(&mut buffer) => result,
                };
                match received {
                    Ok((size, source)) => {
                        let datagram = buffer.split_to(size).freeze();
                        // Reject packets from any address other than the
                        // negotiated server RTP port: RTSP/RTCP has no
                        // built-in authenticity, so an on-path attacker
                        // must not be able to inject media.
                        if source != rtp_target {
                            continue;
                        }
                        // rtcp-mux: RTCP shares the RTP socket; classify by
                        // payload type (192..=223) before RTP parsing.
                        if mux && datagram.get(1).is_some_and(|pt| (192..=223).contains(pt)) {
                            let payload = datagram;
                            #[cfg(feature = "srtp")]
                            let payload = match srtcp.as_mut() {
                                Some(context) => match context.unprotect(&payload) {
                                    Ok(payload) => payload,
                                    Err(_) => continue,
                                },
                                None => payload,
                            };
                            if let Ok(packets) = RtcpPacket::parse(payload)
                                && let Ok(Some(report)) = quality_report(
                                    &rtp_quality,
                                    track_id,
                                    clock_rate,
                                    local_ssrc,
                                    &packets,
                                    options.rtcp_report_interval,
                                )
                                && let Ok(wire) = report.try_encode()
                            {
                                #[cfg(feature = "srtp")]
                                let wire = match srtcp.as_mut() {
                                    Some(context) => match context.protect(&wire) {
                                        Ok(wire) => wire,
                                        Err(_) => continue,
                                    },
                                    None => wire,
                                };
                                let _ = pair.rtp.send_to(&wire, mux_rtcp_target).await;
                            }
                            continue;
                        }
                        let payload = datagram;
                        #[cfg(feature = "srtp")]
                        let payload = match srtp.as_mut() {
                            Some(context) => match context.unprotect_rtp(&payload) {
                                Ok(payload) => payload,
                                Err(_) => continue,
                            },
                            None => payload,
                        };
                        let packet = match RtpPacket::parse(payload) {
                            Ok(packet) => unwrap_rtx(packet, &track),
                            Err(error) => {
                                if !try_deliver(&tx, Err(error), &mut dropped) {
                                    return;
                                }
                                continue;
                            }
                        };
                        // Reject mismatched payload type or SSRC: they must
                        // match the negotiated track (a server restart with
                        // a new SSRC triggers a reconnect, not silent mix).
                        if packet.header.payload_type != track.payload_type {
                            continue;
                        }
                        match expected_ssrc {
                            Some(expected) if packet.header.ssrc != expected => {
                                if !adopted
                                    && started.elapsed() >= std::time::Duration::from_secs(2)
                                {
                                    tracing::warn!(
                                        advertised = expected,
                                        actual = packet.header.ssrc,
                                        "SDP a=ssrc mismatch; adopting the received SSRC"
                                    );
                                    expected_ssrc = Some(packet.header.ssrc);
                                    adopted = true;
                                    media_ssrc.store(
                                        packet.header.ssrc,
                                        std::sync::atomic::Ordering::Relaxed,
                                    );
                                } else {
                                    continue;
                                }
                            }
                            None => {
                                expected_ssrc = Some(packet.header.ssrc);
                                media_ssrc.store(
                                    packet.header.ssrc,
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                            }
                            _ => {
                                // Hint matched: keep it published for PLI/NACK.
                                media_ssrc.store(
                                    packet.header.ssrc,
                                    std::sync::atomic::Ordering::Relaxed,
                                );
                            }
                        }
                        let arrival = std::time::Instant::now();
                        nack.on_packet(packet.header.sequence, arrival);
                        if let Err(error) = observe_quality_at(
                            &rtp_quality,
                            track_id,
                            clock_rate,
                            local_ssrc,
                            &packet,
                            options.rtcp_report_interval,
                            tokio::time::Instant::from_std(arrival),
                        ) {
                            if !try_deliver(&tx, Err(error), &mut dropped) {
                                return;
                            }
                            continue;
                        }
                        if !process_rtp_packet_at(
                            packet,
                            arrival,
                            &mut jitter,
                            &mut depacketizer,
                            &mut ready_packets,
                            &mut ready_units,
                            &mut |result| try_deliver(&tx, result, &mut dropped),
                        ) {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = tx.try_send(Err(error.into()));
                        return;
                    }
                }
            }
        }));
        if !rtcp_mux {
            let rtcp_cancel = cancel.clone();
            let rtcp_quality = quality.clone();
            tasks.push(tokio::spawn(async move {
                let mut buffer = bytes::BytesMut::with_capacity(2_048);
                loop {
                    buffer.reserve(2_048);
                    let received = tokio::select! {
                        _ = rtcp_cancel.cancelled() => return,
                        missing = nack_rx.recv() => {
                            if let Some(missing) = missing {
                                let ssrc =
                                    rtcp_media_ssrc.load(std::sync::atomic::Ordering::Relaxed);
                                if ssrc != 0
                                    && let Some(bytes) =
                                        super::encode_nack(local_ssrc, ssrc, &missing)
                                {
                                    #[cfg(feature = "srtp")]
                                    let bytes = match srtcp_rr.as_mut() {
                                        Some(context) => match context.protect(&bytes) {
                                            Ok(bytes) => bytes,
                                            Err(_) => bytes,
                                        },
                                        None => bytes,
                                    };
                                    let _ = rtcp_pair.rtcp.send_to(&bytes, rtcp_target).await;
                                }
                            }
                            continue;
                        }
                        request = rtcp_keyframe_rx.recv() => {
                            if matches!(request, Ok(track) if track == track_id) {
                                let ssrc = rtcp_media_ssrc
                                    .load(std::sync::atomic::Ordering::Relaxed);
                                tracing::debug!(track = track_id, ssrc, "client: RTCP PLI (udp)");
                                if ssrc != 0 {
                                    for bytes in super::encode_keyframe_request(
                                        local_ssrc,
                                        ssrc,
                                        &mut rtcp_fir_sequence,
                                    ) {
                                        #[cfg(feature = "srtp")]
                                        let bytes = match srtcp_rr.as_mut() {
                                            Some(context) => match context.protect(&bytes) {
                                                Ok(bytes) => bytes,
                                                Err(_) => continue,
                                            },
                                            None => bytes,
                                        };
                                        let _ = rtcp_pair.rtcp.send_to(&bytes, rtcp_target).await;
                                    }
                                }
                            }
                            continue;
                        }
                        result = rtcp_pair.rtcp.recv_buf_from(&mut buffer) => result,
                    };
                    let Ok((size, _)) = received else {
                        return;
                    };
                    let payload = buffer.split_to(size).freeze();
                    #[cfg(feature = "srtp")]
                    let payload = match srtcp_rr.as_mut() {
                        Some(context) => match context.unprotect(&payload) {
                            Ok(payload) => payload,
                            Err(_) => continue,
                        },
                        None => payload,
                    };
                    if let Ok(packets) = RtcpPacket::parse(payload)
                        && let Ok(Some(report)) = quality_report(
                            &rtcp_quality,
                            track_id,
                            clock_rate,
                            local_ssrc,
                            &packets,
                            options.rtcp_report_interval,
                        )
                        && let Ok(report) = report.try_encode()
                    {
                        #[cfg(feature = "srtp")]
                        let report = match srtcp_rr.as_mut() {
                            Some(context) => match context.protect(&report) {
                                Ok(report) => report,
                                Err(_) => continue,
                            },
                            None => report,
                        };
                        let _ = rtcp_pair.rtcp.send_to(&report, rtcp_target).await;
                    }
                }
            }));
        }
    }
    let peer = stream.peer_addr();
    let media_for_control = tx.clone();
    let (control_tx, control_rx) = mpsc::channel(16);
    let control_task_handle = tokio::spawn(control_task(
        ControlTransport::Owned(stream),
        control_rx,
        media_for_control,
        uri,
        session_id,
        cseq,
        options.credentials.clone(),
        options.request_timeout,
        effective_keep_alive(options.keep_alive_interval, session_timeout),
        id,
        options.event_sink.clone(),
        cancel.clone(),
    ));
    tasks.push(control_task_handle);
    drop(tx);
    let event_sink = options.event_sink.clone();
    emit_client_event(
        &event_sink,
        ClientEvent::Connected {
            id,
            transport: "udp",
            peer,
        },
    );
    tracing::info!(session_id = %id, %peer, transport = "udp", "RTSP client session established");
    Ok(PlaySession::new(SessionParts {
        description,
        capabilities,
        id,
        receiver: rx,
        control_tx: Some(control_tx),
        request_timeout: options.request_timeout,
        cancel,
        tasks,
        quality,
        keyframe_tx: Some(keyframe_tx),
    }))
}
