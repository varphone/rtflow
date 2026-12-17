use super::*;

struct PublisherLease(Arc<Mount>);
impl Drop for PublisherLease {
    fn drop(&mut self) {
        self.0
            .publishers
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[allow(clippy::too_many_arguments)]
async fn retransmit_cached(
    cache: &RetransmitCache,
    socket: &tokio::net::UdpSocket,
    target: SocketAddr,
    sequences: &[u16],
    rtx: Option<rtflow_media::RtxConfig>,
    rtx_sequence: &mut u16,
    crypto: &mut MediaCrypto,
) -> (u32, u32) {
    let mut pending = Vec::with_capacity(sequences.len());
    for sequence in sequences {
        if let Some(rtx) = rtx
            && let Some(original) = cache.get_rtp(*sequence)
        {
            if let Ok(wire) = crypto.protect_rtp(build_rtx_packet(&original, rtx, *rtx_sequence)) {
                pending.push(wire);
                *rtx_sequence = rtx_sequence.wrapping_add(1);
            }
            continue;
        }
        if let Some(wire) = cache.get(*sequence) {
            pending.push(wire);
        }
    }
    let mut sent = rtflow_runtime::udp_batch::send_batch(socket, &pending, target)
        .await
        .unwrap_or(0)
        .min(pending.len());
    let mut octets = pending[..sent]
        .iter()
        .map(|packet| packet.len() as u32)
        .sum::<u32>();
    for packet in pending.iter().skip(sent) {
        if send_udp(socket, packet, target).await.is_ok() {
            sent += 1;
            octets = octets.wrapping_add(packet.len() as u32);
        }
    }
    (sent as u32, octets)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_udp_sender_from(
    mount: Arc<Mount>,
    input: SenderInput,
    pair: UdpPair,
    rtp_target: SocketAddr,
    rtcp_target: SocketAddr,
    track: TrackDescription,
    anchor_ntp: Option<u64>,
    utc_offset_secs: i64,
    report_interval: std::time::Duration,
    rtx: Option<rtflow_media::RtxConfig>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let SenderInput {
            mut receiver,
            startup,
            sequence,
            ssrc,
            mut crypto,
        } = input;
        // Frames the startup snapshot already delivered; the broadcast ring
        // will replay the same frames, so skip them.
        let startup_keys = startup_dedup_keys(&startup);
        let mut startup = VecDeque::from(startup);
        // Pace startup frames at their media rate so a burst of cached
        // frames does not slam the receiver all at once; the bounded
        // startup window (STARTUP_WINDOW) keeps this short.
        let mut startup_clock: Option<tokio::time::Instant> = None;
        let mut startup_base_pts = std::time::Duration::ZERO;
        let _bye = ByeGuard {
            pair: pair.clone(),
            target: rtcp_target,
            ssrc,
        };
        let mut packetizer = match Packetizer::new(
            track.codec,
            track.payload_type,
            ssrc,
            if track.codec == rtflow_media::Codec::Jpeg {
                60_000
            } else {
                1200
            },
        ) {
            Ok(value) => value.with_dimensions(
                u16::try_from(track.width.unwrap_or(0)).unwrap_or(0),
                u16::try_from(track.height.unwrap_or(0)).unwrap_or(0),
            ),
            Err(_) => return,
        };
        let mut awaiting_key = track.kind == MediaKind::Video;
        let mut sent_packets = 0u32;
        let mut sent_octets = 0u32;
        let mut last_rtp_timestamp = 0u32;
        let mut timestamp_base: Option<u32> = None;
        // One immediate SR on the first sent packet, then the periodic
        // `report_tick` below. Must live outside the per-frame loop: it was
        // reset for every frame, so UDP sent an SR (~64 B) at 30 Hz.
        let mut first_report_sent = false;
        let mut ntp_clock: Option<RtpNtpClock> = None;
        let mut nack_cache = RetransmitCache::new(512);
        let mut rtx_sequence = 0u16;
        // Per-frame scratch, reused across frames: one wire arena for the whole
        // access unit plus the (rare) SRTP-protected copies.
        let mut wire_frame = rtflow_rtp::WireFrame::new();
        let mut protected_frame: Vec<Bytes> = Vec::new();
        let mut meta: Vec<(u16, u32, u32)> = Vec::new();
        // Cache the protected bytes too: retransmitting an SRTP packet with
        // its original index is safe (the original was lost) and avoids
        // reusing the sender's keystream state.
        let retransmit = true;
        let mut rtcp_buffer = BytesMut::zeroed(2048);
        let mut report_tick = tokio::time::interval(report_interval);
        report_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        report_tick.tick().await;
        let mount_cancel = mount.cancel_token();
        loop {
            tokio::select! {
                biased;
                _ = mount_cancel.cancelled() => {
                    // Mount unregistered or server shutting down.
                    return;
                }
                _ = report_tick.tick() => {
                    if sent_packets > 0 {
                        let report = ntp_clock.as_mut().map(|clock| {
                            encode_sender_report(
                                ssrc,
                                clock.ntp_for(last_rtp_timestamp),
                                last_rtp_timestamp,
                                sent_packets,
                                sent_octets,
                            )
                        });
                        if let Some(Ok(report)) = report
                            && let Ok(report) = crypto.protect_rtcp(report)
                            && send_udp(&pair.rtcp, &report, rtcp_target).await.is_ok()
                        {
                            mount.stats.add_sender_reports(1);
                        }
                    }
                    // This task only *sends* media: RTCP semantics are one SR
                    // from us and RRs from the receiver. Receiver reports are
                    // produced by `spawn_udp_receiver` via
                    // `RtcpSession::poll_report`, so there is nothing to emit
                    // here (the previous branch was unreachable: its
                    // `last_sr_ntp` was never assigned).
                }
                report = pair.rtcp.recv_from(&mut rtcp_buffer) => {
                    let Ok((size, source)) = report else { return; };
                    if source != rtcp_target {
                        mount.stats.add_dropped(1);
                        continue;
                    }
                    let payload = bytes::Bytes::copy_from_slice(&rtcp_buffer[..size]);
                    let Ok(payload) = crypto.unprotect_rtcp(payload) else {
                        mount.stats.add_dropped(1);
                        continue;
                    };
                    if let Ok(packets) = RtcpPacket::parse(payload) {
                        let reports = packets
                            .iter()
                            .filter(|packet| {
                                matches!(
                                    packet,
                                    RtcpPacket::ReceiverReport { .. }
                                        | RtcpPacket::ReceiverReportWithReports { .. }
                                )
                            })
                            .count() as u64;
                        mount.stats.add_receiver_reports(reports);
                        if retransmit {
                            for packet in &packets {
                                let Some(requested) = packet.nack_sequences() else {
                                    continue;
                                };
                                let (packets, octets) = retransmit_cached(
                                    &nack_cache,
                                    &pair.rtp,
                                    rtp_target,
                                    &requested,
                                    rtx,
                                    &mut rtx_sequence,
                                    &mut crypto,
                                )
                                .await;
                                sent_packets = sent_packets.wrapping_add(packets);
                                sent_octets = sent_octets.wrapping_add(octets);
                            }
                        }
                        if packets.iter().any(|packet| {
                            matches!(
                                packet,
                                RtcpPacket::RtpFeedback { fmt: 1, .. }
                                    | RtcpPacket::PayloadFeedback { fmt: 1 | 4, .. }
                            )
                        }) {
                            mount.request_keyframe(track.id);
                        }
                    }
                }
                received = async {
                    match startup.pop_front() {
                        Some(frame) => {
                            // Pace startup frames at their media rate (see
                            // startup_clock above); live frames are not paced.
                            if let Some(clock) = startup_clock {
                                let due = clock + frame.pts.saturating_sub(startup_base_pts);
                                tokio::time::sleep_until(due).await;
                            } else {
                                startup_clock = Some(tokio::time::Instant::now());
                                startup_base_pts = frame.pts;
                            }
                            // Startup snapshot frames must NOT be filtered
                            // by the broadcast dedup below: the snapshot
                            // was already delivered through this sender.
                            Ok((frame, false))
                        }
                        None => receiver.recv().await.map(|frame| (frame, true)),
                    }
                } => {
                    let (frame, from_broadcast) = match received {
                        Ok(frame) => frame,
                        Err(rtflow_mount::FrameRecvError::Lagged(count)) => {
                            mount.stats.add_dropped(count as u64);
                            awaiting_key = track.kind == MediaKind::Video;
                            continue;
                        }
                        Err(rtflow_mount::FrameRecvError::Closed) => break,
                    };
                    // Skip broadcast duplicates of snapshot frames only;
                    // snapshot frames themselves are delivered as replayed.
                    if from_broadcast
                        && startup_keys.contains(&(frame.track_id, frame.rtp_timestamp))
                    {
                        continue;
                    }
                    if frame.track_id != track.id || (awaiting_key && !frame.is_keyframe) {
                        continue;
                    }
                    if frame.data.len() > mount.max_queued_bytes_per_session {
                        mount.stats.add_dropped(1);
                        awaiting_key = track.kind == MediaKind::Video;
                        continue;
                    }
                    awaiting_key = false;
                    let mut consecutive_send_failures = 0u32;
                    let mut packets = match packetizer.packetize(&frame) {
                        Ok(packets) => packets,
                        Err(error) => {
                            mount.stats.add_dropped(1);
                            tracing::warn!(track = track.id, %error, "RTP packetization failed");
                            continue;
                        }
                    };
                    if packets.is_empty() {
                        continue;
                    }
                    {
                        // Pack the whole access unit into one buffer. Building
                        // a fresh `BytesMut` per packet (then `split().freeze()`)
                        // reallocates on every packet after the first, because a
                        // split buffer is shared and cannot reuse its tail.
                        wire_frame.clear();
                        meta.clear();
                        let base = *timestamp_base.get_or_insert(packets[0].header.timestamp);
                        for packet in &mut packets {
                            packet.header.sequence = sequence.fetch_add(1, Ordering::Relaxed);
                            // Rebase each sender to rtptime=0 so RTP-Info and
                            // the first packet agree (C does the same).
                            packet.header.timestamp = packet.header.timestamp.wrapping_sub(base);
                        }
                        for packet in &packets {
                            meta.push((
                                packet.header.sequence,
                                packet.payload.len() as u32,
                                packet.header.timestamp,
                            ));
                            wire_frame.push_packet(packet);
                        }
                        let batch: &[Bytes] = if crypto.is_active() {
                            protected_frame.clear();
                            let mut failure = None;
                            for plain in wire_frame.segments() {
                                match crypto.protect_rtp(plain.clone()) {
                                    Ok(protected) => protected_frame.push(protected),
                                    Err(error) => {
                                        failure = Some(error);
                                        break;
                                    }
                                }
                            }
                            if let Some(error) = failure {
                                mount.stats.add_dropped(1);
                                tracing::warn!(track = track.id, %error, "SRTP protect failed");
                                continue;
                            }
                            &protected_frame
                        } else {
                            wire_frame.segments()
                        };
                        let batched = rtflow_runtime::udp_batch::send_batch(
                            &pair.rtp,
                            batch,
                            rtp_target,
                        )
                        .await
                        .unwrap_or(0)
                        .min(batch.len());
                        let mut frame_packets = 0u64;
                        let mut frame_octets = 0u64;
                        for (index, &(sequence_number, payload_len, timestamp)) in
                            meta.iter().enumerate()
                        {
                            if index >= batched
                                && send_udp(&pair.rtp, &batch[index], rtp_target)
                                    .await
                                    .is_err()
                            {
                                consecutive_send_failures =
                                    consecutive_send_failures.saturating_add(1);
                                if consecutive_send_failures >= 100 {
                                    tracing::warn!(
                                        %rtp_target,
                                        "RTP sender giving up after 100 consecutive send failures"
                                    );
                                    return;
                                }
                                continue;
                            }
                            consecutive_send_failures = 0;
                            if retransmit {
                                nack_cache.insert(
                                    sequence_number,
                                    batch[index].clone(),
                                    Some(packets[index].clone()),
                                );
                            }
                            sent_packets = sent_packets.wrapping_add(1);
                            sent_octets = sent_octets.wrapping_add(payload_len);
                            last_rtp_timestamp = timestamp;
                            if ntp_clock.is_none() {
                                ntp_clock = RtpNtpClock::new_with_anchor(
                                    last_rtp_timestamp,
                                    track.clock_rate,
                                    anchor_ntp,
                                    utc_offset_secs,
                                );
                            }
                            frame_packets = frame_packets.saturating_add(1);
                            frame_octets = frame_octets.saturating_add(u64::from(payload_len));
                            if !first_report_sent
                                && sent_packets > 0
                                && let Some(clock) = ntp_clock.as_mut()
                                && let Ok(report) = encode_sender_report(
                                    ssrc,
                                    clock.ntp_for(last_rtp_timestamp),
                                    last_rtp_timestamp,
                                    sent_packets,
                                    sent_octets,
                                )
                                && let Ok(report) = crypto.protect_rtcp(report)
                                && send_udp(&pair.rtcp, &report, rtcp_target).await.is_ok()
                            {
                                mount.stats.add_sender_reports(1);
                                first_report_sent = true;
                            }
                        }
                        mount.stats.add_rtp(frame_packets, frame_octets);
                    }
                }
            }
        }
    })
}

pub(crate) struct PublisherUdpReceiver {
    mount: Arc<Mount>,
    track: TrackDescription,
    crypto: MediaCrypto,
    depacketizer: Depacketizer,
    session: Option<RtcpSession>,
    pending_sender_report: Option<u64>,
    accepted_rtp: Option<SocketAddr>,
    accepted_rtcp: Option<SocketAddr>,
    expected_ip: std::net::IpAddr,
    report_interval: std::time::Duration,
    local_ssrc: u32,
    activity: Arc<std::sync::atomic::AtomicU64>,
    last_activity_mark: Option<tokio::time::Instant>,
}

impl PublisherUdpReceiver {
    fn new(
        mount: Arc<Mount>,
        track: TrackDescription,
        crypto: MediaCrypto,
        expected_rtp: SocketAddr,
        report_interval: std::time::Duration,
        activity: Arc<std::sync::atomic::AtomicU64>,
    ) -> Self {
        let local_ssrc = 0x5254_0000 | u32::from(track.id);
        Self {
            mount,
            depacketizer: Depacketizer::new(track.codec, track.id, track.clock_rate),
            track,
            crypto,
            session: None,
            pending_sender_report: None,
            accepted_rtp: None,
            accepted_rtcp: None,
            expected_ip: expected_rtp.ip(),
            report_interval,
            local_ssrc,
            activity,
            last_activity_mark: None,
        }
    }

    /// Activity is consumed by the stale-publisher watchdog at second-scale
    /// granularity; avoid a SystemTime clock read on every received packet.
    fn mark_activity(&mut self, now: tokio::time::Instant) {
        if self.last_activity_mark.is_some_and(|last| {
            now.saturating_duration_since(last) < std::time::Duration::from_millis(100)
        }) {
            return;
        }
        self.last_activity_mark = Some(now);
        self.activity.store(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    fn admit_rtp(&mut self, source: SocketAddr) -> bool {
        if source.ip() != self.expected_ip {
            return false;
        }
        match self.accepted_rtp {
            Some(expected) => expected == source,
            None => {
                self.accepted_rtp = Some(source);
                true
            }
        }
    }

    fn admit_rtcp(&mut self, source: SocketAddr) -> bool {
        if source.ip() != self.expected_ip {
            return false;
        }
        match self.accepted_rtcp {
            Some(expected) => expected == source,
            None => {
                self.accepted_rtcp = Some(source);
                true
            }
        }
    }

    fn on_rtp(&mut self, source: SocketAddr, wire: Bytes, now: tokio::time::Instant) {
        if !self.admit_rtp(source) {
            self.mount.stats.add_dropped(1);
            return;
        }
        self.mark_activity(now);
        let payload = match self.crypto.unprotect_rtp(wire) {
            Ok(payload) => payload,
            Err(_) => {
                self.mount.stats.add_dropped(1);
                return;
            }
        };
        let packet = match RtpPacket::parse(payload) {
            Ok(packet) => packet,
            Err(_) => {
                self.mount.stats.add_dropped(1);
                return;
            }
        };
        if packet.header.payload_type != self.track.payload_type
            && !(packet.header.payload_type >= 96 && self.track.payload_type >= 96)
            && !matches!(
                self.track.codec,
                rtflow_media::Codec::H263 | rtflow_media::Codec::Jpeg
            )
        {
            self.mount.stats.add_dropped(1);
            return;
        }
        if let Some(session) = self.session.as_mut() {
            if session.on_rtp(&packet, now).is_err() {
                self.mount.stats.add_dropped(1);
                return;
            }
        } else {
            let cname = format!("rtflow-{}", self.mount.id);
            let mut session = match RtcpSession::new(
                self.local_ssrc,
                packet.header.ssrc,
                self.track.clock_rate,
                cname,
                self.report_interval,
                now,
            ) {
                Ok(session) => session,
                Err(_) => {
                    self.mount.stats.add_dropped(1);
                    return;
                }
            };
            if let Some(ntp) = self.pending_sender_report.take() {
                session.on_rtcp(
                    &rtflow_rtcp::Packet::SenderReport {
                        ssrc: packet.header.ssrc,
                        ntp,
                        rtp_timestamp: packet.header.timestamp,
                        packets: 0,
                        octets: 0,
                    },
                    now,
                );
            }
            if session.on_rtp(&packet, now).is_err() {
                self.mount.stats.add_dropped(1);
                return;
            }
            self.session = Some(session);
        }
        // RTP is already parsed once; the depacketizer needs the original
        // packet. Re-parsing would copy, so feed the parsed packet directly.
        match self.depacketizer.push(packet) {
            Ok(frames) => {
                for frame in frames {
                    if self.mount.publish_cached(frame).is_ok() {
                        self.mount.stats.add_accepted(1);
                    } else {
                        self.mount.stats.add_dropped(1);
                    }
                }
            }
            Err(_) => {
                self.mount.stats.add_dropped(1);
            }
        }
    }

    fn on_rtcp(&mut self, source: SocketAddr, wire: Bytes, now: tokio::time::Instant) {
        if !self.admit_rtcp(source) {
            self.mount.stats.add_dropped(1);
            return;
        }
        self.mark_activity(now);
        let payload = match self.crypto.unprotect_rtcp(wire) {
            Ok(payload) => payload,
            Err(_) => {
                self.mount.stats.add_dropped(1);
                return;
            }
        };
        let Ok(packets) = RtcpPacket::parse(payload) else {
            self.mount.stats.add_dropped(1);
            return;
        };
        let sender_reports = packets
            .iter()
            .filter(|packet| {
                matches!(
                    packet,
                    RtcpPacket::SenderReport { .. } | RtcpPacket::SenderReportWithReports { .. }
                )
            })
            .count() as u64;
        if sender_reports > 0 {
            self.mount
                .stats
                .add_publisher_sender_reports(sender_reports);
        }
        if let Some(session) = self.session.as_mut() {
            for packet in &packets {
                session.on_rtcp(packet, now);
            }
        } else if let Some(ntp) = packets.iter().find_map(|packet| match packet {
            RtcpPacket::SenderReport { ntp, .. }
            | RtcpPacket::SenderReportWithReports { ntp, .. } => Some(*ntp),
            _ => None,
        }) {
            self.pending_sender_report = Some(ntp);
        }
        if packets.iter().any(|packet| {
            matches!(
                packet,
                RtcpPacket::RtpFeedback { fmt: 1, .. }
                    | RtcpPacket::PayloadFeedback { fmt: 1 | 4, .. }
            )
        }) {
            self.mount.request_keyframe(self.track.id);
        }
    }

    fn report(&mut self, now: tokio::time::Instant) -> Option<Bytes> {
        let session = self.session.as_mut()?;
        let packet = session.poll_report(now).ok().flatten()?;
        let wire = packet.try_encode().ok()?;
        self.crypto.protect_rtcp(wire).ok()
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_udp_receiver(
    mount: Arc<Mount>,
    pair: UdpPair,
    expected_rtp_source: SocketAddr,
    rtcp_target: SocketAddr,
    track: TrackDescription,
    crypto: MediaCrypto,
    report_interval: std::time::Duration,
    activity: Arc<std::sync::atomic::AtomicU64>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if !matches!(mount.config, MountConfig::Publisher { .. }) {
            return;
        }
        mount
            .publishers
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let _lease = PublisherLease(mount.clone());
        let mux = Arc::ptr_eq(&pair.rtp, &pair.rtcp);
        let mut receiver = PublisherUdpReceiver::new(
            mount.clone(),
            track,
            crypto,
            expected_rtp_source,
            report_interval,
            activity,
        );
        let mut rtp_buffer = BytesMut::with_capacity(65_536);
        let mut rtcp_buffer = BytesMut::with_capacity(2_048);
        let mut report_tick = tokio::time::interval(report_interval);
        report_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        report_tick.tick().await;
        let socket = if mux {
            pair.rtp.clone()
        } else {
            pair.rtcp.clone()
        };
        loop {
            // recv_buf_from advances the BytesMut cursor with the datagram;
            // split_to(size).freeze() hands that slab slice downstream without
            // copying the payload. Reserve before every receive so a large
            // datagram is never truncated after earlier slices were handed out.
            rtp_buffer.reserve(65_536);
            rtcp_buffer.reserve(2_048);
            if mux {
                tokio::select! {
                    biased;
                    _ = report_tick.tick() => {
                        if let Some(report) = receiver.report(tokio::time::Instant::now())
                            && send_udp(&socket, &report, rtcp_target).await.is_ok()
                        {
                            mount.stats.add_receiver_reports(1);
                        }
                    }
                    result = pair.rtp.recv_buf_from(&mut rtp_buffer) => {
                        let Ok((size, source)) = result else { break; };
                        let wire = rtp_buffer.split_to(size).freeze();
                        if wire.get(1).is_some_and(|byte| (192..=223).contains(byte)) {
                            receiver.on_rtcp(source, wire, tokio::time::Instant::now());
                        } else {
                            receiver.on_rtp(source, wire, tokio::time::Instant::now());
                        }
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = report_tick.tick() => {
                        if let Some(report) = receiver.report(tokio::time::Instant::now())
                            && send_udp(&pair.rtcp, &report, rtcp_target).await.is_ok()
                        {
                            mount.stats.add_receiver_reports(1);
                        }
                    }
                    result = pair.rtp.recv_buf_from(&mut rtp_buffer) => {
                        let Ok((size, source)) = result else { break; };
                        let wire = rtp_buffer.split_to(size).freeze();
                        receiver.on_rtp(source, wire, tokio::time::Instant::now());
                    }
                    result = pair.rtcp.recv_buf_from(&mut rtcp_buffer) => {
                        let Ok((size, source)) = result else { break; };
                        let wire = rtcp_buffer.split_to(size).freeze();
                        receiver.on_rtcp(source, wire, tokio::time::Instant::now());
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{MediaCrypto, RetransmitCache, retransmit_cached};
    use bytes::Bytes;

    #[test]
    fn rtp_cache_retains_recent_packets_and_evicts_oldest() {
        let mut cache = RetransmitCache::new(2);
        cache.insert(1, Bytes::from_static(b"one"), None);
        cache.insert(2, Bytes::from_static(b"two"), None);
        assert_eq!(cache.get(1).as_deref(), Some(&b"one"[..]));
        cache.insert(3, Bytes::from_static(b"three"), None);
        assert!(cache.get(1).is_none());
        assert_eq!(cache.get(2).as_deref(), Some(&b"two"[..]));
        assert_eq!(cache.get(3).as_deref(), Some(&b"three"[..]));
    }

    #[test]
    fn rtx_packet_carries_original_sequence_in_osn() {
        let original = rtflow_rtp::RtpPacket {
            header: rtflow_rtp::RtpHeader {
                marker: true,
                payload_type: 96,
                sequence: 100,
                timestamp: 9000,
                ssrc: 7,
            },
            payload: bytes::Bytes::from_static(b"payload"),
        };
        let rtx = rtflow_media::RtxConfig {
            payload_type: 97,
            ssrc: 99,
            apt: 96,
        };
        let wire = super::build_rtx_packet(&original, rtx, 5);
        let parsed = rtflow_rtp::RtpPacket::parse(wire).unwrap();
        assert_eq!(parsed.header.payload_type, 97);
        assert_eq!(parsed.header.sequence, 5);
        assert_eq!(parsed.header.timestamp, 9000);
        assert_eq!(parsed.header.ssrc, 99);
        assert_eq!(&parsed.payload[..2], &100u16.to_be_bytes());
        assert_eq!(&parsed.payload[2..], b"payload");
    }

    #[tokio::test]
    async fn retransmit_cache_sends_requested_packets() {
        let receiver = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let sender = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = receiver.local_addr().unwrap();
        let mut cache = RetransmitCache::new(8);
        cache.insert(7, Bytes::from_static(b"packet"), None);
        let (packets, octets) = retransmit_cached(
            &cache,
            &sender,
            target,
            &[7, 8],
            None,
            &mut 0,
            &mut MediaCrypto::default(),
        )
        .await;
        assert_eq!((packets, octets), (1, 6));
        let mut buffer = [0u8; 32];
        let (size, _) = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            receiver.recv_from(&mut buffer),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&buffer[..size], b"packet");
    }

    #[test]
    fn rtp_cache_evicts_by_byte_budget() {
        let mut cache = RetransmitCache::new(16);
        let megabyte = Bytes::from(vec![0u8; 1024 * 1024]);
        cache.insert(1, megabyte.clone(), None);
        cache.insert(2, megabyte.clone(), None);
        cache.insert(3, megabyte, None);
        assert!(cache.get(1).is_none());
        assert!(cache.get(2).is_some());
        assert!(cache.get(3).is_some());
    }

    #[test]
    fn rtp_cache_normalizes_zero_capacity_without_panicking() {
        let mut cache = RetransmitCache::new(0);
        cache.insert(7, Bytes::from_static(b"packet"), None);
        assert!(cache.get(7).is_some());
    }
}
