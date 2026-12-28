//! 媒体发送：RTP 打包、启动缓存裁剪、SR/NACK/PLI 处理（会话播放循环）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use rtc::peer_connection::state::RTCIceConnectionState;
use rtc::rtcp::payload_feedbacks::{
    full_intra_request::FullIntraRequest, picture_loss_indication::PictureLossIndication,
};
use rtc::rtp::extension::HeaderExtension;
use rtc::rtp::extension::transport_cc_extension::TransportCcExtension;
use rtc::rtp::header::Header as RtpHeader;
use rtc::rtp::packet::Packet as RtpPacket;
use rtc::rtp_transceiver::rtp_sender::RtpCodecKind;
use rtc::shared::marshal::{Marshal, MarshalSize};
use rtc_rtcp::receiver_report::ReceiverReport;
use rtc_rtcp::sender_report::SenderReport;
use rtc_rtcp::transport_feedbacks::transport_layer_cc::{
    PacketStatusChunk, RecvDelta, SymbolTypeTcc, TransportLayerCc,
};
use rtc_rtcp::transport_feedbacks::transport_layer_nack::TransportLayerNack;
use tokio::sync::RwLock;
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::peer_connection::PeerConnection;

use crate::session::{SessionRegistry, WebrtcSession};
use crate::transport::PcState;
use rtflow_media::Codec;
use rtflow_mount::MountRegistry;
use rtflow_rtp::Packetizer;

/// Fixed-size RTP retransmission ring indexed by sequence number.
///
/// The window is the last 256 sent sequence numbers; sequence space wrap is
/// handled by the index mask and the stored sequence check. NACK lookups are
/// O(1) instead of a linear scan over every buffered packet.
struct SentPackets {
    slots: Vec<Option<RtpPacket>>,
}

impl SentPackets {
    const WINDOW: usize = 256;

    fn new() -> Self {
        Self {
            slots: (0..Self::WINDOW).map(|_| None).collect(),
        }
    }

    fn index(sequence: u16) -> usize {
        usize::from(sequence) & (Self::WINDOW - 1)
    }

    fn insert(&mut self, packet: RtpPacket) {
        let index = Self::index(packet.header.sequence_number);
        if let Some(slot) = self.slots.get_mut(index) {
            *slot = Some(packet);
        }
    }

    fn get(&self, sequence: u16) -> Option<&RtpPacket> {
        self.slots
            .get(Self::index(sequence))?
            .as_ref()
            .filter(|packet| packet.header.sequence_number == sequence)
    }
}

/// Send instants keyed by transport-wide sequence number (the value
/// stamped into every packet transport-cc extension), for the
/// delay-based estimator. Ring indexed by sequence like SentPackets.
struct TransportSendTimes {
    slots: Vec<Option<(u16, Instant)>>,
}

impl TransportSendTimes {
    const WINDOW: usize = 1024;

    fn new() -> Self {
        Self {
            slots: vec![None; Self::WINDOW],
        }
    }

    fn insert(&mut self, sequence: u16, at: Instant) {
        let index = usize::from(sequence) & (Self::WINDOW - 1);
        if let Some(slot) = self.slots.get_mut(index) {
            *slot = Some((sequence, at));
        }
    }

    fn get(&self, sequence: u16) -> Option<Instant> {
        self.slots
            .get(usize::from(sequence) & (Self::WINDOW - 1))?
            .filter(|(stored, _)| *stored == sequence)
            .map(|(_, at)| at)
    }
}

/// RID (stream id) header-extension value for one simulcast layer:
/// the ASCII RID token carried verbatim in the extension payload.
struct RidExtension(Vec<u8>);

impl MarshalSize for RidExtension {
    fn marshal_size(&self) -> usize {
        self.0.len()
    }
}

impl Marshal for RidExtension {
    fn marshal_to(&self, buf: &mut [u8]) -> rtc::shared::error::Result<usize> {
        if buf.len() < self.0.len() {
            return Err(rtc::shared::error::Error::ErrBufferTooSmall);
        }
        if let Some(dst) = buf.get_mut(..self.0.len()) {
            dst.copy_from_slice(&self.0);
        }
        Ok(self.0.len())
    }
}

/// Random 32-bit SSRC for a sent track (RFC 3550: chosen uniformly so
/// collisions are unlikely in a single session).
pub(super) fn rand_ssrc() -> u32 {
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
/// Send pacer (sender-side BWE): token bucket driven by an AIMD
/// estimate updated from RTCP Receiver Reports (loss-based),
/// scaled by `delay_factor`, a GCC-style delay-gradient multiplier
/// updated from transport-wide feedback arrival deltas (queue
/// building shrinks it, draining recovers it toward 1). With no
/// RR estimate yet (no RR seen) sending is unpaced.
struct Pacer {
    estimate_bps: f64,
    delay_factor: f64,
    tokens: f64,
    last_refill: Instant,
    window_bytes: u64,
    window_start: Instant,
}

impl Pacer {
    fn new() -> Self {
        Self {
            estimate_bps: 0.0,
            delay_factor: 1.0,
            tokens: 0.0,
            last_refill: Instant::now(),
            window_bytes: 0,
            window_start: Instant::now(),
        }
    }

    fn observe_sent(&mut self, bytes: usize) {
        self.window_bytes = self.window_bytes.saturating_add(bytes as u64);
    }

    fn on_receiver_report(&mut self, fraction_lost: f64) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.window_start).as_secs_f64();
        if self.estimate_bps <= 0.0 {
            if elapsed > 0.2 && self.window_bytes > 0 {
                self.estimate_bps = ((self.window_bytes as f64 * 8.0) / elapsed).max(64_000.0);
            }
        } else if fraction_lost <= 0.0 {
            self.estimate_bps = (self.estimate_bps * 1.1).min(100_000_000.0);
        } else {
            let cut = (fraction_lost * 0.5).min(0.5);
            self.estimate_bps = (self.estimate_bps * (1.0 - cut)).max(16_000.0);
        }
        self.window_bytes = 0;
        self.window_start = now;
    }

    /// Delay-based GCC-lite update from transport-wide feedback:
    /// compares receiver-side inter-arrival spacing against our
    /// inter-departure spacing per packet pair; a sustained positive
    /// trend means a queue is building (overuse) and shrinks
    /// `delay_factor`, a negative trend lets it recover toward 1.
    fn on_transport_feedback(
        &mut self,
        feedback: &TransportLayerCc,
        send_times: &TransportSendTimes,
    ) {
        if feedback.packet_status_count > 8192 {
            return;
        }
        let mut walk = ArrivalWalk {
            seq: feedback.base_sequence_number,
            arrival_us: i64::from(feedback.reference_time).saturating_mul(64_000),
            deltas: feedback.recv_deltas.iter(),
            matched: Vec::new(),
        };
        for chunk in &feedback.packet_chunks {
            match chunk {
                PacketStatusChunk::RunLengthChunk(run) => {
                    for _ in 0..run.run_length {
                        walk.symbol(run.packet_status_symbol, send_times);
                    }
                }
                PacketStatusChunk::StatusVectorChunk(vector) => {
                    for &symbol in &vector.symbol_list {
                        walk.symbol(symbol, send_times);
                    }
                }
            }
        }
        let matched = walk.matched;
        let (Some(first), Some(last)) = (matched.first(), matched.last()) else {
            return;
        };
        if last.1.saturating_sub(first.1) < 8_000 {
            return;
        }
        let mut trend_us: i64 = 0;
        let mut pairs: u32 = 0;
        for (left, right) in matched.iter().zip(matched.iter().skip(1)) {
            let Some(send_gap) = right.0.checked_duration_since(left.0) else {
                continue;
            };
            let send_us = i64::try_from(send_gap.as_micros()).unwrap_or(i64::MAX);
            let arrival_gap = right.1.saturating_sub(left.1);
            trend_us = trend_us.saturating_add(arrival_gap.saturating_sub(send_us));
            pairs = pairs.saturating_add(1);
        }
        if pairs < 8 {
            return;
        }
        let avg_trend_ms = (trend_us as f64 / f64::from(pairs)) / 1000.0;
        if avg_trend_ms > 0.02 {
            let cut = (avg_trend_ms * 0.25).min(0.2);
            self.delay_factor = (self.delay_factor * (1.0 - cut)).max(0.05);
        } else if avg_trend_ms < -0.02 {
            self.delay_factor = (self.delay_factor * 1.02).min(1.0);
        }
    }
    /// Deduct one packet; returns how long to wait before sending it.
    fn acquire(&mut self, bytes: usize) -> Duration {
        if self.estimate_bps <= 0.0 {
            return Duration::ZERO;
        }
        let rate = self.estimate_bps * self.delay_factor / 8.0;
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        let burst = (rate * 0.1).max(16_384.0);
        self.tokens = (self.tokens + elapsed * rate).min(burst);
        self.tokens -= bytes as f64;
        if self.tokens >= 0.0 {
            return Duration::ZERO;
        }
        let wait_secs = (-self.tokens / rate).min(0.025);
        self.tokens = (-wait_secs * rate).max(self.tokens);
        Duration::from_secs_f64(wait_secs.max(0.0))
    }
}

/// Expands one transport-wide feedback report into (send instant,
/// arrival us) pairs for packets we have a send time for. Arrival
/// reconstruction mirrors the interceptor converter: deltas are
/// consumed in order and accumulate from the 64 ms reference time.
struct ArrivalWalk<'a> {
    seq: u16,
    arrival_us: i64,
    deltas: std::slice::Iter<'a, RecvDelta>,
    matched: Vec<(Instant, i64)>,
}

impl ArrivalWalk<'_> {
    fn symbol(&mut self, symbol: SymbolTypeTcc, send_times: &TransportSendTimes) {
        let current = self.seq;
        self.seq = self.seq.wrapping_add(1);
        if matches!(
            symbol,
            SymbolTypeTcc::PacketReceivedSmallDelta | SymbolTypeTcc::PacketReceivedLargeDelta
        ) {
            self.arrival_us = self
                .arrival_us
                .saturating_add(self.deltas.next().map_or(0, |delta| delta.delta));
            if let Some(sent) = send_times.get(current) {
                self.matched.push((sent, self.arrival_us));
            }
        }
    }
}
/// Data-channel label carrying subtitle cues to WHEP viewers.
pub(super) const SUBTITLE_CHANNEL_LABEL: &str = "subtitles";

fn escape_json_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '"' => {
                out.push('\\');
                out.push('"');
            }
            '\\' => {
                out.push('\\');
                out.push('\\');
            }
            '\n' => {
                out.push('\\');
                out.push('n');
            }
            '\r' => {
                out.push('\\');
                out.push('r');
            }
            '\t' => {
                out.push('\\');
                out.push('t');
            }
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
}

fn subtitle_cue_json(start_ms: u64, end_ms: u64, text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    escape_json_text(text, &mut escaped);
    format!("{{\"start_ms\":{start_ms},\"end_ms\":{end_ms},\"text\":\"{escaped}\"}}")
}

/// Holds one subtitle cue until the next arrives, then renders it
/// as JSON with its end time filled in (empty text = screen erase:
/// flushes the pending cue and starts none).
pub(super) struct SubtitleCuePump {
    pending: Option<(u64, String)>,
}

impl SubtitleCuePump {
    pub(super) fn new() -> Self {
        Self { pending: None }
    }

    pub(super) fn push(&mut self, pts: Duration, text: &str) -> Option<String> {
        let start_ms = u64::try_from(pts.as_millis()).unwrap_or(u64::MAX);
        let flushed = self
            .pending
            .take()
            .map(|(start, pending_text)| subtitle_cue_json(start, start_ms, &pending_text));
        if !text.is_empty() {
            self.pending = Some((start_ms, text.to_string()));
        }
        flushed
    }
}

/// Pump subtitle cues from the mount to the viewer's "subtitles"
/// data channel as JSON messages.
pub(super) fn spawn_subtitle_cue_task(
    mounts: Arc<MountRegistry>,
    mount_path: String,
    channels: Arc<crate::data_channel::SessionDataChannels>,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        let Some(mount) = mounts.get_handle(&mount_path) else {
            return;
        };
        let mut rx = mount.subscribe();
        let mut pump = SubtitleCuePump::new();
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                frame = rx.recv() => {
                    let unit = match frame {
                        Ok(unit) => unit,
                        Err(rtflow_mount::FrameRecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    };
                    if unit.codec != Codec::TEXT {
                        continue;
                    }
                    let text = String::from_utf8_lossy(&unit.data).into_owned();
                    if let Some(message) = pump.push(unit.pts, &text) {
                        let _ = channels
                            .try_send_text(SUBTITLE_CHANNEL_LABEL, &message)
                            .await;
                    }
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_play_task(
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
    rid: Option<String>,
    twcc_counter: Arc<std::sync::atomic::AtomicU16>,
    sessions: Arc<SessionRegistry>,
) {
    let cancel = session.read().await.cancel.clone();
    let ssrc_value = ssrc.unwrap_or(0);

    /* 任务收尾要从注册表摘掉会话：媒体管道结束（mount 消失 / packetizer 失败 / 正常结束）
     * 之后如果只把 state 置 Closed，Connected 的会话不会被空闲清扫回收（那是给「连不上」
     * 的会话用的），只能等 12 小时上限 —— 期间照占每挂载 16 个配额，表现为「反复预览几次
     * 后新观众 503」。 */
    let task_sessions = sessions.clone();
    let task_session_id = session.read().await.id.clone();
    let task_mount_path = mount_path.clone();
    let task = tokio::spawn(async move {
        async move {
            let (mut rx, mut startup) = match mounts.get_handle(&mount_path) {
                Some(mount) => {
                    let (rx, startup) = mount.subscribe_with_startup_track(track_id);
                    // Ask for an IDR right away: for a proxy mount this is
                    // forwarded upstream as an RTCP PLI (publisher() is only
                    // valid for ingest mounts, so go through the mount).
                    mount.request_keyframe(track_id);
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
                    | rtflow_media::Codec::VP8
                    | rtflow_media::Codec::VP9
                    | rtflow_media::Codec::AV1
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
            // Retransmission window: a fixed ring indexed by sequence number
            // (a NACK previously scanned a VecDeque linearly). 256 packets
            // matches the RFC 4585 feedback window used by the WHEP track.
            let mut sent_packets = SentPackets::new();
            let mut send_times = TransportSendTimes::new();
            let mut pacer = Pacer::new();
            let mut last_sr = Instant::now();
            let mut last_rtp_timestamp = 0u32;
            let mut packet_count = 0u32;
            let mut octet_count = 0u32;
            let mut awaiting_key = codec == rtflow_media::Codec::H264
                || codec == rtflow_media::Codec::H265
                || codec == rtflow_media::Codec::VP8
                || codec == rtflow_media::Codec::VP9
                || codec == rtflow_media::Codec::AV1;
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
                                        if let Some(rtp) = sent_packets.get(sequence) {
                                            let transport_sequence = twcc_counter
                                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                            {
                                                let mut extensions: Vec<HeaderExtension> = Vec::new();
                                                if let Some(rid_value) = &rid {
                                                    extensions.push(HeaderExtension::Custom {
                                                        uri: "urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id".into(),
                                                        extension: Box::new(RidExtension(
                                                            rid_value.as_bytes().to_vec(),
                                                        )),
                                                    });
                                                }
                                                extensions.push(HeaderExtension::TransportCc(
                                                    TransportCcExtension {
                                                        transport_sequence,
                                                    },
                                                ));
                                                if track
                                                    .write_rtp_with_extensions(rtp.clone(), &extensions)
                                                    .await
                                                    .is_ok()
                                                {
                                                    send_times
                                                        .insert(transport_sequence, Instant::now());
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        for packet in &packets {
                            if let Some(fb) = packet
                                .as_any()
                                .downcast_ref::<TransportLayerCc>()
                            {
                                pacer.on_transport_feedback(fb, &send_times);
                            }
                        }
                        for packet in &packets {
                            if let Some(rr) = packet
                                .as_any()
                                .downcast_ref::<ReceiverReport>()
                            {
                                for block in &rr.reports {
                                    if block.ssrc == ssrc_value {
                                        pacer.on_receiver_report(
                                            f64::from(block.fraction_lost) / 256.0,
                                        );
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
                            if let Some(mount) = mounts.get_handle(&mount_path) {
                                mount.request_keyframe(track_id);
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
                                if let Some(mount) = mounts.get_handle(&mount_path) {
                                    mount.request_keyframe(track_id);
                                }
                                continue;
                            }
                            Err(rtflow_mount::FrameRecvError::Closed) => break,
                            Err(_) => break,
                        };

                        // The receiver is filtered to this track already; keep
                        // the explicit check so a future subscription change
                        // cannot silently mix main/sub (or video/audio) into
                        // one RTP stream again.
                        if unit.track_id != track_id || unit.codec != codec {
                            continue;
                        }
                        // **先判断 ICE 是否连上，再看要不要等关键帧**：反过来的话，
                        // 建连瞬间到达的那个 IDR 会把 awaiting_key 清掉、然后被 ICE 检查丢掉，
                        // 浏览器只能从 P 帧开始解（黑屏到下一个 GOP，PLI 还有 500ms 限流）。
                        // ICE 没连上时对端地址还是 127.0.0.1:65535、SRTP 也没建好，
                        // 每个包都会打一条 WARN（实测能把日志刷满），所以要挡在前面。
                        if !matches!(
                            *pc_state.ice_state.read().await,
                            RTCIceConnectionState::Connected | RTCIceConnectionState::Completed
                        ) {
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
                        for p in packets {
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
                                    ..Default::default()
                                },
                                payload: p.payload,
                            };
                            sent_packets.insert(rtp.clone());
                            // 出口码率统计（SRTP 之后真正写出的字节）。
                            rtflow_security::guard::global()
                                .note_egress((rtp.payload.len() as u64).saturating_add(12));
                            pacer.observe_sent(rtp.payload.len().saturating_add(12));
                            let wait = pacer.acquire(rtp.payload.len().saturating_add(12));
                            if !wait.is_zero() {
                                tokio::time::sleep(wait).await;
                            }
                            let mut extensions: Vec<HeaderExtension> = Vec::new();
                            if let Some(rid_value) = &rid {
                                extensions.push(HeaderExtension::Custom {
                                    uri: "urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id".into(),
                                    extension: Box::new(RidExtension(
                                        rid_value.as_bytes().to_vec(),
                                    )),
                                });
                            }
                            let transport_sequence = twcc_counter
                                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            extensions.push(HeaderExtension::TransportCc(
                                TransportCcExtension {
                                    transport_sequence,
                                },
                            ));
                            let write_result = track
                                .write_rtp_with_extensions(rtp, &extensions)
                                .await;
                            if write_result.is_ok() {
                                send_times.insert(transport_sequence, Instant::now());
                            }
                            if write_result.is_err() {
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
        }
        .await;
        tracing::debug!("WHEP: play task ended ({task_mount_path})");
        // 统一收尾：从注册表摘除（内部 cancel + abort + close），释放配额与 UDP 端口。
        if let Some(s) = task_sessions.remove_session(&task_session_id).await {
            let _ = s.write().await.close().await;
        }
        drop(pc);
    });
    session.write().await.spawn_media_task(task);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rid_extension_marshals_ascii() {
        let ext = RidExtension(b"l1".to_vec());
        assert_eq!(ext.marshal_size(), 2);
        let mut buf = vec![0u8; 2];
        assert_eq!(ext.marshal_to(&mut buf).unwrap(), 2);
        assert_eq!(&buf[..], b"l1");
    }

    #[test]
    fn pacer_seeds_from_measured_rate_and_backs_off_on_loss() {
        let mut pacer = Pacer::new();
        // No estimate yet: unpaced.
        assert!(pacer.acquire(10_000).is_zero());
        // Simulate 1 MB sent over the last second, then a clean RR.
        pacer.observe_sent(1_000_000);
        pacer.window_start = Instant::now() - Duration::from_secs(1);
        pacer.on_receiver_report(0.0);
        assert!(pacer.estimate_bps > 7_000_000.0 && pacer.estimate_bps < 9_000_000.0);
        // Clean RR grows the estimate by 10%.
        let before = pacer.estimate_bps;
        pacer.on_receiver_report(0.0);
        assert!(pacer.estimate_bps > before);
        // 20% loss cuts it roughly in half-ish (factor 0.9).
        let before = pacer.estimate_bps;
        pacer.on_receiver_report(0.2);
        assert!(pacer.estimate_bps < before * 0.95);
        // A burst larger than the token bucket must wait.
        pacer.tokens = 0.0;
        pacer.last_refill = Instant::now();
        let wait = pacer.acquire(1_000_000);
        assert!(!wait.is_zero() && wait <= Duration::from_millis(25));
    }

    fn packet(sequence: u16) -> RtpPacket {
        RtpPacket {
            header: RtpHeader {
                sequence_number: sequence,
                ..Default::default()
            },
            payload: Vec::new().into(),
        }
    }

    #[test]
    fn retransmit_ring_is_fixed_size_and_wrap_safe() {
        let mut ring = SentPackets::new();
        for sequence in 0u16..=300 {
            ring.insert(packet(sequence));
        }
        assert!(ring.get(0).is_none());
        assert!(ring.get(44).is_none(), "sequence 44 was overwritten by 300");
        assert!(ring.get(45).is_some());
        assert!(ring.get(300).is_some());

        let mut wrap = SentPackets::new();
        for sequence in [0xFFFE, 0xFFFF, 0, 1] {
            wrap.insert(packet(sequence));
        }
        assert!(wrap.get(0xFFFE).is_some());
        assert!(wrap.get(0).is_some());
        assert!(wrap.get(1).is_some());
        assert!(wrap.get(0xFFFD).is_none());
    }
}

#[cfg(test)]
mod subtitle_pump_tests {
    use super::*;

    #[test]
    fn pump_flushes_previous_cue_with_end() {
        let mut pump = SubtitleCuePump::new();
        assert_eq!(pump.push(Duration::ZERO, "Hello"), None);
        assert_eq!(
            pump.push(Duration::from_secs(1), "World").as_deref(),
            Some("{\"start_ms\":0,\"end_ms\":1000,\"text\":\"Hello\"}")
        );
        // Empty text flushes the pending cue and starts none.
        assert_eq!(
            pump.push(Duration::from_secs(2), "").as_deref(),
            Some("{\"start_ms\":1000,\"end_ms\":2000,\"text\":\"World\"}")
        );
        assert_eq!(pump.push(Duration::from_secs(3), "Again"), None);
    }

    #[test]
    fn pump_escapes_json_text() {
        let mut pump = SubtitleCuePump::new();
        let _ = pump.push(Duration::ZERO, "a\"b\\c\nd");
        let msg = pump.push(Duration::from_secs(1), "").expect("flush");
        assert!(msg.contains("\\\""), "quote escape: {msg}");
        assert!(msg.contains("\\\\"), "backslash escape: {msg}");
        assert!(msg.contains("\\n"), "newline escape: {msg}");
    }
}

#[cfg(test)]
mod gcc_delay_tests {
    use super::*;
    use rtc_rtcp::transport_feedbacks::transport_layer_cc::{
        StatusChunkTypeTcc, StatusVectorChunk, SymbolSizeTypeTcc,
    };

    fn feedback_with_deltas(deltas_us: &[i64]) -> TransportLayerCc {
        let symbols: Vec<SymbolTypeTcc> = deltas_us
            .iter()
            .map(|_| SymbolTypeTcc::PacketReceivedSmallDelta)
            .collect();
        TransportLayerCc {
            base_sequence_number: 100,
            packet_status_count: u16::try_from(deltas_us.len()).unwrap_or(u16::MAX),
            reference_time: 0,
            packet_chunks: vec![PacketStatusChunk::StatusVectorChunk(StatusVectorChunk {
                type_tcc: StatusChunkTypeTcc::StatusVectorChunk,
                symbol_size: SymbolSizeTypeTcc::TwoBit,
                symbol_list: symbols,
            })],
            recv_deltas: deltas_us
                .iter()
                .map(|delta| RecvDelta {
                    type_tcc_packet: SymbolTypeTcc::PacketReceivedSmallDelta,
                    delta: *delta,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn send_times_at(offsets_ms: &[u64]) -> TransportSendTimes {
        let base = Instant::now();
        let mut times = TransportSendTimes::new();
        for (index, offset) in offsets_ms.iter().enumerate() {
            let at = base
                .checked_add(Duration::from_millis(*offset))
                .unwrap_or(base);
            let seq = 100u16.saturating_add(u16::try_from(index).unwrap_or(u16::MAX));
            times.insert(seq, at);
        }
        times
    }

    #[test]
    fn delay_trend_cuts_factor_on_overuse() {
        // Arrivals stretch out (gaps 1,3,3,... ms) while departures
        // are 1 ms apart: queue building -> factor drops.
        let fb = feedback_with_deltas(&[0, 1000, 3000, 3000, 3000, 3000, 3000, 3000, 3000]);
        let times = send_times_at(&[0, 1, 2, 3, 4, 5, 6, 7, 8]);
        let mut pacer = Pacer::new();
        pacer.on_transport_feedback(&fb, &times);
        assert!(pacer.delay_factor < 0.99, "factor {}", pacer.delay_factor);
    }

    #[test]
    fn delay_trend_recovers_on_underuse() {
        // Arrivals compressed (1 ms gaps) vs departures 3 ms apart:
        // queue draining -> factor recovers toward 1.
        let fb = feedback_with_deltas(&[0, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000]);
        let times = send_times_at(&[0, 3, 6, 9, 12, 15, 18, 21, 24]);
        let mut pacer = Pacer::new();
        pacer.delay_factor = 0.5;
        pacer.on_transport_feedback(&fb, &times);
        assert!(pacer.delay_factor > 0.5, "factor {}", pacer.delay_factor);
    }

    #[test]
    fn send_times_ring_evicts_older_sequence() {
        let mut times = TransportSendTimes::new();
        let now = Instant::now();
        times.insert(7, now);
        assert_eq!(times.get(7), Some(now));
        times.insert(7u16.wrapping_add(1024), now);
        assert_eq!(times.get(7), None);
    }
}
