//! Low-Latency HLS (LL-HLS) live manager.
//!
//! This is a separate endpoint from the classic MPEG-TS HLS live path so the
//! stable 1 s TS pipeline is untouched. It uses `transmux::LlHlsSegmenter` to
//! emit CMAF parts (`#EXT-X-PART`) as they close, plus the completed segments
//! and a preload hint. Part/segment bytes are served from memory.

use super::playlist::write_webvtt_segment;
use super::segmenter::{
    SubtitleCue, VideoLayout, keyframe_fmtp, pending_limits, track_spec, video_layout,
};
use broadcast_core::ids::TrackId;
use bytes::Bytes;
use rtflow_http::Handler;
use rtflow_media::{Codec, MediaDescription, MediaKind};
use rtflow_mount::MountRegistry;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use transmux::Sample;
use transmux::TrackSpec;
use transmux::ll_hls::LlHlsSegmenter;

#[derive(Clone, Debug)]
#[non_exhaustive]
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
    /// 描述里有字幕轨：index.m3u8 改发主列表并提供 subs.m3u8。
    has_subtitles: bool,
    /// 每分片号的 WebVTT cue（与 segments 同窗口保留）。
    subtitles: BTreeMap<u32, Vec<SubtitleCue>>,
    /// 每分片号的起始 PTS（subs 分片 X-TIMESTAMP-MAP 用）。
    segment_starts: BTreeMap<u32, Duration>,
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

mod parts;
use parts::*;

mod handler;
pub use handler::create_ll_hls_handler;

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
                        has_subtitles: false,
                        subtitles: BTreeMap::new(),
                        segment_starts: BTreeMap::new(),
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
        let mut stopped: usize = 0;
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
                stopped = stopped.saturating_add(1);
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
        let subtitle_track_ids: std::collections::HashSet<u8> = description
            .tracks
            .iter()
            .filter(|track| track.kind == MediaKind::Subtitle)
            .map(|track| track.id)
            .collect();
        let metadata_track_ids: std::collections::HashSet<u8> = description
            .tracks
            .iter()
            .filter(|track| track.kind == MediaKind::Metadata)
            .map(|track| track.id)
            .collect();
        let has_subtitles = !subtitle_track_ids.is_empty();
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
            state.has_subtitles = has_subtitles;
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
            let mut pending_cues: VecDeque<(Duration, String)> = VecDeque::new();
            let mut pending_events: VecDeque<(Duration, rtflow_media::scte35::SpliceInsert)> =
                VecDeque::new();
            let mut seg_cursor: Option<Duration> = None;
            let mut part_cursor: Option<Duration> = None;
            let mut seg_events: BTreeMap<u32, Vec<(Duration, rtflow_media::scte35::SpliceInsert)>> =
                BTreeMap::new();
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
                if subtitle_track_ids.contains(&unit.track_id) {
                    let text = String::from_utf8_lossy(&unit.data).into_owned();
                    pending_cues.push_back((unit.pts, text));
                    continue;
                }
                if metadata_track_ids.contains(&unit.track_id) {
                    if let Some(rtflow_media::scte35::Scte35Command::SpliceInsert(event)) =
                        rtflow_media::scte35::parse_scte35_section(&unit.data)
                    {
                        pending_events.push_back((unit.pts, event));
                    }
                    continue;
                }
                if awaiting_keyframe {
                    if !matches!(
                        unit.codec,
                        Codec::H264 | Codec::H265 | Codec::VP9 | Codec::AV1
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
                    (d.as_secs()
                        .saturating_mul(u64::from(timescale))
                        .saturating_add(
                            u64::from(d.subsec_nanos())
                                .saturating_mul(u64::from(timescale))
                                .checked_div(1_000_000_000)
                                .unwrap_or(0),
                        )) as i64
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
                                            state.init_generation =
                                                state.init_generation.saturating_add(1);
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
                if seg_cursor.is_none() {
                    seg_cursor = Some(unit.pts);
                }
                if part_cursor.is_none() {
                    part_cursor = Some(unit.pts);
                }
                let sample = if matches!(unit.codec, Codec::AAC | Codec::PCMA | Codec::PCMU) {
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
                    let part_start = part_cursor.unwrap_or_default();
                    let part_end = part_start.saturating_add(part.duration);
                    let evs = take_events_for_window(&mut pending_events, part_end);
                    let bytes = inject_emsg(&part.bytes, &evs, part_start);
                    if !evs.is_empty() {
                        seg_events.entry(part.segment_seq).or_default().extend(evs);
                    }
                    part_cursor = Some(part_end);
                    state.parts.insert(
                        (part.segment_seq, part.part_index.into()),
                        Part {
                            bytes: Bytes::from(bytes),
                            duration: part.duration.as_secs_f64(),
                            independent: part.independent,
                        },
                    );
                }
                for segment in segmenter.take_ready_segments() {
                    produced = true;
                    let seg_start = seg_cursor.unwrap_or_default();
                    let seg_end = seg_start.saturating_add(segment.duration);
                    let cues = take_cues_for_window(&mut pending_cues, seg_end);
                    state.subtitles.insert(segment.segment_seq, cues);
                    state.segment_starts.insert(segment.segment_seq, seg_start);
                    let evs = seg_events.remove(&segment.segment_seq).unwrap_or_default();
                    let bytes = inject_emsg(&segment.bytes, &evs, seg_start);
                    seg_cursor = Some(seg_end);
                    push_segment(
                        &mut state,
                        segment.segment_seq,
                        Bytes::from(bytes),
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
                let part_start = part_cursor.unwrap_or_default();
                let part_end = part_start.saturating_add(part.duration);
                let evs = take_events_for_window(&mut pending_events, part_end);
                let bytes = inject_emsg(&part.bytes, &evs, part_start);
                if !evs.is_empty() {
                    seg_events.entry(part.segment_seq).or_default().extend(evs);
                }
                part_cursor = Some(part_end);
                state.parts.insert(
                    (part.segment_seq, part.part_index.into()),
                    Part {
                        bytes: Bytes::from(bytes),
                        duration: part.duration.as_secs_f64(),
                        independent: part.independent,
                    },
                );
            }
            for segment in segmenter.take_ready_segments() {
                produced = true;
                let seg_start = seg_cursor.unwrap_or_default();
                let seg_end = seg_start.saturating_add(segment.duration);
                let cues = take_cues_for_window(&mut pending_cues, seg_end);
                state.subtitles.insert(segment.segment_seq, cues);
                state.segment_starts.insert(segment.segment_seq, seg_start);
                let evs = seg_events.remove(&segment.segment_seq).unwrap_or_default();
                let bytes = inject_emsg(&segment.bytes, &evs, seg_start);
                seg_cursor = Some(seg_end);
                push_segment(
                    &mut state,
                    segment.segment_seq,
                    Bytes::from(bytes),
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
                state.subtitles.clear();
                state.segment_starts.clear();
                state.has_subtitles = false;
                state.discontinuity_segments.clear();
                state.discontinuity_pending = false;
                state.init = Bytes::new();
                state.init_generation = state.init_generation.wrapping_add(1);
            }
        });
    }

    fn has_subtitles(&self, channel: &Channel) -> bool {
        channel
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_subtitles
    }

    fn master_playlist(&self, query: &str) -> String {
        let suffix = query_suffix(query);
        let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        out.push_str("#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Subtitles 1\",DEFAULT=YES,AUTOSELECT=YES,URI=\"subs.m3u8");
        out.push_str(&suffix);
        out.push_str("\"\n#EXT-X-STREAM-INF:BANDWIDTH=0,SUBTITLES=\"subs\"\nmedia.m3u8");
        out.push_str(&suffix);
        out.push('\n');
        out
    }

    fn subs_playlist(&self, channel: &Channel, query: &str) -> String {
        let state = channel
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prefix = uri_prefix(query);
        let suffix = query_suffix(query);
        let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:3\n");
        let target = state
            .segments
            .values()
            .map(|(_, duration)| duration.ceil() as u64)
            .max()
            .unwrap_or_else(|| self.config.segment_duration.ceil() as u64)
            .max(1);
        out.push_str(&format!("#EXT-X-TARGETDURATION:{target}\n"));
        let first = state.segment_starts.keys().next().copied().unwrap_or(0);
        out.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{first}\n"));
        for &seq in state.segment_starts.keys() {
            let duration = state
                .segments
                .get(&seq)
                .map_or(self.config.segment_duration, |(_, value)| *value);
            out.push_str(&format!(
                "#EXTINF:{duration:.3},\n{prefix}subs-{seq}.vtt{suffix}\n"
            ));
        }
        out
    }

    fn subs_segment(&self, channel: &Channel, seq: u32) -> Option<Bytes> {
        let state = channel
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let start = state.segment_starts.get(&seq).copied()?;
        let cues = state.subtitles.get(&seq)?;
        Some(Bytes::from(write_webvtt_segment(cues, start)))
    }
    fn playlist(&self, channel: &Channel, query: &str) -> String {
        let state = channel
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:9\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        // 别名端点（/live/main.m3u8）下，分片 URI 需要带上流名前缀，
        // 播放器才会请求 /live/main/<name>；/llhls 端点保持空前缀。
        let prefix = uri_prefix(query);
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
            && state
                .parts
                .range((last_segment.saturating_add(1), 0)..)
                .next()
                .is_some()
        {
            out.push_str("#EXT-X-DISCONTINUITY\n");
        }
        for (&(msn, idx), part) in state.parts.range((last_segment.saturating_add(1), 0)..) {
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
                msn.saturating_add(1),
                query_suffix(query)
            ));
        }
        out
    }
}

fn uri_prefix(query: &str) -> String {
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("_PREFIX="))
        .unwrap_or("")
        .to_string()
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

#[cfg(test)]
mod tests;
