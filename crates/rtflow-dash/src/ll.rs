//! Low-latency DASH (LL-DASH) using CMAF chunks.
//!
//! Each track gets its own [`transmux::LlSegmenter`], so the output is
//! per-track as required by DASH-IF low-latency IOP. A segment URL is served
//! with HTTP chunked transfer: chunks already produced are written immediately
//! and the response stays open until the segment completes.
use broadcast_core::ids::TrackId;
use broadcast_core::stage::Stage;
use bytes::Bytes;
use rtflow_hls::segmenter::{keyframe_fmtp, track_spec, video_layout};
use rtflow_http::{Handler, HttpRequest, ResponseWriter};
use rtflow_media::{AccessUnit, Codec, MediaKind, TrackDescription};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime},
};
use tokio::io::AsyncWrite;
use tokio::sync::Notify;
use transmux::mux_stage::MuxOutput;
use transmux::{LlSegmenter, Sample};

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct LlDashConfig {
    pub segment_duration: Duration,
    pub chunk_duration: Duration,
    pub latency_target: Duration,
    pub time_shift: Duration,
    pub utc_timing_url: Option<String>,
}

impl Default for LlDashConfig {
    fn default() -> Self {
        Self {
            segment_duration: Duration::from_secs(1),
            chunk_duration: Duration::from_millis(200),
            latency_target: Duration::from_secs(2),
            time_shift: Duration::from_secs(6),
            utc_timing_url: None,
        }
    }
}

pub struct LlDashHandlers {
    pub manifest: Handler,
    pub init: Handler,
    pub segment: Handler,
}

/// Retained-bytes ceiling per track, in addition to the segment-count
/// retention derived from `time_shift`.
const LL_DASH_MAX_RETAINED_BYTES: usize = 128 * 1024 * 1024;

struct LlTrackState {
    id: u8,
    kind: MediaKind,
    track: RwLock<TrackDescription>,
    init: RwLock<Bytes>,
    segments: Mutex<BTreeMap<u64, Vec<Bytes>>>,
    complete: Mutex<BTreeSet<u64>>,
    /// Next 1-based segment number (the MPD's `startNumber`).
    next_segment: Mutex<u64>,
    retain_segments: u64,
    max_retained_bytes: usize,
    notify: Notify,
}

struct LlState {
    tracks: Vec<Arc<LlTrackState>>,
    availability_start: Mutex<Option<SystemTime>>,
    start_notify: Notify,
    /// Bumped on hot reconfiguration; appended to init/media URLs in the MPD.
    generation: AtomicU64,
}

impl LlState {
    fn mark_start(&self) {
        let mut start = self
            .availability_start
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if start.is_none() {
            *start = Some(SystemTime::now());
            drop(start);
            self.start_notify.notify_waiters();
        }
    }

    fn start(&self) -> SystemTime {
        self.availability_start
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unwrap_or(SystemTime::UNIX_EPOCH)
    }
}

pub fn create_ll_dash_handlers(
    config: LlDashConfig,
    mount: &rtflow_mount::MountHandle,
) -> LlDashHandlers {
    let description = mount.description();
    let mut tracks = Vec::new();
    let mut plans = Vec::new();
    for track in &description.tracks {
        let Some(spec) = track_spec(track) else {
            continue;
        };
        let chunk_samples = chunk_samples(track, config.chunk_duration);
        let Ok(segmenter) = LlSegmenter::new(
            vec![spec],
            broadcast_core::timescale!(90_000),
            config.segment_duration,
            chunk_samples,
            transmux::segment_log::LogCapacity::Window(
                NonZeroUsize::new(2).unwrap_or(NonZeroUsize::MIN),
            ),
            pending_limits(),
        ) else {
            continue;
        };
        let init = segmenter.init_segment().unwrap_or_default();
        let state = Arc::new(LlTrackState {
            id: track.id,
            kind: track.kind,
            track: RwLock::new(track.clone()),
            init: RwLock::new(Bytes::from(init)),
            segments: Mutex::new(BTreeMap::new()),
            complete: Mutex::new(BTreeSet::new()),
            next_segment: Mutex::new(1),
            retain_segments: (config.time_shift.as_secs_f64()
                / config.segment_duration.as_secs_f64().max(0.001))
            .ceil()
            .max(2.0) as u64,
            max_retained_bytes: LL_DASH_MAX_RETAINED_BYTES,
            notify: Notify::new(),
        });
        tracks.push(state.clone());
        plans.push((state, segmenter));
    }
    let state = Arc::new(LlState {
        tracks: tracks.clone(),
        availability_start: Mutex::new(None),
        start_notify: Notify::new(),
        generation: AtomicU64::new(0),
    });
    let (mut receiver, startup) = mount.subscribe_with_startup();
    let cancel = mount.cancellation_token();
    let task_state = state.clone();
    let task_mount = mount.clone();
    let task_config = config.clone();
    let initial_desc = mount.description();
    let mut current_layout = video_layout(&initial_desc);
    tokio::spawn(async move {
        let mut startup = std::collections::VecDeque::from(startup);
        let mut awaiting_keyframe = true;
        let mut video_fmtp: Option<String> = None;
        let mut seen_video = false;
        loop {
            let unit = if let Some(unit) = startup.pop_front() {
                unit
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    result = receiver.recv() => match result {
                        Ok(unit) => unit,
                        Err(rtflow_mount::FrameRecvError::Lagged(_)) => {
                            awaiting_keyframe = true;
                            continue;
                        }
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
            if matches!(unit.codec, Codec::H264 | Codec::H265) && unit.is_keyframe {
                let mut desc_now = (*task_mount.description()).clone();
                let announced = task_mount.announce_fmtp();
                for track in &mut desc_now.tracks {
                    if let Some(fmtp) = announced.get(&track.id) {
                        track.fmtp = Some(fmtp.clone());
                    }
                }
                let layout_now = video_layout(&desc_now);
                let fmtp_now = keyframe_fmtp(unit.codec, &unit.data);
                let layout_changed = layout_now.is_some() && layout_now != current_layout;
                let fmtp_changed = seen_video && fmtp_now.as_deref() != video_fmtp.as_deref();
                if layout_changed || fmtp_changed {
                    for (track_state, segmenter) in &mut plans {
                        let Some(new_track) = desc_now
                            .tracks
                            .iter()
                            .find(|track| {
                                track.id == track_state.id && track.kind == track_state.kind
                            })
                            .cloned()
                        else {
                            continue;
                        };
                        *track_state
                            .track
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = new_track.clone();
                        let Some(spec) = track_spec(&new_track) else {
                            continue;
                        };
                        let samples = chunk_samples(&new_track, task_config.chunk_duration);
                        let Ok(fresh) = LlSegmenter::new(
                            vec![spec],
                            broadcast_core::timescale!(90_000),
                            task_config.segment_duration,
                            samples,
                            transmux::segment_log::LogCapacity::Window(
                                NonZeroUsize::new(2).unwrap_or(NonZeroUsize::MIN),
                            ),
                            pending_limits(),
                        ) else {
                            continue;
                        };
                        let init = fresh.init_segment().unwrap_or_default();
                        *track_state
                            .init
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Bytes::from(init);
                        track_state
                            .segments
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clear();
                        track_state
                            .complete
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clear();
                        *track_state
                            .next_segment
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = 1;
                        *segmenter = fresh;
                        track_state.notify.notify_waiters();
                    }
                    task_state.generation.fetch_add(1, Ordering::Release);
                    current_layout = layout_now;
                    tracing::info!(
                        layout_changed,
                        fmtp_changed,
                        "LL-DASH: parameters changed; rebuilt segmenters"
                    );
                }
                if fmtp_now.is_some() {
                    video_fmtp = fmtp_now;
                    seen_video = true;
                }
            }
            let index = plans
                .iter()
                .position(|(track, _)| track.id == unit.track_id);
            if let Some(index) = index
                && let Some((track, _)) = plans.get(index)
            {
                let track = track.clone();
                let sample = {
                    let desc = track
                        .track
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    to_sample(&unit, &desc)
                };
                let Some(sample) = sample else {
                    continue;
                };
                if plans.get_mut(index).is_none_or(|plan| {
                    plan.1
                        .push(TrackId::new(u32::from(track.id) + 1), sample)
                        .is_err()
                }) {
                    continue;
                }
                let chunks = match plans.get_mut(index) {
                    Some(plan) => drain_chunks(&mut plan.1),
                    None => Vec::new(),
                };
                if !chunks.is_empty() {
                    task_state.mark_start();
                }
                store_chunks(&track, chunks);
            }
        }
        for (track, segmenter) in &mut plans {
            let _ = segmenter.flush();
            store_chunks(track, drain_chunks(segmenter));
            track
                .complete
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(
                    track
                        .segments
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .keys()
                        .copied(),
                );
            track.notify.notify_waiters();
        }
    });

    let manifest_state = state.clone();
    let manifest_config = config.clone();
    let manifest: Handler = Arc::new(move |_req, writer| {
        let state = manifest_state.clone();
        let config = manifest_config.clone();
        Box::pin(async move {
            let mut writer = writer;
            if state.start() == SystemTime::UNIX_EPOCH {
                let notified = state.start_notify.notified();
                let _ = tokio::time::timeout(Duration::from_secs(5), notified).await;
            }
            if state.start() == SystemTime::UNIX_EPOCH {
                writer
                    .write_body(
                        503,
                        "application/dash+xml",
                        b"<MPD/>\n<!-- No chunks available yet -->",
                    )
                    .await?;
                return Ok(writer);
            }
            let body = generate_ll_mpd(&state, &config);
            writer
                .write_body(200, "application/dash+xml", body.as_bytes())
                .await?;
            Ok(writer)
        })
    });

    let init_state = state.clone();
    let init: Handler = Arc::new(move |req, writer| {
        let state = init_state.clone();
        Box::pin(async move { serve_init(req, writer, &state).await })
    });

    let segment_state = state.clone();
    let segment: Handler = Arc::new(move |req, writer| {
        let state = segment_state.clone();
        Box::pin(async move { serve_segment(req, writer, &state).await })
    });

    LlDashHandlers {
        manifest,
        init,
        segment,
    }
}

fn chunk_samples(track: &TrackDescription, chunk: Duration) -> usize {
    if track.kind == MediaKind::Video {
        let fps = track
            .frame_rate
            .map(|(n, d)| f64::from(n) / f64::from(d))
            .unwrap_or(25.0);
        (fps * chunk.as_secs_f64()).round().max(1.0) as usize
    } else {
        (f64::from(track.clock_rate) * chunk.as_secs_f64() / 1024.0)
            .round()
            .max(1.0) as usize
    }
}

fn to_sample(unit: &AccessUnit, track: &TrackDescription) -> Option<Sample> {
    let timescale = u64::from(track.clock_rate.max(1));
    let ticks = |duration: Duration| {
        (duration.as_secs().saturating_mul(timescale).saturating_add(
            u64::from(duration.subsec_nanos())
                .saturating_mul(timescale)
                .checked_div(1_000_000_000)
                .unwrap_or(0),
        )) as i64
    };
    let dts = ticks(unit.dts.unwrap_or(unit.pts));
    let pts = ticks(unit.pts);
    let duration = if track.kind == MediaKind::Video {
        track
            .frame_rate
            .map(|(n, d)| {
                (timescale
                    .checked_mul(u64::from(d))
                    .and_then(|v| v.checked_div(u64::from(n).max(1)))
                    .unwrap_or(0)) as u32
            })
            .unwrap_or(3000)
    } else {
        1024
    };
    let sample = if matches!(unit.codec, Codec::Aac | Codec::Pcma | Codec::Pcmu) {
        Sample::from_raw(unit.data.to_vec(), Some(dts), Some(pts), Some(duration))
    } else {
        Sample::from_annexb(
            &unit.data,
            Some(dts),
            Some(pts),
            Some(duration),
            unit.is_keyframe,
        )
    };
    sample.ok()
}

/// Un-cut hold bounds for the LL-DASH segmenter (see the HLS segmenter's
/// identical bound): a stream that never produces a sync sample is refused
/// instead of buffering without limit.
fn pending_limits() -> transmux::segmenter::PendingLimits {
    transmux::segmenter::PendingLimits {
        max_samples: NonZeroUsize::new(7_200).unwrap_or(NonZeroUsize::MIN),
        max_bytes: NonZeroUsize::new(32 * 1024 * 1024).unwrap_or(NonZeroUsize::MIN),
    }
}

/// Drain the segmenter's finished chunks. Each chunk is a CMAF fragment
/// (`MuxOutput::Bytes`); a chunk that opens a segment starts with a `styp`
/// (segment type) box, which is how the per-segment HTTP response is split.
fn drain_chunks(segmenter: &mut LlSegmenter) -> Vec<Bytes> {
    let mut out = Vec::new();
    while let Some(output) = segmenter.poll() {
        if let MuxOutput::Bytes(bytes) = output {
            out.push(bytes);
        }
    }
    out
}

fn chunk_starts_segment(bytes: &Bytes) -> bool {
    bytes.len() >= 8 && bytes.get(4..8) == Some(b"styp".as_slice())
}

/// Segment number for each chunk of a batch. `current` is the segment being
/// written and `open` whether it already holds chunks; a chunk that starts
/// with `styp` opens the next segment, completing the previous one.
fn next_segments(current: u64, open: bool, chunks: &[Bytes]) -> Vec<u64> {
    let mut segment = current;
    let mut open = open;
    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let starts = chunk_starts_segment(chunk);
        if starts && open {
            segment = segment.saturating_add(1);
        }
        if starts {
            open = true;
        }
        out.push(segment);
    }
    out
}

fn store_chunks(track: &LlTrackState, chunks: Vec<Bytes>) {
    if chunks.is_empty() {
        return;
    }
    let mut segments = track
        .segments
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut complete = track
        .complete
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut next = track
        .next_segment
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut current = *next;
    let numbers = next_segments(current, segments.contains_key(&current), &chunks);
    for (number, chunk) in numbers.into_iter().zip(chunks) {
        if number != current {
            complete.insert(current);
            current = number;
        }
        segments.entry(number).or_default().push(chunk);
    }
    *next = current;
    if let Some(last) = segments.keys().next_back().copied() {
        let cutoff = last.saturating_sub(track.retain_segments);
        segments.retain(|number, _| *number > cutoff);
        complete.retain(|number| *number > cutoff);
    }
    // Byte budget on top of the segment-count retention: evict the oldest
    // segments (never the newest) while retained bytes exceed the ceiling.
    let mut total_bytes: usize = segments
        .values()
        .flat_map(|chunks| chunks.iter())
        .map(|chunk| chunk.len())
        .sum();
    while total_bytes > track.max_retained_bytes && segments.len() > 1 {
        let Some((oldest, oldest_bytes)) = segments.iter().next().map(|(number, chunks)| {
            (
                *number,
                chunks.iter().map(|chunk| chunk.len()).sum::<usize>(),
            )
        }) else {
            break;
        };
        segments.remove(&oldest);
        complete.remove(&oldest);
        total_bytes = total_bytes.saturating_sub(oldest_bytes);
    }
    drop(segments);
    drop(complete);
    track.notify.notify_waiters();
}
fn parse_track<'a>(
    file: &str,
    tracks: &'a [Arc<LlTrackState>],
) -> Option<(&'a Arc<LlTrackState>, Option<u64>, bool)> {
    let (prefix, rest) = if let Some(rest) = file.strip_prefix("video-") {
        ("video", rest)
    } else {
        ("audio", file.strip_prefix("audio-")?)
    };
    let _ = prefix;
    if let Some(id) = rest.strip_suffix("-init.mp4") {
        let id = id.parse::<u8>().ok()?;
        return tracks
            .iter()
            .find(|track| track.id == id)
            .map(|track| (track, None, true));
    }
    let (id, segment) = rest.split_once('-')?;
    let id = id.parse::<u8>().ok()?;
    let segment = segment
        .strip_suffix(".m4s")
        .and_then(|value| value.parse::<u64>().ok())?;
    tracks
        .iter()
        .find(|track| track.id == id)
        .map(|track| (track, Some(segment), false))
}

async fn serve_init<W: AsyncWrite + Unpin>(
    req: HttpRequest,
    mut writer: ResponseWriter<W>,
    state: &LlState,
) -> rtflow_core::error::Result<ResponseWriter<W>> {
    let file = req.path.rsplit('/').next().unwrap_or("");
    let Some((track, _, true)) = parse_track(file, &state.tracks) else {
        writer.write_body(404, "text/plain", b"not found").await?;
        return Ok(writer);
    };
    let content_type = if track.kind == MediaKind::Video {
        "video/mp4"
    } else {
        "audio/mp4"
    };
    let init = track
        .init
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    writer.write_body(200, content_type, &init).await?;
    Ok(writer)
}

async fn serve_segment<W: AsyncWrite + Unpin>(
    req: HttpRequest,
    mut writer: ResponseWriter<W>,
    state: &LlState,
) -> rtflow_core::error::Result<ResponseWriter<W>> {
    let file = req.path.rsplit('/').next().unwrap_or("");
    let Some((track, Some(segment), false)) = parse_track(file, &state.tracks) else {
        writer.write_body(404, "text/plain", b"not found").await?;
        return Ok(writer);
    };
    // Wait briefly for the first chunk of a newly advertised segment.
    let deadline = tokio::time::Instant::now()
        .checked_add(Duration::from_secs(5))
        .unwrap_or_else(tokio::time::Instant::now);
    loop {
        if track
            .segments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&segment)
        {
            break;
        }
        let notified = track.notify.notified();
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            writer
                .write_body(404, "text/plain", b"segment not available")
                .await?;
            return Ok(writer);
        }
    }
    let content_type = if track.kind == MediaKind::Video {
        "video/iso.segment"
    } else {
        "audio/iso.segment"
    };
    writer
        .write_chunked_headers(content_type, &[("Access-Control-Allow-Origin", "*")])
        .await?;
    let mut sent = 0usize;
    loop {
        let (chunks, complete) = {
            let segments = track
                .segments
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let chunks = segments.get(&segment).cloned().unwrap_or_default();
            let complete = track
                .complete
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&segment);
            (chunks, complete)
        };
        while sent < chunks.len() {
            let Some(chunk) = chunks.get(sent) else { break };
            writer.write_chunk(chunk).await?;
            sent = sent.saturating_add(1);
        }
        if complete {
            break;
        }
        let notified = track.notify.notified();
        if tokio::time::timeout(Duration::from_secs(5), notified)
            .await
            .is_err()
        {
            break;
        }
    }
    writer.write_raw(b"0\r\n\r\n").await?;
    writer.flush().await?;
    Ok(writer)
}

fn generate_ll_mpd(state: &LlState, config: &LlDashConfig) -> String {
    let start = state.start();
    let ast = start
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let publish = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let ato =
        (config.segment_duration.as_secs_f64() - config.chunk_duration.as_secs_f64()).max(0.0);
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!(
        "<MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"dynamic\" profiles=\"urn:mpeg:dash:profile:isoff-live:2011\" minBufferTime=\"PT2.000S\" availabilityStartTime=\"{}\" publishTime=\"{}\" minimumUpdatePeriod=\"PT{:.3}S\" timeShiftBufferDepth=\"PT{:.3}S\" suggestedPresentationDelay=\"PT2.000S\">\n",
        iso8601(ast),
        iso8601(publish),
        config.chunk_duration.as_secs_f64(),
        config.time_shift.as_secs_f64()
    ));
    xml.push_str(&format!(
        "  <ServiceDescription id=\"0\"><Latency target=\"{}\"/></ServiceDescription>\n",
        config.latency_target.as_millis()
    ));
    let suffix = match state.generation.load(Ordering::Acquire) {
        0 => String::new(),
        generation => format!("?g={generation}"),
    };
    xml.push_str("  <Period id=\"0\" start=\"PT0S\">\n");
    for track in &state.tracks {
        let desc = track
            .track
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mime = if track.kind == MediaKind::Video {
            "video/mp4"
        } else {
            "audio/mp4"
        };
        let codec = match desc.codec {
            Codec::H264 => "avc1.42E01E",
            Codec::H265 => "hvc1.1.6.L93.B0",
            Codec::Aac => "mp4a.40.2",
            _ => "avc1.42E01E",
        };
        let timescale = desc.clock_rate.max(1);
        let duration = (config.segment_duration.as_secs_f64() * f64::from(timescale)).round();
        let prefix = format!(
            "{}-{}",
            if track.kind == MediaKind::Video {
                "video"
            } else {
                "audio"
            },
            track.id
        );
        xml.push_str(&format!(
            "    <AdaptationSet mimeType=\"{mime}\" segmentAlignment=\"true\" startWithSAP=\"1\">\n      <Representation id=\"{prefix}\" codecs=\"{codec}\" bandwidth=\"1000000\""
        ));
        if let Some((width, height)) = desc.width.zip(desc.height) {
            xml.push_str(&format!(" width=\"{width}\" height=\"{height}\""));
        }
        if track.kind == MediaKind::Audio {
            xml.push_str(&format!(" audioSamplingRate=\"{}\"", desc.clock_rate));
        }
        xml.push_str(&format!(
            ">\n        <SegmentTemplate timescale=\"{timescale}\" startNumber=\"1\" duration=\"{duration:.0}\" availabilityTimeOffset=\"{ato:.3}\" availabilityTimeComplete=\"false\" initialization=\"{prefix}-init.mp4{suffix}\" media=\"{prefix}-$Number$.m4s{suffix}\"/>\n      </Representation>\n    </AdaptationSet>\n"
        ));
    }
    xml.push_str("  </Period>\n");
    if let Some(url) = &config.utc_timing_url {
        xml.push_str(&format!(
            "  <UTCTiming schemeIdUri=\"urn:mpeg:dash:utc:http-iso:2014\" value=\"{url}\"/>\n"
        ));
    }
    xml.push_str("</MPD>\n");
    xml
}

fn iso8601(duration: Duration) -> String {
    let secs = duration.as_secs();
    let days = secs / 86_400;
    let time = secs % 86_400;
    let (year, month, day) = days_to_ymd(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        time / 3600,
        (time % 3600) / 60,
        time % 60
    )
}

fn days_to_ymd(days: u64) -> (u64, u64, u64) {
    let z = days.saturating_add(719_468);
    let era = z.checked_div(146_097).unwrap_or(0);
    let doe = z.saturating_sub(era.saturating_mul(146_097));
    let yoe = doe
        .saturating_sub(doe.checked_div(1460).unwrap_or(0))
        .saturating_add(doe.checked_div(36524).unwrap_or(0))
        .saturating_sub(doe.checked_div(146_096).unwrap_or(0))
        .checked_div(365)
        .unwrap_or(0);
    let y = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe.saturating_sub(
        yoe.saturating_mul(365)
            .saturating_add(yoe.checked_div(4).unwrap_or(0))
            .saturating_sub(yoe.checked_div(100).unwrap_or(0)),
    );
    let mp = doy
        .saturating_mul(5)
        .saturating_add(2)
        .checked_div(153)
        .unwrap_or(0);
    let d = doy
        .saturating_sub(
            mp.saturating_mul(153)
                .saturating_add(2)
                .checked_div(5)
                .unwrap_or(0),
        )
        .saturating_add(1);
    let m = if mp < 10 {
        mp.saturating_add(3)
    } else {
        mp.saturating_sub(9)
    };
    (if m <= 2 { y.saturating_add(1) } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(box_type: &[u8; 4]) -> Bytes {
        let mut bytes = vec![0u8, 0, 0, 16];
        bytes.extend_from_slice(box_type);
        bytes.extend_from_slice(&[0u8; 8]);
        Bytes::from(bytes)
    }

    #[test]
    fn styp_opens_a_new_segment_only_once_one_is_open() {
        let chunks = [
            chunk(b"styp"),
            chunk(b"moof"),
            chunk(b"styp"),
            chunk(b"moof"),
        ];
        // First batch: nothing is open yet, the opening chunk belongs to 1.
        assert_eq!(next_segments(1, false, &chunks[..2]), vec![1, 1]);
        // Later batch: the previous segment was open, so `styp` starts 2.
        assert_eq!(next_segments(1, true, &chunks[2..]), vec![2, 2]);
    }

    #[test]
    fn chunk_starts_segment_requires_a_styp_at_the_head() {
        assert!(chunk_starts_segment(&chunk(b"styp")));
        assert!(!chunk_starts_segment(&chunk(b"moof")));
        assert!(!chunk_starts_segment(&Bytes::from_static(b"short")));
    }
}
