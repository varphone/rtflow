use super::connection::ConnState;
use super::*;

mod handshake;
use crate::packet::{
    AckFields, ControlPacket, ack_packet, encode_control_packet, keepalive_packet, nak_packet,
    shutdown_packet,
};

impl SrtServer {
    /// Periodic ACK/NAK/keepalive/timeout processing.
    pub(super) async fn maintenance(
        &self,
        connections: &mut HashMap<SocketAddr, SrtConnection>,
        _ack_seq_counter: &mut u32,
    ) {
        let now = Instant::now();

        // Expire unredeemed SYN cookies so a flood of inductions cannot grow
        // the table.
        {
            let mut pending = self
                .pending_cookies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.retain(|_, cookie| cookie.issued_at.elapsed() <= COOKIE_TTL);
        }

        let mut expired = Vec::new();
        let mut cancelled_mounts = Vec::new();
        for (peer, conn) in connections.iter_mut() {
            let mount_cancelled = conn
                .mount
                .as_ref()
                .is_some_and(|mount| mount.cancel.is_cancelled());
            if mount_cancelled {
                cancelled_mounts.push(*peer);
            }
            if now.duration_since(conn.last_recv_time) > self.config.peer_idle_timeout
                || mount_cancelled
            {
                expired.push(*peer);
                continue;
            }
            if conn.state != ConnState::Established {
                continue;
            }
            let timestamp = conn.start_time.elapsed().as_micros() as u32;

            // Keepalive when the connection has been quiet.
            if now.duration_since(conn.last_sent_time) >= self.config.keepalive_interval {
                let keepalive = keepalive_packet(conn.peer_socket_id, timestamp);
                self.send_control(&keepalive, *peer).await;
                conn.last_sent_time = now;
                conn.last_keepalive_time = now;
            }

            // Release play-time packets (TLPKTDROP may skip missing ones).
            let skipped_before = conn.tsbpd.skipped_count();
            let ready = conn.tsbpd.pop_ready();
            if !ready.is_empty() {
                conn.ack_pending = true;
            }
            let skipped_delta = conn.tsbpd.skipped_count().saturating_sub(skipped_before);
            if !ready.is_empty() {
                for pkt in ready {
                    conn.demuxer.push(&pkt.payload);
                }
                self.deliver_units(conn, *peer).await;
            }
            if skipped_delta > 0 {
                #[cfg(feature = "metrics")]
                if let Some(metrics) = &self.config.metrics {
                    use std::sync::atomic::Ordering;
                    // skipped_count() is cumulative: count only the new skips
                    // so the process metric is not repeatedly over-counted.
                    metrics
                        .srt_skipped_packets
                        .fetch_add(skipped_delta, Ordering::Relaxed);
                }
                // Fake ACK: tell the sender we moved past the gap so it can
                // release its retransmission buffer.
                self.send_ack(conn, *peer, timestamp).await;
            }

            // Loss reports (NAK) for gaps that may still be recovered. A
            // changed loss set is reported at the configured cadence; repeats
            // for the same unchanged set back off exponentially instead of
            // re-sending identical NAKs every interval (NAK storms).
            // detect_losses() walks the whole reorder buffer, so throttle it
            // to at most the NAK cadence (capped at 20ms) instead of every
            // 10ms maintenance tick.
            let scan_interval = Duration::from_millis(self.config.nak_interval_ms.clamp(1, 20));
            if now.duration_since(conn.last_loss_scan) >= scan_interval {
                conn.last_loss_scan = now;
                let losses = conn.tsbpd.detect_losses();
                if losses.is_empty() {
                    conn.last_nak_losses.clear();
                    conn.nak_repeats = 0;
                } else {
                    let changed = losses != conn.last_nak_losses;
                    let interval = if changed {
                        Duration::from_millis(self.config.nak_interval_ms.max(1))
                    } else {
                        crate::connection::nak_retry_interval(
                            self.config.nak_interval_ms,
                            conn.nak_repeats,
                        )
                    };
                    if now.duration_since(conn.last_nak_time) >= interval {
                        debug!(peer = %peer, ranges = losses.len(), first = losses.first().map_or(0, |loss| loss.0), last = losses.first().map_or(0, |loss| loss.1), changed, "SRT: sending NAK");
                        let nak = nak_packet(&losses, conn.peer_socket_id, timestamp);
                        self.send_control(&nak, *peer).await;
                        conn.last_nak_losses = losses.clone();
                        conn.last_nak_time = now;
                        if changed {
                            conn.nak_repeats = 0;
                            #[cfg(feature = "metrics")]
                            if let Some(metrics) = &self.config.metrics {
                                use std::sync::atomic::Ordering;
                                let total: u64 = losses
                                    .iter()
                                    .map(|(start, end)| {
                                        u64::from(tsbpd::seq_distance(*start, *end).wrapping_add(1))
                                    })
                                    .sum();
                                metrics.srt_loss_packets.fetch_add(total, Ordering::Relaxed);
                            }
                        } else {
                            conn.nak_repeats = conn.nak_repeats.saturating_add(1).min(6);
                        }
                    }
                }
            }

            // Full ACK cadence.
            if (conn.pkts_since_ack > 0 || conn.ack_pending)
                && now.duration_since(conn.last_ack_time).as_millis()
                    >= u128::from(self.config.ack_interval_ms)
            {
                self.send_ack(conn, *peer, timestamp).await;
            }
        }

        // Refresh the monitoring snapshot before dropping expired entries so
        // callers see the final counters once, then they disappear.
        let snapshot: Vec<SrtConnectionStats> = connections
            .iter()
            .map(|(peer, conn)| {
                let stats = conn.tsbpd.stats();
                SrtConnectionStats {
                    peer: *peer,
                    stream_id: conn.stream_id.clone(),
                    mount: conn.mount_path.clone(),
                    encrypted: conn.crypto.is_some(),
                    latency_ms: conn.latency_ms,
                    rtt_us: conn.rtt_us,
                    packets_received: conn.packets_received,
                    bytes_received: conn.bytes_received,
                    bytes_sent: 0,
                    delivered: stats.delivered,
                    skipped: stats.skipped,
                    loss_events: stats.loss_events,
                    retransmitted: conn.retransmitted,
                    undecryptable: conn.undecryptable,
                    duration_secs: conn.start_time.elapsed().as_secs(),
                    srt_version: conn.peer_caps.srt_version,
                }
            })
            .collect();
        *self
            .stats
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;

        for peer in expired {
            warn!(peer = %peer, "SRT: connection timed out or mount removed");
            if let Some(conn) = connections.get_mut(&peer) {
                if cancelled_mounts.contains(&peer) {
                    let timestamp = conn.start_time.elapsed().as_micros() as u32;
                    self.send_control(&shutdown_packet(conn.peer_socket_id, timestamp), peer)
                        .await;
                }
                self.log_connection_stats(conn, peer, "timeout");
                self.retire_connection_mount(conn, "timeout");
            }
            connections.remove(&peer);
        }
    }

    async fn send_control(&self, packet: &ControlPacket, peer: SocketAddr) {
        let encoded = encode_control_packet(packet);
        if let Err(error) = self.socket.send_to(&encoded, peer).await {
            debug!(peer = %peer, %error, "SRT: control packet send failed");
        }
    }

    /// Send a full ACK and arm the RTT probe.
    async fn send_ack(&self, conn: &mut SrtConnection, peer: SocketAddr, timestamp: u32) {
        conn.ack_seq = conn.ack_seq.wrapping_add(1).max(1);
        let elapsed = conn.start_time.elapsed().as_secs_f64().max(0.001);
        let packet_rate = (conn.packets_received as f64 / elapsed) as u32;
        let byte_rate = (conn.bytes_received as f64 / elapsed) as u32;
        let available = conn
            .tsbpd
            .capacity()
            .saturating_sub(conn.tsbpd.buffered_count());
        let fields = AckFields {
            ack_sequence: conn.ack_seq,
            last_ack_sequence: conn.tsbpd.ack_number(),
            rtt_us: conn.rtt_us,
            rtt_var_us: conn.rtt_var_us,
            available_buffer: available as u32,
            packet_rate,
            link_capacity: packet_rate,
            byte_rate,
        };
        let ack = ack_packet(&fields, conn.peer_socket_id, timestamp);
        self.send_control(&ack, peer).await;
        conn.last_ack_time = Instant::now();
        conn.pkts_since_ack = 0;
        conn.ack_pending = false;
        conn.last_ack_sent = Some((conn.ack_seq, Instant::now()));
    }

    pub(super) async fn handle_data(
        &self,
        data_pkt: &packet::DataPacket,
        peer: SocketAddr,
        connections: &mut HashMap<SocketAddr, SrtConnection>,
    ) {
        let Some(conn) = connections.get_mut(&peer) else {
            debug!(peer = %peer, "SRT: data from unknown peer");
            return;
        };
        conn.last_recv_time = Instant::now();
        if conn.state != ConnState::Established {
            return;
        }
        // The destination socket id must be the one we assigned in the
        // conclusion response; anything else belongs to another connection.
        if data_pkt.retransmitted {
            conn.retransmitted = conn.retransmitted.saturating_add(1);
        }
        if data_pkt.socket_id != conn.local_socket_id {
            debug!(
                peer = %peer,
                socket_id = data_pkt.socket_id,
                expected = conn.local_socket_id,
                "SRT: data for a different socket id"
            );
            return;
        }

        let mut payload = data_pkt.payload.clone();
        match (&mut conn.crypto, data_pkt.key_flags & 0x03) {
            (Some(crypto), 1..=3) => {
                let mut buffer = payload.to_vec();
                if !crypto.decrypt(data_pkt.sequence, data_pkt.key_flags, &mut buffer) {
                    conn.undecryptable = conn.undecryptable.saturating_add(1);
                    debug!(
                        peer = %peer,
                        sequence = data_pkt.sequence,
                        "SRT: undecryptable data packet"
                    );
                    return;
                }
                payload = bytes::Bytes::from(buffer);
            }
            (Some(_), _) => {
                // A secured link's legitimate data always carries KK bits.
                conn.undecryptable = conn.undecryptable.saturating_add(1);
                debug!(peer = %peer, "SRT: cleartext packet on an encrypted link");
                return;
            }
            (None, 0) => {}
            (None, _) => {
                conn.undecryptable = conn.undecryptable.saturating_add(1);
                debug!(peer = %peer, "SRT: encrypted packet without key material");
                return;
            }
        }

        let accepted = conn.tsbpd.push(
            data_pkt.sequence,
            payload,
            data_pkt.timestamp,
            data_pkt.retransmitted,
        );
        if accepted {
            conn.pkts_since_ack = conn.pkts_since_ack.saturating_add(1);
            conn.packets_received = conn.packets_received.saturating_add(1);
            conn.bytes_received = conn
                .bytes_received
                .saturating_add(data_pkt.payload.len() as u64);
        }

        let skipped_before = conn.tsbpd.skipped_count();
        let ready = conn.tsbpd.pop_ready();
        if !ready.is_empty() {
            conn.ack_pending = true;
            for pkt in ready {
                conn.demuxer.push(&pkt.payload);
            }
            self.deliver_units(conn, peer).await;
        }
        if conn.tsbpd.skipped_count() > skipped_before {
            let timestamp = conn.start_time.elapsed().as_micros() as u32;
            self.send_ack(conn, peer, timestamp).await;
        }
    }

    /// Deliver completed access units from the demuxer to the mount.
    pub(super) async fn deliver_units(&self, conn: &mut SrtConnection, peer: SocketAddr) {
        let units = conn.demuxer.take_units();
        if units.is_empty() {
            return;
        }

        if !conn.mount_registered {
            if let Some(desc) = conn.demuxer.description() {
                let track_ids: Vec<u8> = desc.tracks.iter().map(|track| track.id).collect();
                let mount_path = mount_path_for(&conn.stream_id, peer);
                let config = MountConfig::Publisher {
                    description: desc,
                    allow_replace_after_disconnect: true,
                };
                match self.mounts.register(mount_path.clone().into(), config) {
                    Ok(handle) => {
                        info!("SRT: registered mount {mount_path}");
                        #[cfg(feature = "metrics")]
                        if let Some(metrics) = &self.config.metrics {
                            use std::sync::atomic::Ordering;
                            metrics.srt_streams_active.fetch_add(1, Ordering::Relaxed);
                        }
                        conn.mount_path = Some(mount_path);
                        conn.mount_registered = true;
                        conn.registered_track_ids = track_ids;
                        conn.mount = Some(handle.mount().clone());
                        match handle.publisher() {
                            Ok(publisher) => {
                                for unit in units {
                                    let _ = publisher.push(unit);
                                }
                                // Keep the lease: mount snapshots and the
                                // recording supervisor use publisher_connected.
                                conn.publisher = Some(publisher);
                            }
                            Err(error) => warn!(%error, "SRT: publisher attach failed"),
                        }
                    }
                    Err(error) => warn!(%error, "SRT: failed to register mount"),
                }
            }
        } else if let Some(mount) = &conn.mount {
            // Tracks discovered after registration (late PMT entries,
            // synthetic caption tracks) must reach the mount
            // description, or consumers never learn they exist.
            if conn.demuxer.track_count() != conn.registered_track_ids.len()
                && let Some(desc) = conn.demuxer.description()
            {
                let track_ids: Vec<u8> = desc.tracks.iter().map(|track| track.id).collect();
                if track_ids != conn.registered_track_ids {
                    if mount.update_description(desc).is_ok() {
                        info!("SRT: mount description updated tracks={track_ids:?}");
                    }
                    conn.registered_track_ids = track_ids;
                }
            }
            for unit in units {
                let _ = mount.publish_cached(unit);
            }
        }
    }
}

/// Mount path for a Stream ID: strip the authentication query and any
/// `#!::` key-value wrapper (`r=` is the resource).
pub(super) fn mount_path_for(stream_id: &Option<String>, peer: SocketAddr) -> String {
    let Some(stream_id) = stream_id else {
        return format!("/srt/{}", peer.port());
    };
    let resource = parse_stream_id_string(stream_id);
    let path = resource.split('?').next().unwrap_or(&resource);
    if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    }
}

/// Extract the resource from an SRT Stream ID (`live/cam?token=...` or
/// `#!::u=user,r=live/cam,h=host`).
pub(super) fn parse_stream_id_string(stream_id: &str) -> String {
    let Some(kv) = stream_id.strip_prefix("#!::") else {
        return stream_id.to_owned();
    };
    for pair in kv.split(',') {
        if let Some(resource) = pair.strip_prefix("r=") {
            return resource.to_owned();
        }
    }
    kv.to_owned()
}

/// Parse the (first, last) sequence range of a DROPREQ packet.
fn drop_request_range(packet: &ControlPacket) -> Option<(u32, u32)> {
    if packet.data.len() < 8 {
        return None;
    }
    let first = u32::from_be_bytes(packet.data.get(0..4)?.try_into().ok()?) & 0x7FFF_FFFF;
    let last = u32::from_be_bytes(packet.data.get(4..8)?.try_into().ok()?) & 0x7FFF_FFFF;
    Some((first, last))
}
