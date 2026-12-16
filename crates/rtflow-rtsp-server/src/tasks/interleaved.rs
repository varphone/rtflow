use super::*;
use crate::timed_writer::TimedWriter;

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_interleaved_sender_from(
    mount: Arc<Mount>,
    input: SenderInput,
    rtp_channel: u8,
    rtcp_channel: u8,
    track: TrackDescription,
    writer: Arc<Mutex<TimedWriter>>,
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
        let _bye = InterleavedByeGuard {
            writer: writer.clone(),
            channel: rtcp_channel,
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
        let mut ntp_clock: Option<RtpNtpClock> = None;
        let mut nack_cache = RetransmitCache::new(512);
        let mut rtx_sequence = 0u16;
        // One wire arena per access unit instead of one buffer per packet.
        let mut wire_frame = rtflow_rtp::WireFrame::new();
        // Reused across frames: the old code allocated a fresh batch buffer
        // per access unit and copied every packet into it a second time.
        let mut batch = BytesMut::new();
        let mut retransmit_batch = BytesMut::new();
        let mut nack_rx = mount.nack_requests.subscribe();
        let mut report_tick = tokio::time::interval(report_interval);
        report_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        report_tick.tick().await;
        let mount_cancel = mount.cancel_token();
        loop {
            let frame = if let Some(frame) = startup.pop_front() {
                if let Some(clock) = startup_clock {
                    let due = clock + frame.pts.saturating_sub(startup_base_pts);
                    tokio::time::sleep_until(due).await;
                } else {
                    startup_clock = Some(tokio::time::Instant::now());
                    startup_base_pts = frame.pts;
                }
                frame
            } else {
                tokio::select! {
                    biased;
                    _ = mount_cancel.cancelled() => {
                        // Mount unregistered or server shutting down.
                        return;
                    }
                    nack = nack_rx.recv() => match nack {
                        Ok(request) => {
                            if request.track_id != track.id {
                                continue;
                            }
                            retransmit_batch.clear();
                            for sequence in request.sequences {
                                let payload = if let Some(rtx) = rtx
                                    && let Some(original) = nack_cache.get_rtp(sequence)
                                {
                                    let payload = build_rtx_packet(&original, rtx, rtx_sequence);
                                    rtx_sequence = rtx_sequence.wrapping_add(1);
                                    crypto.protect_rtp(payload.clone()).unwrap_or(payload)
                                } else {
                                    let Some(payload) = nack_cache.get(sequence) else {
                                        continue;
                                    };
                                    payload
                                };
                                let Ok(length) = u16::try_from(payload.len()) else {
                                    continue;
                                };
                                retransmit_batch.extend_from_slice(&[b'$', rtp_channel]);
                                retransmit_batch.extend_from_slice(&length.to_be_bytes());
                                retransmit_batch.extend_from_slice(&payload);
                                mount.stats.add_rtp(1, payload.len() as u64);
                            }
                            if !retransmit_batch.is_empty()
                                && !write_interleaved(&writer, &retransmit_batch).await
                            {
                                return;
                            }
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                            mount.stats.add_dropped(count);
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => continue,
                    },
                    _ = report_tick.tick() => {
                        if sent_packets > 0
                            && let Some(clock) = ntp_clock.as_mut()
                            && let Ok(report) = encode_sender_report(
                                ssrc,
                                clock.ntp_for(last_rtp_timestamp),
                                last_rtp_timestamp,
                                sent_packets,
                                sent_octets,
                            )
                            && let Ok(report) = crypto.protect_rtcp(report)
                            && let Ok(wire) = (InterleavedFrame {
                                channel: rtcp_channel,
                                payload: report,
                            })
                            .try_encode()
                        {
                            if !write_interleaved(&writer, &wire).await {
                                return;
                            }
                            mount.stats.add_sender_reports(1);
                        }
                        continue;
                    }
                    result = receiver.recv() => match result {
                        Ok(frame) => {
                            if startup_keys.contains(&(frame.track_id, frame.rtp_timestamp)) {
                                continue;
                            }
                            frame
                        }
                        Err(rtflow_mount::FrameRecvError::Lagged(count)) => {
                            mount.stats.add_dropped(count as u64);
                            awaiting_key = track.kind == MediaKind::Video;
                            continue;
                        }
                        Err(rtflow_mount::FrameRecvError::Closed) => break,
                    }
                }
            };
            if frame.track_id != track.id || (awaiting_key && !frame.is_keyframe) {
                continue;
            }
            if frame.data.len() > mount.max_queued_bytes_per_session {
                mount.stats.add_dropped(1);
                awaiting_key = track.kind == MediaKind::Video;
                continue;
            }
            awaiting_key = false;
            let mut packets = match packetizer.packetize(&frame) {
                Ok(packets) => packets,
                Err(error) => {
                    mount.stats.add_dropped(1);
                    tracing::warn!(track = track.id, %error, "RTP packetization failed");
                    continue;
                }
            };
            let first_batch = sent_packets == 0;
            if packets.is_empty() {
                continue;
            }
            wire_frame.clear();
            let base = *timestamp_base.get_or_insert(packets[0].header.timestamp);
            let mut batch_packets = 0u64;
            let mut batch_octets = 0u64;
            let crypto_active = crypto.is_active();
            if crypto_active {
                // SRTP: protect each packet, then frame it into the reused
                // batch buffer (the protected payload is a new allocation
                // anyway, so it is copied once into the interleaved stream).
                for packet in &mut packets {
                    packet.header.sequence = sequence.fetch_add(1, Ordering::Relaxed);
                    // Rebase each sender to rtptime=0 (like the C implementation);
                    // RTP-Info can then describe the first packet exactly.
                    packet.header.timestamp = packet.header.timestamp.wrapping_sub(base);
                    wire_frame.push_packet(packet);
                }
                batch.clear();
                for (index, plain) in wire_frame.segments().iter().enumerate() {
                    let packet = &packets[index];
                    let payload_len = packet.payload.len() as u32;
                    let payload = match crypto.protect_rtp(plain.clone()) {
                        Ok(payload) => payload,
                        Err(error) => {
                            mount.stats.add_dropped(1);
                            tracing::warn!(track = track.id, %error, "SRTP protect failed");
                            continue;
                        }
                    };
                    let Ok(length) = u16::try_from(payload.len()) else {
                        mount.stats.add_dropped(1);
                        tracing::warn!(track = track.id, "interleaved frame too large");
                        continue;
                    };
                    batch.extend_from_slice(&[b'$', rtp_channel]);
                    batch.extend_from_slice(&length.to_be_bytes());
                    batch.extend_from_slice(&payload);
                    nack_cache.insert(packet.header.sequence, payload, Some(packet.clone()));
                    sent_packets = sent_packets.wrapping_add(1);
                    sent_octets = sent_octets.wrapping_add(payload_len);
                    last_rtp_timestamp = packet.header.timestamp;
                    if ntp_clock.is_none() {
                        ntp_clock = RtpNtpClock::new_with_anchor(
                            last_rtp_timestamp,
                            track.clock_rate,
                            anchor_ntp,
                            utc_offset_secs,
                        );
                    }
                    batch_packets = batch_packets.saturating_add(1);
                    batch_octets = batch_octets.saturating_add(u64::from(payload_len));
                }
                if !batch.is_empty() && !write_interleaved(&writer, &batch).await {
                    return;
                }
            } else {
                // Plain RTP: prefix each packet with its 4-byte interleaved
                // header inside the same arena, so the whole access unit is one
                // contiguous Bytes that goes out with a single write_all. The
                // old path copied every packet a second time into a per-frame
                // batch buffer and allocated that buffer on every frame.
                for packet in &mut packets {
                    packet.header.sequence = sequence.fetch_add(1, Ordering::Relaxed);
                    packet.header.timestamp = packet.header.timestamp.wrapping_sub(base);
                    let rtp_len = 12 + packet.payload.len();
                    let Ok(length) = u16::try_from(rtp_len) else {
                        mount.stats.add_dropped(1);
                        tracing::warn!(track = track.id, "interleaved frame too large");
                        continue;
                    };
                    wire_frame.push_bytes(&[b'$', rtp_channel, (length >> 8) as u8, length as u8]);
                    wire_frame.push_packet(packet);
                }
                let wire = wire_frame.freeze();
                let mut offset = 0usize;
                for packet in &packets {
                    let rtp_len = 12 + packet.payload.len();
                    if u16::try_from(rtp_len).is_err() {
                        continue;
                    }
                    offset += 4;
                    let start = offset;
                    offset += rtp_len;
                    let payload = wire.slice(start..offset);
                    let payload_len = packet.payload.len() as u32;
                    nack_cache.insert(packet.header.sequence, payload, Some(packet.clone()));
                    sent_packets = sent_packets.wrapping_add(1);
                    sent_octets = sent_octets.wrapping_add(payload_len);
                    last_rtp_timestamp = packet.header.timestamp;
                    if ntp_clock.is_none() {
                        ntp_clock = RtpNtpClock::new_with_anchor(
                            last_rtp_timestamp,
                            track.clock_rate,
                            anchor_ntp,
                            utc_offset_secs,
                        );
                    }
                    batch_packets = batch_packets.saturating_add(1);
                    batch_octets = batch_octets.saturating_add(u64::from(payload_len));
                }
                if !wire.is_empty() && !write_interleaved(&writer, &wire).await {
                    return;
                }
            }
            mount.stats.add_rtp(batch_packets, batch_octets);
            if first_batch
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
                && let Ok(wire) = (InterleavedFrame {
                    channel: rtcp_channel,
                    payload: report,
                })
                .try_encode()
            {
                if !write_interleaved(&writer, &wire).await {
                    return;
                }
                mount.stats.add_sender_reports(1);
            }
        }
    })
}
