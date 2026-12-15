//! Low-Latency HLS (LL-HLS) live manager.
//!
//! This is a separate endpoint from the classic MPEG-TS HLS live path so the
//! stable 1 s TS pipeline is untouched. It uses `transmux::LlHlsSegmenter` to
//! emit CMAF parts (`#EXT-X-PART`) as they close, plus the completed segments
//! and a preload hint. Part/segment bytes are served from memory.

use super::segmenter::{VideoLayout, keyframe_fmtp, pending_limits, track_spec, video_layout};
use broadcast_core::ids::TrackId;
use bytes::Bytes;
use rtflow_http::Handler;
use rtflow_media::{Codec, MediaDescription, MediaKind};
use rtflow_mount::MountRegistry;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::Instant,
};
use transmux::Sample;
use transmux::TrackSpec;
use transmux::ll_hls::LlHlsSegmenter;

#[derive(Clone, Debug)]
pub struct LlHlsConfig {
    pub segment_duration: f64,
    pub part_target_ms: u32,
    /// Number of completed segments kept in the playlist/state.
    pub segment_window: u32,
}

impl Default for LlHlsConfig {
    fn default() -> Self {
        Self {
            segment_duration: 2.0,
            part_target_ms: 200,
            segment_window: 6,
        }
    }
}

struct Part {
    bytes: Bytes,
    duration: f64,
    independent: bool,
}

struct State {
    init: Bytes,
    parts: BTreeMap<(u32, u32), Part>,
    segments: BTreeMap<u32, (Bytes, f64)>,
    /// init 段（SPS/PPS）变了：下一个分片开启新的一段（播放列表要打
    /// `#EXT-X-DISCONTINUITY`，否则播放器拿旧 init 解新分片）。
    discontinuity_pending: bool,
    /// 窗口里带断点的分片号。
    discontinuity_segments: BTreeSet<u32>,
    /// 已经滚出窗口的断点数（`#EXT-X-DISCONTINUITY-SEQUENCE`，只增不减）。
    discontinuity_sequence: u64,
    /// 换过几次 init 段。写进 EXT-X-MAP 的查询串（hls.js 按 URL 缓存 map，
    /// URI 不变时即使播放列表打了断点也不会重新取 init）。
    init_generation: u64,
}

/// 一版轨道布局：切片器用它把 AccessUnit 换成 Sample（timescale/帧长）。
struct Layout {
    timescales: HashMap<u8, u32>,
    durations: HashMap<u8, u32>,
    /// 视频轨的 fmtp（含 sprop-parameter-sets）：变了就是分辨率/编码参数变了。
    video_fmtp: Option<String>,
    /// 视频轨的尺寸/帧率指纹（挂载点描述）：hi-ipc 热重配后会 update_description。
    size: Option<VideoLayout>,
}

/// 从轨道描述算出切片器规格与布局；缺 codec/fmtp 时返回 `None`。
fn layout_of(description: &MediaDescription) -> Option<(Vec<TrackSpec>, Layout)> {
    let mut specs = Vec::new();
    let mut timescales = HashMap::new();
    let mut durations = HashMap::new();
    let mut video_fmtp = None;

    for track in &description.tracks {
        let Some(spec) = track_spec(track) else {
            continue;
        };
        timescales.insert(track.id, track.clock_rate);
        let duration = match track.kind {
            MediaKind::Video => track
                .frame_rate
                .map(|(n, d)| {
                    (u64::from(track.clock_rate) * u64::from(d) / u64::from(n).max(1)) as u32
                })
                .unwrap_or(3_000),
            MediaKind::Audio => 1024,
        };
        durations.insert(track.id, duration.max(1));
        if matches!(track.kind, MediaKind::Video) && video_fmtp.is_none() {
            video_fmtp = track.fmtp.as_deref().map(str::to_owned);
        }
        specs.push(spec);
    }
    if specs.is_empty() {
        return None;
    }
    Some((
        specs,
        Layout {
            timescales,
            durations,
            video_fmtp,
            size: video_layout(description),
        },
    ))
}

/// 收下一个完成的分片，并把断点标记落到它身上；滚出窗口的断点记进序号。
fn push_segment(state: &mut State, seq: u32, bytes: Bytes, duration: f64, window: u32) {
    let disc = std::mem::take(&mut state.discontinuity_pending);

    state.segments.insert(seq, (bytes, duration));
    if disc {
        state.discontinuity_segments.insert(seq);
    }
    state.parts.retain(|(msn, _), _| *msn > seq);
    let keep_from = seq.saturating_sub(window);
    let dropped: Vec<u32> = state
        .discontinuity_segments
        .range(..keep_from)
        .copied()
        .collect();
    for seq in dropped {
        state.discontinuity_segments.remove(&seq);
        state.discontinuity_sequence += 1;
    }
    state.segments.retain(|seq, _| *seq >= keep_from);
}

struct Channel {
    state: Mutex<State>,
    active: Mutex<bool>,
    last_used: Mutex<Instant>,
    stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    ready: tokio::sync::Notify,
}

pub struct LlHlsLiveManager {
    registry: Arc<MountRegistry>,
    config: LlHlsConfig,
    channels: Mutex<HashMap<String, Arc<Channel>>>,
}

impl LlHlsLiveManager {
    pub fn new(registry: Arc<MountRegistry>, config: LlHlsConfig) -> Self {
        Self {
            registry,
            config,
            channels: Mutex::new(HashMap::new()),
        }
    }

    fn channel(&self, path: &str) -> Arc<Channel> {
        self.channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(path.to_owned())
            .or_insert_with(|| {
                Arc::new(Channel {
                    state: Mutex::new(State {
                        init: Bytes::new(),
                        parts: BTreeMap::new(),
                        segments: BTreeMap::new(),
                        discontinuity_pending: false,
                        discontinuity_segments: BTreeSet::new(),
                        discontinuity_sequence: 0,
                        init_generation: 0,
                    }),
                    active: Mutex::new(false),
                    last_used: Mutex::new(Instant::now()),
                    stop: Mutex::new(None),
                    ready: tokio::sync::Notify::new(),
                })
            })
            .clone()
    }

    /// 记录最近一次播放列表/分片请求。
    fn touch(channel: &Channel) {
        let mut last = channel
            .last_used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *last = Instant::now();
    }

    /// 停止超过 `idle` 没有任何 HLS 请求的切片器，并释放分片缓冲。
    ///
    /// 返回本次停止的路数。下一次请求会重新启动切片器；没人看时不订阅码流。
    pub fn stop_idle(&self, idle: std::time::Duration) -> usize {
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stopped = 0;
        for channel in channels.values() {
            if !*channel
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
            {
                continue;
            }
            let stale = channel
                .last_used
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .elapsed()
                >= idle;
            if !stale {
                continue;
            }
            let tx = channel
                .stop
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(tx) = tx {
                let _ = tx.send(());
                stopped += 1;
            }
        }
        stopped
    }

    fn start(&self, mount: rtflow_mount::MountHandle, channel: Arc<Channel>) {
        let mut active = channel
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *active {
            return;
        }
        // 与经典 HLS（create_hls_handlers）一致：把 mount 公布的 fmtp 补进轨道描述，
        // 否则 track_spec() 拿不到 sprop-parameter-sets，H.264 轨道会被整条跳过，
        // 切片器起不来（播放列表永远为空）。
        let mut description = (*mount.description()).clone();
        let announced_fmtp = mount.announce_fmtp();
        for track in &mut description.tracks {
            if let Some(fmtp) = announced_fmtp.get(&track.id) {
                track.fmtp = Some(fmtp.clone());
            }
        }
        if description.tracks.is_empty() {
            tracing::warn!(mount = %mount.path(), "LL-HLS：挂载点没有轨道描述，切片器不启动");
            return;
        }
        let Some((specs, mut layout)) = layout_of(&description) else {
            tracing::warn!(mount = %mount.path(), tracks = description.tracks.len(),
                "LL-HLS：轨道无法转成 transmux 规格（缺 codec/fmtp？），切片器不启动");
            return;
        };
        let track_count = specs.len();
        let Ok(mut segmenter) = LlHlsSegmenter::with_part_target(
            specs,
            broadcast_core::timescale!(90_000),
            std::time::Duration::from_secs_f64(self.config.segment_duration.max(0.001)),
            std::time::Duration::from_millis(u64::from(self.config.part_target_ms.max(1))),
            pending_limits(),
        ) else {
            return;
        };
        tracing::info!(
            mount = %mount.path(),
            tracks = track_count,
            segment_ms = (self.config.segment_duration * 1000.0) as u64,
            part_ms = self.config.part_target_ms,
            "LL-HLS segmenter started"
        );
        let init = segmenter.init_segment().unwrap_or_default();
        let mut init_ready = !init.is_empty();
        if init.is_empty() {
            tracing::warn!(mount = %mount.path(), "LL-HLS：init 段为空（SPS/PPS 还没到？）");
        }
        if let Ok(mut state) = channel.state.lock() {
            state.init = Bytes::from(init);
        }
        let cancel = mount.cancellation_token();
        let cfg = self.config.clone();
        let segment_window = cfg.segment_window.max(1);
        *active = true;
        drop(active);
        Self::touch(&channel);
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel();
        *channel
            .stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(stop_tx);
        tokio::spawn(async move {
            let (mut receiver, startup) = mount.subscribe_with_startup();
            let mut startup = std::collections::VecDeque::from(startup);
            let mut awaiting_keyframe = true;
            loop {
                let unit = if let Some(unit) = startup.pop_front() {
                    unit
                } else {
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = &mut stop_rx => break,
                        result = receiver.recv() => match result {
                            Ok(unit) => unit,
                            Err(rtflow_mount::FrameRecvError::Lagged(_)) => { awaiting_keyframe = true; continue; }
                            Err(_) => break,
                        },
                    }
                };
                if awaiting_keyframe {
                    if !matches!(
                        unit.codec,
                        Codec::H264 | Codec::H265 | Codec::Vp9 | Codec::Av1
                    ) || !unit.is_keyframe
                    {
                        continue;
                    }
                    awaiting_keyframe = false;
                }
                let Some(&track_id) = layout
                    .timescales
                    .get(&unit.track_id)
                    .map(|_| &unit.track_id)
                else {
                    continue;
                };
                let Some(timescale) = layout.timescales.get(&track_id).copied() else {
                    continue;
                };
                let ticks = |d: std::time::Duration| {
                    (d.as_secs() * u64::from(timescale)
                        + u64::from(d.subsec_nanos()) * u64::from(timescale) / 1_000_000_000)
                        as i64
                };
                let duration = layout.durations.get(&track_id).copied();
                // 热重配（分辨率/编码参数变化）：新 IDR 带来新 SPS/PPS。
                // 切片器的 init 段是启动时按旧参数集建的，这里必须换掉并打断点，
                // 否则播放器一直用旧 init（错尺寸）解新分片。
                // 两个信号：挂载点描述（尺寸/帧率，hi-ipc 会 update_description）和关键帧参数集
                // （不是每个平台的 IDR 都重复 SPS，所以不能只靠它）。
                if matches!(unit.codec, Codec::H264 | Codec::H265) && unit.is_keyframe {
                    let fmtp_now = keyframe_fmtp(unit.codec, &unit.data);
                    let desc_now = (*mount.description()).clone();
                    let layout_now = video_layout(&desc_now);
                    let layout_changed = layout_now.is_some() && layout_now != layout.size;
                    let changed =
                        fmtp_now.is_some() && fmtp_now.as_deref() != layout.video_fmtp.as_deref();

                    {
                        if changed || layout_changed || !init_ready {
                            let mut next_desc = desc_now;
                            let announced = mount.announce_fmtp();

                            for track in &mut next_desc.tracks {
                                if track.id == unit.track_id && fmtp_now.is_some() {
                                    track.fmtp = fmtp_now.as_deref().map(Arc::from);
                                } else if track.fmtp.is_none()
                                    && let Some(value) = announced.get(&track.id)
                                {
                                    track.fmtp = Some(value.clone());
                                }
                            }
                            if let Some((next_specs, next_layout)) = layout_of(&next_desc) {
                                let (next_seq, current_segment) = segmenter.next_sequence_numbers();

                                if let Ok(fresh) = LlHlsSegmenter::with_part_target_at(
                                    next_specs,
                                    broadcast_core::timescale!(90_000),
                                    std::time::Duration::from_secs_f64(
                                        cfg.segment_duration.max(0.001),
                                    ),
                                    std::time::Duration::from_millis(u64::from(
                                        cfg.part_target_ms.max(1),
                                    )),
                                    next_seq,
                                    current_segment,
                                    pending_limits(),
                                ) {
                                    let init = fresh.init_segment().unwrap_or_default();
                                    segmenter = fresh;
                                    layout = next_layout;
                                    if let Ok(mut state) = channel.state.lock() {
                                        if !init.is_empty() {
                                            state.init = Bytes::from(init);
                                            state.init_generation += 1;
                                            init_ready = true;
                                        }
                                        // 旧半截分片的 part 作废（新段号与它相同）
                                        state.parts.retain(|(msn, _), _| *msn < current_segment);
                                        state.discontinuity_pending = true;
                                    }
                                    tracing::info!(
                                        mount = %mount.path(),
                                        "LL-HLS：参数集变化，切换 init 段并打断点（分片号 {current_segment} 起）"
                                    );
                                }
                            }
                        }
                    }
                }
                let sample = if matches!(unit.codec, Codec::Aac | Codec::Pcma | Codec::Pcmu) {
                    Sample::from_raw(
                        unit.data.clone(),
                        Some(ticks(unit.dts.unwrap_or(unit.pts))),
                        Some(ticks(unit.pts)),
                        duration,
                    )
                } else {
                    Sample::from_annexb(
                        &unit.data,
                        Some(ticks(unit.dts.unwrap_or(unit.pts))),
                        Some(ticks(unit.pts)),
                        duration,
                        unit.is_keyframe,
                    )
                };
                let Ok(sample) = sample else {
                    continue;
                };
                if segmenter
                    .push(TrackId::new(u32::from(track_id) + 1), sample)
                    .is_err()
                {
                    continue;
                }
                let mut state = channel
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut produced = false;
                let parts_ready = segmenter.take_ready_parts();
                for part in parts_ready {
                    produced = true;
                    state.parts.insert(
                        (part.segment_seq, part.part_index.into()),
                        Part {
                            bytes: Bytes::from(part.bytes),
                            duration: part.duration.as_secs_f64(),
                            independent: part.independent,
                        },
                    );
                }
                for segment in segmenter.take_ready_segments() {
                    produced = true;
                    push_segment(
                        &mut state,
                        segment.segment_seq,
                        Bytes::from(segment.bytes),
                        segment.duration.as_secs_f64(),
                        segment_window,
                    );
                }
                drop(state);
                // Parts close every `part_target_ms`, not on every frame:
                // waking blocking reloads per frame was 5-10x more wakeups
                // than there were results to deliver.
                if produced {
                    channel.ready.notify_waiters();
                }
            }
            let mut state = channel
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = segmenter.flush();
            let mut produced = false;
            for part in segmenter.take_ready_parts() {
                produced = true;
                state.parts.insert(
                    (part.segment_seq, part.part_index.into()),
                    Part {
                        bytes: Bytes::from(part.bytes),
                        duration: part.duration.as_secs_f64(),
                        independent: part.independent,
                    },
                );
            }
            for segment in segmenter.take_ready_segments() {
                produced = true;
                push_segment(
                    &mut state,
                    segment.segment_seq,
                    Bytes::from(segment.bytes),
                    segment.duration.as_secs_f64(),
                    segment_window,
                );
            }
            drop(state);
            if produced {
                channel.ready.notify_waiters();
            }
            // 空闲回收：切片任务退出后复位 active 并清空分片/init，
            // 下一次请求重新建切片器；没人看时不占内存、不消费码流。
            let mut active = channel
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *active = false;
            let _ = channel
                .stop
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Ok(mut state) = channel.state.lock() {
                state.parts.clear();
                state.segments.clear();
                state.discontinuity_segments.clear();
                state.discontinuity_pending = false;
                state.init = Bytes::new();
                state.init_generation = state.init_generation.wrapping_add(1);
            }
        });
    }

    fn playlist(&self, channel: &Channel, query: &str) -> String {
        let state = channel
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        // 别名端点（/live/main.m3u8）下，分片 URI 需要带上流名前缀，
        // 播放器才会请求 /live/main/<name>；/llhls 端点保持空前缀。
        let prefix = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("_PREFIX="))
            .unwrap_or("")
            .to_string();
        out.push_str(&format!(
            "#EXT-X-TARGETDURATION:{}\n",
            self.config.segment_duration.ceil().max(1.0) as u64
        ));
        out.push_str(&format!(
            "#EXT-X-PART-INF:PART-TARGET={:.3}\n",
            f64::from(self.config.part_target_ms) / 1000.0
        ));
        out.push_str(&format!(
            "#EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK={:.3}\n",
            f64::from(self.config.part_target_ms) * 3.0 / 1000.0
        ));
        let first_sequence = state
            .segments
            .keys()
            .next()
            .copied()
            .or_else(|| state.parts.keys().next().map(|(msn, _)| *msn))
            .unwrap_or(0);
        out.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{first_sequence}\n"));
        // 断点序号：滚出窗口的断点数（RFC 8216 §6.2.2，只增不减）
        out.push_str(&format!(
            "#EXT-X-DISCONTINUITY-SEQUENCE:{}\n",
            state.discontinuity_sequence
        ));
        // EXT-X-MAP 的 URI 跟着 init 段代数变：hls.js 按 URL 缓存 map，URI 不变就
        // 不会在断点处重新取（真机踩过：拿旧 init 解新分片 → bufferStalled/append 失败）。
        let mut map_query = query_suffix(query);
        if state.init_generation > 0 {
            map_query.push(if map_query.is_empty() { '?' } else { '&' });
            map_query.push_str(&format!("g={}", state.init_generation));
        }
        out.push_str(&format!("#EXT-X-MAP:URI=\"{prefix}init.m4s{map_query}\"\n"));
        let last_segment = state.segments.keys().next_back().copied().unwrap_or(0);
        for (&seq, (_, duration)) in &state.segments {
            if state.discontinuity_segments.contains(&seq) {
                // 新的一段：init 段（SPS/PPS）变了，播放器要重新取 EXT-X-MAP
                out.push_str("#EXT-X-DISCONTINUITY\n");
            }
            out.push_str(&format!(
                "#EXTINF:{duration:.3},\n{prefix}{seq}.m4s{}\n",
                query_suffix(query)
            ));
        }
        // 断点还没落到分片上（新的一段正在累积 part）：DI 要打在这些 part 之前
        if state.discontinuity_pending
            && state.parts.range((last_segment + 1, 0)..).next().is_some()
        {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        for (&(msn, idx), part) in state.parts.range((last_segment + 1, 0)..) {
            out.push_str(&format!(
                "#EXT-X-PART:DURATION={:.3},URI=\"{prefix}part-{msn}-{idx}.m4s{}\",INDEPENDENT={}\n",
                part.duration,
                query_suffix(query),
                if part.independent { "YES" } else { "NO" }
            ));
        }
        if let Some(&(msn, _)) = state.parts.keys().next_back() {
            out.push_str(&format!(
                "#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"{prefix}part-{}-0.m4s{}\"\n",
                msn + 1,
                query_suffix(query)
            ));
        }
        out
    }
}

fn query_suffix(query: &str) -> String {
    // HLS blocking-reload parameters belong to the playlist request only.
    // Never append them to media/part URIs (hls.js would request them as media).
    let filtered = query
        .split('&')
        .filter(|pair| {
            let key = pair.split_once('=').map(|(key, _)| key).unwrap_or(pair);
            !key.starts_with("_HLS_") && !key.starts_with("_PREFIX")
        })
        .collect::<Vec<_>>()
        .join("&");
    if filtered.is_empty() {
        String::new()
    } else {
        format!("?{filtered}")
    }
}

fn mount_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/llhls/")?;
    if let Some(mount) = rest.strip_suffix("/index.m3u8") {
        return Some((mount, "playlist"));
    }
    if let Some(mount) = rest.strip_suffix("/init.m4s") {
        return Some((mount, "init"));
    }
    let (mount, file) = rest.rsplit_once('/')?;
    if file.starts_with("part-") && file.ends_with(".m4s") {
        return Some((mount, "part"));
    }
    if file.ends_with(".m4s") {
        return Some((mount, "segment"));
    }
    None
}

pub fn create_ll_hls_handler(manager: Arc<LlHlsLiveManager>) -> Handler {
    Arc::new(move |req, mut writer| {
        let manager = manager.clone();
        Box::pin(async move {
            let Some((mount_path, kind)) = mount_path(&req.path).map(|(m, k)| (m.to_owned(), k))
            else {
                writer.write_body(404, "text/plain", b"Not Found").await?;
                return Ok(writer);
            };
            let registry_path = format!("/{mount_path}");
            let Some(mount) = manager.registry.get_handle(&registry_path) else {
                writer
                    .write_body(404, "text/plain", b"Mount not found")
                    .await?;
                return Ok(writer);
            };
            let channel = manager.channel(&registry_path);
            LlHlsLiveManager::touch(&channel);
            manager.start(mount, channel.clone());
            match kind {
                "playlist" => {
                    // 这里**不能**用 tokio::time::timeout 等切片器就绪：实测在该运行
                    // 上下文里定时器不推进，handler 会一直挂着（客户端 0 字节直到超时）。
                    // 没数据就立刻 503，让播放器按自己的节奏重试（与 C 版行为一致）。
                    // LL-HLS 阻塞重载：_HLS_msn=<分片号>&_HLS_part=<part 序号>。
                    // 客户端请求"下一块"，服务端等它产出再回（最多 2 s），减少空轮询。
                    {
                        let want_msn = req
                            .query
                            .iter()
                            .find(|(k, _)| k.as_str() == "_HLS_msn")
                            .and_then(|(_, v)| v.parse::<u32>().ok());
                        let want_part = req
                            .query
                            .iter()
                            .find(|(k, _)| k.as_str() == "_HLS_part")
                            .and_then(|(_, v)| v.parse::<u32>().ok());
                        if let Some(msn) = want_msn {
                            let deadline = tokio::time::Instant::now()
                                + std::time::Duration::from_millis(2000);
                            let is_ready = || {
                                let state = channel
                                    .state
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                state.segments.contains_key(&msn)
                                    || match want_part {
                                        Some(idx) => state.parts.contains_key(&(msn, idx)),
                                        None => state.parts.keys().any(|(m, _)| *m == msn),
                                    }
                                    || state
                                        .segments
                                        .keys()
                                        .next_back()
                                        .is_some_and(|last| msn < *last)
                            };
                            loop {
                                if is_ready() {
                                    break;
                                }
                                let left =
                                    deadline.saturating_duration_since(tokio::time::Instant::now());
                                if left.is_zero() {
                                    break;
                                }
                                // Enable the waiter before re-checking so a part
                                // produced between the check and the await cannot
                                // be missed; wait for the whole remaining budget
                                // instead of re-polling every 100 ms.
                                let notified = channel.ready.notified();
                                tokio::pin!(notified);
                                let _ = notified.as_mut().enable();
                                if is_ready() {
                                    break;
                                }
                                let _ = tokio::time::timeout(left, notified).await;
                            }
                        }
                    }
                    let query = req
                        .query
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("&");
                    let body = manager.playlist(&channel, &query);
                    // 还没有任何分片/part（进程刚起、或热重配清过窗口）：回 503 + Retry-After，
                    // 播放器会自己重试。空播放列表会让 hls.js 报 levelEmptyError 并卡死。
                    if !body.contains("#EXTINF:") && !body.contains("#EXT-X-PART:") {
                        writer
                            .write_headers(
                                503,
                                &[
                                    ("Retry-After", "1"),
                                    ("Content-Length", "0"),
                                    ("Connection", "keep-alive"),
                                ],
                            )
                            .await?;
                        return Ok(writer);
                    }
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "application/vnd.apple.mpegurl"),
                                ("Content-Length", &body.len().to_string()),
                                ("Cache-Control", "no-cache"),
                                ("Access-Control-Allow-Origin", "*"),
                                ("Connection", "keep-alive"),
                            ],
                        )
                        .await?;
                    writer.write_raw(body.as_bytes()).await?;
                }
                "init" => {
                    let init = {
                        channel
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .init
                            .clone()
                    };
                    if init.is_empty() {
                        writer.write_body(404, "text/plain", b"No init").await?;
                        return Ok(writer);
                    }
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "video/mp4"),
                                ("Content-Length", &init.len().to_string()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                            ],
                        )
                        .await?;
                    writer.write_raw(&init).await?;
                }
                "part" => {
                    let file = req.path.rsplit('/').next().unwrap_or("");
                    let mut it = file.trim_end_matches(".m4s").split('-');
                    let _ = it.next();
                    let msn = it
                        .next()
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(u32::MAX);
                    let idx = it
                        .next()
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(u32::MAX);
                    let bytes = {
                        channel
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .parts
                            .get(&(msn, idx))
                            .map(|part| part.bytes.clone())
                    };
                    let Some(bytes) = bytes else {
                        writer
                            .write_body(404, "text/plain", b"Part not found")
                            .await?;
                        return Ok(writer);
                    };
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "video/iso.segment"),
                                ("Content-Length", &bytes.len().to_string()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                            ],
                        )
                        .await?;
                    writer.write_raw(&bytes).await?;
                }
                "segment" => {
                    let seq = req
                        .path
                        .rsplit('/')
                        .next()
                        .and_then(|f| f.strip_suffix(".m4s"))
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(u32::MAX);
                    let bytes = {
                        channel
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .segments
                            .get(&seq)
                            .map(|(bytes, _)| bytes.clone())
                    };
                    let Some(bytes) = bytes else {
                        writer
                            .write_body(404, "text/plain", b"Segment not found")
                            .await?;
                        return Ok(writer);
                    };
                    writer
                        .write_headers(
                            200,
                            &[
                                ("Content-Type", "video/iso.segment"),
                                ("Content-Length", &bytes.len().to_string()),
                                ("Cache-Control", "no-store"),
                                ("Access-Control-Allow-Origin", "*"),
                            ],
                        )
                        .await?;
                    writer.write_raw(&bytes).await?;
                }
                _ => {
                    writer.write_body(404, "text/plain", b"Not Found").await?;
                }
            }
            Ok(writer)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::query_suffix;

    #[test]
    fn blocking_reload_query_is_not_propagated_to_media_uris() {
        assert_eq!(query_suffix("_HLS_msn=21&_HLS_part=9"), "");
        assert_eq!(query_suffix("token=abc&_HLS_msn=21"), "?token=abc");
        assert_eq!(query_suffix("_HLS_skip=YES&key=x"), "?key=x");
        assert_eq!(query_suffix("token=abc"), "?token=abc");
    }
}
