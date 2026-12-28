use bytes::Bytes;
use std::{collections::HashMap, time::Duration};
use tokio::sync::broadcast;

use rtflow_media::{AccessUnit, Codec, MediaDescription, MediaKind};

pub mod adapter;
mod entries;
mod init;
mod media;
mod sps;
mod ts;

pub use self::ts::track_spec;
pub use adapter::HlsSegmenterMuxer;
pub(crate) mod util;

use self::init::build_init_segment;
use self::media::build_media_segment;
use self::ts::TsPipeline;
use self::util::{
    annex_b_to_length_prefixed, codec_config_from_annex_b, codec_config_from_fmtp,
    dimensions_from_keyframe,
};

/// Hard safety bound for a segment whose timestamps never advance.
const MAX_SAMPLES_PER_SEGMENT: usize = 10_000;

/// Un-cut hold bounds for the live segmenters. A stream whose encoder never
/// produces the sync sample a segment must open on is refused (the error is
/// logged and the mount stops producing) instead of buffering without limit;
/// 7200 samples is 4 minutes at 30 fps, 32 MiB bounds the coded bytes.
pub(crate) fn pending_limits() -> transmux::segmenter::PendingLimits {
    transmux::segmenter::PendingLimits {
        max_samples: std::num::NonZeroUsize::new(7_200).unwrap_or(std::num::NonZeroUsize::MIN),
        max_bytes: std::num::NonZeroUsize::new(32 * 1024 * 1024)
            .unwrap_or(std::num::NonZeroUsize::MIN),
    }
}

/// Configuration for the fMP4 segmenter.
#[derive(Clone, Debug)]
pub struct SegmenterConfig {
    /// Target segment duration.
    pub segment_duration: Duration,
    /// Maximum number of segments to keep in the ring buffer.
    pub lookback_count: usize,
}

impl Default for SegmenterConfig {
    fn default() -> Self {
        Self {
            segment_duration: Duration::from_secs(2),
            // Embedded budget (docs/audits/embedded-resource.md P1-6):
            // lookback segments are retained in RAM after finalization,
            // so 2s×bitrate×lookback caps the HLS writer peak (5→3 saves
            // ~2×segment bytes, e.g. 2MB at 1080p 4Mbps).
            lookback_count: 3,
        }
    }
}

/// Container written for a completed segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SegmentFormat {
    /// fMP4 (init + moof/mdat), used by VOD and static HLS.
    Fmp4,
    /// MPEG-TS (PAT/PMT/PES), used by live HLS.
    MpegTs,
}

/// 关键帧自带的参数集 → fmtp（与 `MountHandle::auto_inject_fmtp` 同一套编码）。
///
/// 热重配（改分辨率/编码参数）后新 IDR 会带新的 SPS/PPS；两个直播切片器都靠它判断
/// "init 段要换、播放列表要打断点"——挂载点的 `announce_fmtp` 只记第一份参数集，不能用在
/// 这里（它会一直是旧 SPS）。
pub fn keyframe_fmtp(codec: Codec, data: &[u8]) -> Option<String> {
    use rtflow_media::bitstream::{h264_fmtp, h264_parameter_sets, h265_fmtp, h265_parameter_sets};
    match codec {
        Codec::H264 => {
            let sets = h264_parameter_sets(data);
            Some(h264_fmtp(sets.sps.as_deref()?, sets.pps.as_deref()?))
        }
        Codec::H265 => {
            let sets = h265_parameter_sets(data);
            Some(h265_fmtp(
                sets.vps.as_deref()?,
                sets.sps.as_deref()?,
                sets.pps.as_deref()?,
            ))
        }
        _ => None,
    }
}

/// 视频轨的“尺寸/帧率指纹”：热重配改分辨率时它会变（hi-ipc 会 update_description）。
///
/// 参数集不一定每个 IDR 都重复（本板实测分片里没有 in-band SPS），所以挂载点描述是最可靠
/// 的“换 init 段”信号；关键帧 fmtp 只作为补充（有的平台每个 IDR 都带参数集）。
/// (width, height, frame_rate) of the video track; changes on hot-reconfig.
pub type VideoLayout = (Option<u32>, Option<u32>, Option<(u32, u32)>);

pub fn video_layout(description: &MediaDescription) -> Option<VideoLayout> {
    description
        .tracks
        .iter()
        .find(|track| matches!(track.kind, MediaKind::Video))
        .map(|track| (track.width, track.height, track.frame_rate))
}

/// HLS 输出的是 fMP4，浏览器 MSE 只认 H.264/H.265 + AAC 的 avcC/hvcC/esds。
///
/// G.711（pcm_alaw/pcm_mulaw）封进 fMP4 会让 hls.js 的 appendBuffer 直接抛
/// bufferAppendingError——**整条流都放不出来，连视频也不行**（真机踩过）。
/// 与 LL-HLS 的 track_spec 口径保持一致：解不了的轨道根本不封。
pub(crate) fn hls_playable(codec: Codec) -> bool {
    matches!(
        codec,
        Codec::H264
            | Codec::H265
            | Codec::VP8
            | Codec::VP9
            | Codec::AV1
            | Codec::AAC
            | Codec::OPUS
            | Codec::AC3
            | Codec::EAC3
    )
}

/// One subtitle cue attached to a media segment (plain text, media
/// timeline). Empty text is a cue clear.
#[derive(Clone, Debug)]
pub struct SubtitleCue {
    pub start: Duration,
    pub end: Duration,
    pub text: String,
}

/// A completed HLS segment.
#[derive(Clone, Debug)]
pub struct Segment {
    /// Sequence number (monotonically increasing).
    pub sequence: u64,
    /// Actual duration of this segment.
    pub duration: Duration,
    /// Init segment data (ftyp + moov).
    pub init: Bytes,
    /// Media segment data (moof + mdat).
    pub data: Bytes,
    /// Whether this segment starts with a keyframe.
    pub starts_with_keyframe: bool,
    /// Whether a decoder discontinuity precedes this segment.
    pub discontinuity: bool,
    /// Global discontinuity sequence number of this segment (Some when
    /// `discontinuity`), for EXT-X-DISCONTINUITY-SEQUENCE alignment.
    pub discontinuity_sequence: Option<u32>,
    /// Timestamp of the first sample in the segment.
    pub timestamp: Duration,
    /// Container format of `data`.
    pub format: SegmentFormat,
    /// Subtitle cues whose PTS falls in this segment (empty when the
    /// source has no subtitle track or no cues in this window).
    pub subtitles: Vec<SubtitleCue>,
    /// SCTE-35 splice events in this segment as (sample PTS, event);
    /// written as emsg boxes by the fMP4 builder.
    pub events: Vec<(Duration, rtflow_media::scte35::SpliceInsert)>,
}

struct TrackState {
    kind: MediaKind,
    timescale: u32,
    samples: Vec<SampleEntry>,
    last_dts: Option<Duration>,
    /// Last PTS pushed for this track, for reset detection against the
    /// track's own timeline (audio and video clocks are independent; a
    /// global comparison would mistake their long-term baseline drift
    /// for a stream reset).
    last_pts: Option<Duration>,
    codec_config: Option<Bytes>,
    /// Dimensions learned from the first parsed keyframe (AV1/VP9/VP8
    /// sources whose SDP has no framesize; tkhd/stsd would otherwise be 0).
    dimensions: Option<(u16, u16)>,
}

struct SampleEntry {
    data: Bytes,
    pts: Duration,
    dts: Duration,
    is_keyframe: bool,
    duration: Duration,
}

pub struct Segmenter {
    config: SegmenterConfig,
    description: MediaDescription,
    tracks: Vec<TrackState>,
    track_indices: HashMap<u8, usize>,
    current_segment_pts: Option<Duration>,
    sequence: u64,
    tx: broadcast::Sender<Segment>,
    init_segment: Option<Bytes>,
    next_discontinuity: bool,
    /// Monotonic counter of discontinuities ever generated.
    discontinuity_counter: u32,
    ts_pipeline: Option<TsPipeline>,
    pending_subtitles: std::collections::VecDeque<(Duration, String)>,
    pending_events: std::collections::VecDeque<(Duration, rtflow_media::scte35::SpliceInsert)>,
    mpeg_ts: bool,
}

/// Drain queued subtitle cues with PTS before `segment_end`, stamping
/// each cue's end from the next cue or the segment end.
/// Drain queued SCTE-35 events with sample PTS before `segment_end`.
pub fn take_events(
    pending: &mut std::collections::VecDeque<(Duration, rtflow_media::scte35::SpliceInsert)>,
    segment_end: Duration,
) -> Vec<(Duration, rtflow_media::scte35::SpliceInsert)> {
    let mut out = Vec::new();
    while pending.front().is_some_and(|(pts, _)| *pts < segment_end) {
        let Some(pair) = pending.pop_front() else {
            break;
        };
        out.push(pair);
    }
    out
}

pub fn take_subtitles(
    pending: &mut std::collections::VecDeque<(Duration, String)>,
    segment_end: Duration,
) -> Vec<SubtitleCue> {
    let mut out = Vec::new();
    while pending.front().is_some_and(|(pts, _)| *pts < segment_end) {
        let Some((pts, text)) = pending.pop_front() else {
            break;
        };
        let end = pending
            .front()
            .map_or(segment_end, |(next_pts, _)| (*next_pts).min(segment_end))
            .max(pts);
        out.push(SubtitleCue {
            start: pts,
            end,
            text,
        });
    }
    out
}

impl Segmenter {
    pub fn new(config: SegmenterConfig, description: &MediaDescription) -> Self {
        let (tx, _) = broadcast::channel(config.lookback_count.max(2));
        let track_indices = description
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| (track.id, index))
            .collect();
        let tracks = description
            .tracks
            .iter()
            .map(|t| TrackState {
                kind: t.kind,
                timescale: t.clock_rate,
                samples: Vec::new(),
                last_dts: None,
                last_pts: None,
                codec_config: None,
                dimensions: None,
            })
            .collect();

        Self {
            config,
            description: description.clone(),
            tracks,
            track_indices,
            current_segment_pts: None,
            sequence: 0,
            tx,
            init_segment: None,
            next_discontinuity: false,
            discontinuity_counter: 0,
            ts_pipeline: None,
            pending_subtitles: std::collections::VecDeque::new(),
            pending_events: std::collections::VecDeque::new(),
            mpeg_ts: false,
        }
    }

    /// Create a live segmenter that emits MPEG-TS segments via the
    /// `transmux` streaming TS-HLS segmenter. Falls back to fMP4 when the
    /// description lacks a usable AVC/AAC configuration.
    pub fn new_mpegts(config: SegmenterConfig, description: &MediaDescription) -> Self {
        let ts_pipeline = TsPipeline::new(description, &config);
        let mut segmenter = Self::new(config, description);
        segmenter.mpeg_ts = ts_pipeline.is_some();
        segmenter.ts_pipeline = ts_pipeline;
        segmenter
    }

    /// Subscribe to completed segments.
    pub fn subscribe(&self) -> broadcast::Receiver<Segment> {
        self.tx.subscribe()
    }

    /// Update track fmtp parameters (e.g., from a late ANNOUNCE SDP).
    ///
    /// If a track's `codec_config` has not yet been extracted from the stream,
    /// this also attempts to initialize it from `sprop-parameter-sets` in the fmtp.
    pub fn update_fmtp(&mut self, fmtp_map: &HashMap<u8, std::sync::Arc<str>>) {
        for track_desc in &mut self.description.tracks {
            if let Some(fmtp) = fmtp_map.get(&track_desc.id) {
                track_desc.fmtp = Some(fmtp.clone());
            }
        }
        // Try to initialize codec_config from fmtp for tracks that don't have it yet
        for (i, track_desc) in self.description.tracks.iter().enumerate() {
            if let Some(state) = self.tracks.get_mut(i)
                && state.codec_config.is_none()
            {
                state.codec_config = codec_config_from_fmtp(track_desc);
                tracing::debug!(
                    track_id = track_desc.id,
                    codec_config_len = state.codec_config.as_ref().map(|c| c.len()).unwrap_or(0),
                    "Segmenter update_fmtp codec_config"
                );
            }
        }
    }

    /// Push an AccessUnit into the segmenter. Segments are cut immediately before
    /// the first keyframe at or after the target duration, so every new video
    /// segment begins at a random access point.
    /// Set the next sequence number before the first push. Used when a
    /// segmenter is recreated for a long-lived live mount: the playlist's
    /// EXT-X-MEDIA-SEQUENCE must never go backwards.
    pub fn set_sequence(&mut self, sequence: u64) {
        self.sequence = sequence;
        if let Some(pipeline) = &mut self.ts_pipeline {
            pipeline.set_sequence(sequence);
        }
    }

    pub fn push(&mut self, unit: AccessUnit) {
        // Subtitle cues are collected separately and attached to the
        // media segment whose window contains their PTS; they never
        // enter the fMP4/TS media payloads.
        if self
            .track_indices
            .get(&unit.track_id)
            .and_then(|&index| self.tracks.get(index))
            .is_some_and(|track| {
                track.kind == MediaKind::Subtitle || track.kind == MediaKind::Metadata
            })
        {
            if unit.codec == Codec::TEXT {
                let text = String::from_utf8_lossy(&unit.data).into_owned();
                self.pending_subtitles.push_back((unit.pts, text));
            } else if unit.codec == Codec::SCTE35
                && let Some(rtflow_media::scte35::Scte35Command::SpliceInsert(event)) =
                    rtflow_media::scte35::parse_scte35_section(&unit.data)
            {
                self.pending_events.push_back((unit.pts, event));
            }
            return;
        }
        if self.mpeg_ts && self.ts_pipeline.is_some() {
            let mut completed = Vec::new();
            if let Some(pipeline) = &mut self.ts_pipeline {
                completed = pipeline.push(unit);
            }
            for mut segment in completed {
                // TS-pipeline segment timestamps are cumulative media
                // time from the same origin as cue PTS, so the window
                // [timestamp-duration, timestamp) aligns the cues.
                segment.subtitles = take_subtitles(&mut self.pending_subtitles, segment.timestamp);
                segment.events = take_events(&mut self.pending_events, segment.timestamp);
                let _ = self.tx.send(segment);
            }
            return;
        }
        let Some(&track_index) = self.track_indices.get(&unit.track_id) else {
            return;
        };
        let pts = unit.pts;
        let has_video = self
            .tracks
            .iter()
            .any(|track| track.kind == MediaKind::Video);
        // Timestamps can stall (broken encoder/ingest). A pure PTS-based cut
        // then never fires and `samples` grows without bound; force a cut at
        // the hard sample cap for audio-only streams. Video must never be cut
        // mid-GOP: a segment that does not start at an IDR is undecodable.
        if self
            .tracks
            .get(track_index)
            .is_some_and(|track| track.samples.len() >= MAX_SAMPLES_PER_SEGMENT)
            && !has_video
        {
            self.finalize_segment(pts);
        }
        // A reset of this track's own timeline (timestamp wrap / source
        // restart) is detected against the track's last PTS. A global
        // comparison against the segment start would mistake independent
        // audio/video clock baselines for a reset once they drift >30 s
        // apart — which produced a discontinuity storm and 0-length
        // segments on long-running multi-track streams.
        let track_reset = self
            .tracks
            .get(track_index)
            .and_then(|track| track.last_pts)
            .is_some_and(|last| last.saturating_sub(pts) > Duration::from_secs(30));
        // The reset flag must land on the segment *after* the cut (the one
        // starting at the restart frame), not on the finalized pre-reset
        // segment: players reset their decoder where they see the flag.
        let mut delayed_discontinuity = false;
        let starts_new_segment = if track_reset {
            delayed_discontinuity = true;
            true
        } else {
            self.current_segment_pts.is_some_and(|start| {
                if pts < start {
                    // A small backward delta is just the difference
                    // between track start baselines (audio vs video) and
                    // must not cut a segment.
                    return false;
                }
                let elapsed = pts.saturating_sub(start);
                if elapsed < self.config.segment_duration {
                    return false;
                }
                let hard_limit = self
                    .config
                    .segment_duration
                    .saturating_mul(2)
                    .max(Duration::from_millis(1));
                if elapsed >= hard_limit && !has_video {
                    // Hard time-based cut is only valid for audio-only
                    // streams. Cutting a video segment before an IDR makes
                    // every following segment undecodable (HLS.js black
                    // screen, ffprobe "missing reference picture").
                    return true;
                }
                // Regular cut: align with a video random-access point.
                unit.is_keyframe
                    && matches!(
                        unit.codec,
                        Codec::H264 | Codec::H265 | Codec::VP8 | Codec::VP9 | Codec::AV1
                    )
            })
        };
        if unit.is_keyframe
            && matches!(
                unit.codec,
                Codec::H264 | Codec::H265 | Codec::VP8 | Codec::VP9 | Codec::AV1
            )
        {
            tracing::debug!(?pts, ?self.current_segment_pts, "HLS video random-access point");
        }
        // Learn the codec configuration *before* a possible cut: the first
        // keyframe of a recording that started mid-GOP both carries the
        // SPS/PPS and triggers finalization of the previous segment. Building
        // the init segment first would cache an empty avcC/hvcC.
        if let Some(track) = self.tracks.get_mut(track_index) {
            if track.codec_config.is_none() {
                track.codec_config = codec_config_from_annex_b(unit.codec, &unit.data);
            }
            if track.dimensions.is_none() && unit.is_keyframe {
                track.dimensions = dimensions_from_keyframe(unit.codec, &unit.data);
            }
        }
        if starts_new_segment {
            self.finalize_segment(pts);
        }
        // Apply a pending reset flag to the *new* segment only.
        if delayed_discontinuity {
            self.next_discontinuity = true;
        }
        if self.current_segment_pts.is_none() {
            self.current_segment_pts = Some(pts);
        }

        let Some(track) = self.tracks.get_mut(track_index) else {
            return;
        };
        track.last_pts = Some(pts);
        let dts = unit.dts.unwrap_or(pts);
        let sample_duration = track
            .last_dts
            .map(|last| dts.saturating_sub(last))
            .filter(|duration| !duration.is_zero())
            .unwrap_or_else(|| Duration::from_millis(40));
        track.last_dts = Some(dts);
        let data = match unit.codec {
            Codec::H264 | Codec::H265 => annex_b_to_length_prefixed(unit.codec, &unit.data),
            _ => unit.data,
        };
        track.samples.push(SampleEntry {
            data,
            pts,
            dts,
            is_keyframe: unit.is_keyframe,
            duration: sample_duration,
        });
    }

    fn finalize_segment(&mut self, end_pts: Duration) {
        // Check if we have any samples
        let has_samples = self.tracks.iter().any(|t| !t.samples.is_empty());
        if !has_samples {
            return;
        }

        // Build init segment if not cached
        if self.init_segment.is_none() {
            self.init_segment = Some(build_init_segment(&self.description, &self.tracks));
        }

        let segment_pts = self.current_segment_pts.unwrap_or(end_pts);
        let subtitles = take_subtitles(&mut self.pending_subtitles, end_pts);
        let events = take_events(&mut self.pending_events, end_pts);
        // Build media segment
        let segment_data =
            build_media_segment(&mut self.tracks, self.sequence, &events, segment_pts);
        let segment_duration = end_pts.saturating_sub(segment_pts);

        let starts_with_keyframe = self.tracks.iter().any(|track| {
            track.kind == MediaKind::Video
                && track
                    .samples
                    .first()
                    .is_some_and(|sample| sample.is_keyframe)
        });

        let discontinuity_flag = std::mem::take(&mut self.next_discontinuity);
        let segment_discontinuity_sequence = if discontinuity_flag {
            self.discontinuity_counter = self.discontinuity_counter.saturating_add(1);
            Some(self.discontinuity_counter)
        } else {
            None
        };
        let segment = Segment {
            sequence: self.sequence,
            duration: segment_duration,
            init: self.init_segment.clone().unwrap_or_default(),
            data: segment_data,
            starts_with_keyframe,
            discontinuity: discontinuity_flag,
            discontinuity_sequence: segment_discontinuity_sequence,
            timestamp: segment_pts,
            format: SegmentFormat::Fmp4,
            subtitles,
            events,
        };

        tracing::debug!(sequence = segment.sequence, ?segment.duration, "HLS segment finalized");
        let _ = self.tx.send(segment);
        self.sequence = self.sequence.saturating_add(1);
        self.current_segment_pts = Some(end_pts);

        // Clear samples for next segment
        for track in &mut self.tracks {
            track.samples.clear();
        }
    }

    /// Finalize the current segment at the last sample's end.
    ///
    /// DASH uses this to reap an audio segment when its video counterpart is
    /// cut, keeping the two tracks' segment boundaries close without changing
    /// the HLS segmenter's own keyframe-driven cuts.
    pub fn cut_current(&mut self) {
        if self.mpeg_ts {
            return;
        }
        let end = self
            .tracks
            .iter()
            .flat_map(|track| track.samples.iter())
            .map(|sample| sample.pts.saturating_add(sample.duration))
            .max();
        if let Some(end) = end {
            self.finalize_segment(end);
        }
    }

    /// Drop incomplete samples after a transport gap and mark the next segment.
    pub fn reset_after_discontinuity(&mut self) {
        if let Some(pipeline) = &mut self.ts_pipeline {
            pipeline.mark_discontinuity();
        }
        for track in &mut self.tracks {
            track.samples.clear();
            track.last_dts = None;
            track.last_pts = None;
            track.codec_config = None;
            track.dimensions = None;
        }
        self.current_segment_pts = None;
        self.pending_subtitles.clear();
        self.pending_events.clear();
        self.init_segment = None;
        self.next_discontinuity = true;
    }

    /// Flush any remaining samples as a final segment.
    pub fn flush(&mut self) {
        if self.mpeg_ts
            && let Some(pipeline) = &mut self.ts_pipeline
        {
            for segment in pipeline.flush() {
                let _ = self.tx.send(segment);
            }
            return;
        }
        let has_samples = self.tracks.iter().any(|t| !t.samples.is_empty());
        if !has_samples {
            return;
        }

        if self.init_segment.is_none() {
            self.init_segment = Some(build_init_segment(&self.description, &self.tracks));
        }

        let segment_pts = self.current_segment_pts.unwrap_or_default();
        let end_pts = self
            .tracks
            .iter()
            .flat_map(|track| track.samples.iter())
            .map(|sample| sample.pts.saturating_add(sample.duration))
            .max()
            .unwrap_or(segment_pts);
        let subtitles = take_subtitles(&mut self.pending_subtitles, end_pts);
        let events = take_events(&mut self.pending_events, end_pts);
        let segment_data =
            build_media_segment(&mut self.tracks, self.sequence, &events, segment_pts);
        let discontinuity_flag = std::mem::take(&mut self.next_discontinuity);
        let segment_discontinuity_sequence = if discontinuity_flag {
            self.discontinuity_counter = self.discontinuity_counter.saturating_add(1);
            Some(self.discontinuity_counter)
        } else {
            None
        };
        let segment = Segment {
            sequence: self.sequence,
            duration: end_pts.saturating_sub(segment_pts),
            init: self.init_segment.clone().unwrap_or_default(),
            data: segment_data,
            starts_with_keyframe: self.tracks.iter().any(|track| {
                track.kind == MediaKind::Video
                    && track
                        .samples
                        .first()
                        .is_some_and(|sample| sample.is_keyframe)
            }),
            discontinuity: discontinuity_flag,
            discontinuity_sequence: segment_discontinuity_sequence,
            timestamp: segment_pts,
            format: SegmentFormat::Fmp4,
            subtitles,
            events,
        };

        let _ = self.tx.send(segment);
        self.sequence = self.sequence.saturating_add(1);

        for track in &mut self.tracks {
            track.samples.clear();
        }
    }
}
