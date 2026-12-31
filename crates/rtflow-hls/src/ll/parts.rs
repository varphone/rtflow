use super::*;

/// 从轨道描述算出切片器规格与布局；缺 codec/fmtp 时返回 `None`。
pub(super) fn layout_of(description: &MediaDescription) -> Option<(Vec<TrackSpec>, Layout)> {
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
                    (u64::from(track.clock_rate)
                        .checked_mul(u64::from(d))
                        .and_then(|v| v.checked_div(u64::from(n).max(1)))
                        .unwrap_or(0)) as u32
                })
                .unwrap_or(3_000),
            MediaKind::Audio => 1024,
            _ => 3_000,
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
pub(super) fn push_segment(state: &mut State, seq: u32, bytes: Bytes, duration: f64, window: u32) {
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
        state.discontinuity_sequence = state.discontinuity_sequence.saturating_add(1);
    }
    state.segments.retain(|seq, _| *seq >= keep_from);
    state.subtitles.retain(|seq, _| *seq >= keep_from);
    state.segment_starts.retain(|seq, _| *seq >= keep_from);
}

/// Drain pending cues belonging to the window ending at `seg_end`
/// (mirrors the classic segmenter: a cue ends when the next cue
/// starts, else at the window end; empty erase cues only bound time).
pub(super) fn take_cues_for_window(
    pending: &mut VecDeque<(Duration, String)>,
    seg_end: Duration,
) -> Vec<SubtitleCue> {
    let mut drained: Vec<(Duration, String)> = Vec::new();
    while pending.front().is_some_and(|(pts, _)| *pts < seg_end) {
        let Some(pair) = pending.pop_front() else {
            break;
        };
        drained.push(pair);
    }
    let starts: Vec<Duration> = drained.iter().map(|(pts, _)| *pts).collect();
    let mut out: Vec<SubtitleCue> = Vec::new();
    for (index, (pts, text)) in drained.into_iter().enumerate() {
        if text.is_empty() {
            continue;
        }
        let end = starts
            .get(index.saturating_add(1))
            .copied()
            .or_else(|| pending.front().map(|(next_pts, _)| *next_pts))
            .unwrap_or(seg_end);
        if end > pts {
            out.push(SubtitleCue {
                start: pts,
                end,
                text,
            });
        }
    }
    out
}

/// Drain pending SCTE-35 events with PTS before `window_end`.
pub(super) fn take_events_for_window(
    pending: &mut VecDeque<(Duration, rtflow_media::scte35::SpliceInsert)>,
    window_end: Duration,
) -> Vec<(Duration, rtflow_media::scte35::SpliceInsert)> {
    let mut out: Vec<(Duration, rtflow_media::scte35::SpliceInsert)> = Vec::new();
    while pending.front().is_some_and(|(pts, _)| *pts < window_end) {
        let Some(pair) = pending.pop_front() else {
            break;
        };
        out.push(pair);
    }
    out
}

pub(super) fn next_box(bytes: &[u8], pos: usize, end: usize) -> Option<(usize, [u8; 4], usize)> {
    let header = bytes.get(pos..pos.saturating_add(8))?;
    let size_bytes: [u8; 4] = header.get(0..4)?.try_into().ok()?;
    let typ: [u8; 4] = header.get(4..8)?.try_into().ok()?;
    let size = usize::try_from(u32::from_be_bytes(size_bytes)).ok()?;
    if size == 1 {
        return None;
    }
    let total = if size == 0 {
        end.saturating_sub(pos)
    } else {
        size
    };
    if total < 8 || pos.saturating_add(total) > end {
        return None;
    }
    Some((total, typ, pos.saturating_add(total)))
}

pub(super) fn find_box(
    bytes: &[u8],
    start: usize,
    end: usize,
    want: [u8; 4],
) -> Option<(usize, usize)> {
    let mut pos = start;
    while let Some((size, typ, next)) = next_box(bytes, pos, end) {
        if typ == want {
            return Some((pos, size));
        }
        pos = next;
    }
    None
}

pub(super) fn emsg_box(event: &rtflow_media::scte35::SpliceInsert, delta: Duration) -> Vec<u8> {
    fn ticks90(value: Duration) -> u32 {
        u32::try_from(value.as_millis().saturating_mul(90)).unwrap_or(u32::MAX)
    }
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"emsg");
    out.extend_from_slice(&0x0100_0000u32.to_be_bytes());
    out.extend_from_slice(b"urn:scte:scte35:2013:xml\0");
    out.extend_from_slice(rtflow_media::scte35::splice_insert_xml(event).as_bytes());
    out.push(0);
    out.extend_from_slice(&90_000u32.to_be_bytes());
    out.extend_from_slice(&ticks90(delta).to_be_bytes());
    let event_duration = event.duration.map_or(0, ticks90);
    out.extend_from_slice(&event_duration.to_be_bytes());
    out.extend_from_slice(&event.event_id.to_be_bytes());
    let size = u32::try_from(out.len()).unwrap_or(u32::MAX);
    if let Some(dst) = out.get_mut(0..4) {
        dst.copy_from_slice(&size.to_be_bytes());
    }
    out
}

pub(super) fn patch_trun_offsets(bytes: &mut [u8], start: usize, end: usize, delta: u32) {
    let mut pos = start;
    while let Some((_, typ, next)) = next_box(bytes, pos, end) {
        if &typ == b"trun" {
            let body = pos.saturating_add(8);
            let version = bytes.get(body).copied().unwrap_or(0);
            let flags = bytes
                .get(body..body.saturating_add(4))
                .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
                .map_or(0, |raw| u32::from_be_bytes(raw) & 0x00ff_ffff);
            if flags & 0x0000_0001 != 0 {
                let off_pos = body.saturating_add(8);
                let current = bytes
                    .get(off_pos..off_pos.saturating_add(4))
                    .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
                    .map_or(0, u32::from_be_bytes);
                let updated = if version == 1 {
                    (current as i32).wrapping_add(delta as i32) as u32
                } else {
                    current.wrapping_add(delta)
                };
                if let Some(dst) = bytes.get_mut(off_pos..off_pos.saturating_add(4))
                    && dst.len() == 4
                {
                    dst.copy_from_slice(&updated.to_be_bytes());
                }
            }
        }
        pos = next;
    }
}

/// Insert emsg boxes for `events` into a finished CMAF segment or
/// part produced by the transmux segmenter: boxes go right after
/// `mfhd`; the moof size grows and every trun `data_offset` (moof-
/// relative under default-base-is-moof) shifts by the inserted
/// length so sample locations stay valid. Unparseable input is
/// returned unchanged.
pub(super) fn inject_emsg(
    segment: &[u8],
    events: &[(Duration, rtflow_media::scte35::SpliceInsert)],
    seg_start: Duration,
) -> Vec<u8> {
    if events.is_empty() {
        return segment.to_vec();
    }
    let Some((moof_start, moof_size)) = find_box(segment, 0, segment.len(), *b"moof") else {
        return segment.to_vec();
    };
    let moof_end = moof_start.saturating_add(moof_size);
    if moof_end > segment.len() {
        return segment.to_vec();
    }
    let mut insert_at = moof_start.saturating_add(8);
    let mut pos = insert_at;
    while let Some((_, typ, next)) = next_box(segment, pos, moof_end) {
        if &typ == b"mfhd" {
            insert_at = next;
            break;
        }
        pos = next;
    }
    let mut emsg_bytes: Vec<u8> = Vec::new();
    for (pts, event) in events {
        emsg_bytes.extend_from_slice(&emsg_box(event, pts.saturating_sub(seg_start)));
    }
    let delta = u32::try_from(emsg_bytes.len()).unwrap_or(u32::MAX);
    let mut out: Vec<u8> = Vec::with_capacity(segment.len().saturating_add(emsg_bytes.len()));
    out.extend_from_slice(segment.get(..insert_at).unwrap_or(&[]));
    out.extend_from_slice(&emsg_bytes);
    out.extend_from_slice(segment.get(insert_at..).unwrap_or(&[]));
    let new_moof_size = (moof_size as u32).wrapping_add(delta);
    if let Some(dst) = out.get_mut(moof_start..moof_start.saturating_add(4))
        && dst.len() == 4
    {
        dst.copy_from_slice(&new_moof_size.to_be_bytes());
    }
    let new_moof_end = moof_end.saturating_add(emsg_bytes.len());
    let mut pos = moof_start.saturating_add(8);
    while let Some((_, typ, next)) = next_box(&out, pos, new_moof_end) {
        if &typ == b"traf" {
            patch_trun_offsets(&mut out, pos.saturating_add(8), next, delta);
        }
        pos = next;
    }
    out
}
