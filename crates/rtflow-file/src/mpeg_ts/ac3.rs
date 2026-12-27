use super::psi::ProgramTrack;
use super::*;
use rtflow_media::bitstream::{ac3_dac3_from_frame, ac3_frame_info, eac3_dec3_from_frame};

#[derive(Clone)]
pub(super) struct Ac3Probe {
    pub(super) sample_rate: u32,
    pub(super) channels: u8,
    pub(super) extradata: bytes::Bytes,
}

fn is_sync(data: &[u8]) -> bool {
    data.first() == Some(&0x0b) && data.get(1) == Some(&0x77)
}

/// Find the next AC-3 syncword at or after `from`; returns its index.
fn find_sync(data: &[u8], from: usize) -> Option<usize> {
    let mut index = from;
    while index.saturating_add(1) < data.len() {
        if data.get(index) == Some(&0x0b) && data.get(index.saturating_add(1)) == Some(&0x77) {
            return Some(index);
        }
        index = index.saturating_add(1);
    }
    None
}

pub(super) fn probe_ac3(
    reader: &mut TsReader,
    tracks: &[ProgramTrack],
) -> Result<HashMap<u16, Ac3Probe>> {
    let ac3_pids = tracks
        .iter()
        .filter(|track| matches!(track.codec, Codec::Ac3 | Codec::Eac3))
        .map(|track| track.pid)
        .collect::<Vec<_>>();
    let mut found = HashMap::new();
    if ac3_pids.is_empty() {
        return Ok(found);
    }
    reader.rewind()?;
    for _ in 0..32_768 {
        let Some(packet) = reader.next_packet()? else {
            break;
        };
        if !ac3_pids.contains(&packet.pid) {
            continue;
        }
        let Some(position) = find_sync(&packet.payload, 0) else {
            continue;
        };
        let frame = packet.payload.get(position..).unwrap_or(&[]);
        let is_eac3 = tracks
            .iter()
            .find(|track| track.pid == packet.pid)
            .is_some_and(|track| track.codec == Codec::Eac3);
        let (sample_rate, channels, extradata) = match ac3_frame_info(frame, is_eac3) {
            Some(info) => {
                let extradata = if info.eac3 {
                    eac3_dec3_from_frame(frame)
                } else {
                    ac3_dac3_from_frame(frame)
                };
                (info.sample_rate, info.channels, extradata)
            }
            None => (48_000, 2, None),
        };
        found.entry(packet.pid).or_insert(Ac3Probe {
            sample_rate,
            channels,
            extradata: extradata.map(bytes::Bytes::from).unwrap_or_default(),
        });
        if found.len() == ac3_pids.len() {
            break;
        }
    }
    Ok(found)
}

pub(super) fn split_ac3_frames(
    payload: &[u8],
    pts_90k: u64,
    track: &mut TrackState,
    max_sample_size: usize,
    output: &mut VecDeque<DemuxedSample>,
) -> Result<()> {
    if track.aac_buffer.is_empty() {
        track.aac_next_tick = Some(
            (u128::from(pts_90k)
                .checked_mul(u128::from(track.clock_rate))
                .and_then(|v| v.checked_div(90_000))
                .unwrap_or(0)) as u64,
        );
    }
    if track.aac_buffer.len().saturating_add(payload.len()) > max_sample_size.saturating_add(16) {
        return Err(Error::Limit("AC-3 access unit size"));
    }
    track.aac_buffer.extend_from_slice(payload);
    loop {
        if track.aac_buffer.len() < 6 {
            return Ok(());
        }
        if !is_sync(&track.aac_buffer) {
            let Some(sync) = find_sync(&track.aac_buffer, 1) else {
                let keep = usize::from(track.aac_buffer.last() == Some(&0x0b));
                let tail = track
                    .aac_buffer
                    .split_off(track.aac_buffer.len().saturating_sub(keep));
                track.aac_buffer = tail;
                return Ok(());
            };
            track.aac_buffer.drain(..sync);
            continue;
        }
        let (frame_length, samples_per_frame) =
            match ac3_frame_info(&track.aac_buffer, matches!(track.codec, Codec::Eac3)) {
                Some(info) if info.frame_length >= 6 => {
                    if !info.eac3
                        && (info.sample_rate != track.clock_rate
                            || Some(info.channels) != track.channels)
                    {
                        return Err(Error::Media(
                            "MPEG-TS AC-3 changes frame configuration".into(),
                        ));
                    }
                    (info.frame_length, info.samples_per_frame)
                }
                _ => match find_sync(&track.aac_buffer, 4) {
                    // Dependent/converted E-AC-3 frames our header parser
                    // does not cover: the next syncword delimits this frame.
                    Some(next) => (next, 1536),
                    None => {
                        if track.aac_buffer.len() > max_sample_size.saturating_add(16) {
                            return Err(Error::Limit("AC-3 access unit size"));
                        }
                        return Ok(());
                    }
                },
            };
        if track.aac_buffer.len() < frame_length {
            return Ok(());
        }
        let audio_ticks = track
            .aac_next_tick
            .ok_or_else(|| Error::Media("AC-3 timestamp state is unavailable".into()))?;
        let pts = duration_from_ticks(audio_ticks, u64::from(track.clock_rate));
        output.push_back(DemuxedSample {
            unit: AccessUnit {
                nal_offsets: None,
                track_id: track.track_id,
                codec: track.codec,
                pts,
                dts: Some(pts),
                rtp_timestamp: audio_ticks as u32,
                is_keyframe: true,
                data: Bytes::copy_from_slice(track.aac_buffer.get(..frame_length).unwrap_or(&[])),
            },
            duration: Some(duration_from_ticks(
                u64::from(samples_per_frame),
                u64::from(track.clock_rate),
            )),
        });
        track.aac_next_tick = Some(audio_ticks.saturating_add(u64::from(samples_per_frame)));
        track.aac_buffer.drain(..frame_length);
        if track.aac_buffer.is_empty() {
            track.aac_next_tick = None;
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Vec<u8> {
        // AC-3 syncframe head (96 kbps, 48 kHz, acmod=1) padded to 384 bytes.
        let mut data = vec![0u8; 384];
        data[0] = 0x0b;
        data[1] = 0x77;
        data[2] = 0x48;
        data[3] = 0x0d;
        data[4] = 0x0c;
        data[5] = 0x40;
        data[6] = 0x2f;
        data[7] = 0x84;
        data
    }

    #[test]
    fn splitter_emits_ac3_frames_and_keeps_partial_tail() {
        let mut track = TrackState {
            pid: 0x102,
            track_id: 0,
            codec: Codec::Ac3,
            clock_rate: 48_000,
            channels: Some(1),
            last_pts: None,
            last_dts: None,
            aac_buffer: Vec::new(),
            aac_next_tick: None,
        };
        let mut payload = frame();
        payload.extend_from_slice(&frame());
        payload.extend_from_slice(&frame()[..20]);
        let mut out = VecDeque::new();
        split_ac3_frames(&payload, 0, &mut track, 8 * 1024 * 1024, &mut out).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out.front().expect("first").unit.data.len(), 384);
        assert_eq!(track.aac_buffer.len(), 20);
    }
}
