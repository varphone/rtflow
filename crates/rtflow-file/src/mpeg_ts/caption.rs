//! CEA-608/708 caption extraction for MPEG-TS: probe video PIDs for A/53
//! caption data and turn decoder screen captures into timed-text samples
//! on a synthetic subtitle track.

use super::*;
use rtflow_media::caption::{Caption608Decoder, has_608_captions};
use rtflow_media::caption708::{Caption708Decoder, has_708_captions};
use rtflow_media::teletext::TeletextDecoder;
use std::collections::HashSet;

/// Scan TS packets for A/53 CEA-608/708 data on the given video tracks;
/// returns the set of PIDs that carry captions.
pub(super) fn probe_captions(
    reader: &mut TsReader,
    tracks: &[super::psi::ProgramTrack],
) -> Result<HashSet<u16>> {
    let video_pids: Vec<(u16, bool)> = tracks
        .iter()
        .filter(|track| matches!(track.codec, Codec::H264 | Codec::H265))
        .map(|track| (track.pid, track.codec == Codec::H265))
        .collect();
    let mut found: HashSet<u16> = HashSet::new();
    if video_pids.is_empty() {
        return Ok(found);
    }
    reader.rewind()?;
    for _ in 0..32_768 {
        let Some(packet) = reader.next_packet()? else {
            break;
        };
        let Some(&(_, hevc)) = video_pids.iter().find(|(pid, _)| *pid == packet.pid) else {
            continue;
        };
        if has_608_captions(&packet.payload, hevc) || has_708_captions(&packet.payload, hevc) {
            found.insert(packet.pid);
            if found.len() == video_pids.len() {
                break;
            }
        }
    }
    Ok(found)
}

/// Per-demuxer caption extraction state: one decoder per video PID
/// feeding a single synthetic subtitle track. A captured cue is held
/// until the next distinct cue arrives (its end time), then emitted
/// with that duration; consecutive duplicates are suppressed.
pub(crate) struct CaptionState {
    track_id: u8,
    decoders: HashMap<u16, Caption608Decoder>,
    decoders708: HashMap<u16, Caption708Decoder>,
    seen708: HashSet<u16>,
    pending_cue: Option<(Duration, String)>,
    last_emitted: Option<String>,
}

impl CaptionState {
    pub(super) fn new(track_id: u8) -> Self {
        Self {
            track_id,
            decoders: HashMap::new(),
            decoders708: HashMap::new(),
            seen708: HashSet::new(),
            pending_cue: None,
            last_emitted: None,
        }
    }

    pub(super) fn reset(&mut self) {
        self.decoders.clear();
        self.decoders708.clear();
        self.seen708.clear();
        self.pending_cue = None;
        self.last_emitted = None;
    }

    pub(super) fn push_frame(
        &mut self,
        pid: u16,
        hevc: bool,
        pts: Duration,
        data: &[u8],
        pending: &mut VecDeque<DemuxedSample>,
    ) {
        // CEA-708 takes precedence once it has produced text on this
        // PID: streams carrying both carry the same captions twice.
        let cues708 = self
            .decoders708
            .entry(pid)
            .or_default()
            .push_frame(data, hevc);
        for text in &cues708 {
            if !text.is_empty() {
                self.seen708.insert(pid);
            }
        }
        for text in cues708 {
            self.on_capture(pts, text, pending);
        }
        if self.seen708.contains(&pid) {
            return;
        }
        let decoder = self.decoders.entry(pid).or_default();
        for text in decoder.push_frame(data, hevc) {
            self.on_capture(pts, text, pending);
        }
    }

    pub(super) fn flush(&mut self, pending: &mut VecDeque<DemuxedSample>) {
        if let Some((pts, text)) = self.pending_cue.take() {
            self.last_emitted = Some(text.clone());
            self.emit(pts, text, None, pending);
        }
    }

    fn on_capture(&mut self, pts: Duration, text: String, pending: &mut VecDeque<DemuxedSample>) {
        if self
            .pending_cue
            .as_ref()
            .is_some_and(|(_, pending_text)| *pending_text == text)
        {
            return;
        }
        if let Some((prev_pts, prev_text)) = self.pending_cue.take() {
            let duration = pts.saturating_sub(prev_pts);
            self.last_emitted = Some(prev_text.clone());
            self.emit(prev_pts, prev_text, Some(duration), pending);
        }
        if self.last_emitted.as_deref() == Some(text.as_str()) {
            return;
        }
        if text.is_empty() && self.last_emitted.is_none() {
            return;
        }
        self.pending_cue = Some((pts, text));
    }

    fn emit(
        &self,
        pts: Duration,
        text: String,
        duration: Option<Duration>,
        pending: &mut VecDeque<DemuxedSample>,
    ) {
        pending.push_back(DemuxedSample {
            unit: AccessUnit {
                nal_offsets: None,
                track_id: self.track_id,
                codec: Codec::TEXT,
                pts,
                dts: Some(pts),
                rtp_timestamp: rtp_timestamp(pts, 1_000),
                is_keyframe: true,
                data: Bytes::from(text.into_bytes()),
            },
            duration,
        });
    }
}

/// Per-PID teletext state: each PMT teletext track feeds its own
/// decoder; completed subtitle pages become timed cues on that
/// track (held until the next distinct cue, like CaptionState).
pub(crate) struct TeletextState {
    decoders: HashMap<u16, TeletextDecoder>,
    pending: HashMap<u16, (u8, Duration, String)>,
    last_emitted: HashMap<u16, String>,
}

impl TeletextState {
    pub(super) fn new() -> Self {
        Self {
            decoders: HashMap::new(),
            pending: HashMap::new(),
            last_emitted: HashMap::new(),
        }
    }

    pub(super) fn reset(&mut self) {
        self.decoders.clear();
        self.pending.clear();
        self.last_emitted.clear();
    }

    pub(super) fn push_pes(
        &mut self,
        pid: u16,
        track_id: u8,
        pts: Duration,
        data: &[u8],
        pending: &mut VecDeque<DemuxedSample>,
    ) {
        let captures = self.decoders.entry(pid).or_default().push_pes(data);
        for text in captures {
            self.on_capture(pid, track_id, pts, text, pending);
        }
    }

    pub(super) fn flush(&mut self, pending: &mut VecDeque<DemuxedSample>) {
        let items: Vec<(u16, (u8, Duration, String))> = self.pending.drain().collect();
        for (pid, (track_id, pts, text)) in items {
            self.last_emitted.insert(pid, text.clone());
            emit_teletext_sample(track_id, pts, text, None, pending);
        }
    }

    fn on_capture(
        &mut self,
        pid: u16,
        track_id: u8,
        pts: Duration,
        text: String,
        pending: &mut VecDeque<DemuxedSample>,
    ) {
        if self
            .pending
            .get(&pid)
            .is_some_and(|(_, _, pending_text)| *pending_text == text)
        {
            return;
        }
        if let Some((prev_track, prev_pts, prev_text)) = self.pending.remove(&pid) {
            let duration = pts.saturating_sub(prev_pts);
            self.last_emitted.insert(pid, prev_text.clone());
            emit_teletext_sample(prev_track, prev_pts, prev_text, Some(duration), pending);
        }
        if self.last_emitted.get(&pid) == Some(&text) {
            return;
        }
        self.pending.insert(pid, (track_id, pts, text));
    }
}

fn emit_teletext_sample(
    track_id: u8,
    pts: Duration,
    text: String,
    duration: Option<Duration>,
    pending: &mut VecDeque<DemuxedSample>,
) {
    pending.push_back(DemuxedSample {
        unit: AccessUnit {
            nal_offsets: None,
            track_id,
            codec: Codec::TEXT,
            pts,
            dts: Some(pts),
            rtp_timestamp: rtp_timestamp(pts, 1_000),
            is_keyframe: true,
            data: Bytes::from(text.into_bytes()),
        },
        duration,
    });
}
