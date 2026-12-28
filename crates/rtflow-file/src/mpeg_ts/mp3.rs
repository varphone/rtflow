use super::psi::ProgramTrack;
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Mp3Probe {
    pub(super) sample_rate: u32,
    pub(super) channels: u8,
}

struct Mp3Header {
    frame_length: usize,
    sample_rate: u32,
    channels: u8,
    samples_per_frame: u32,
}

fn parse_mp3_header(data: &[u8]) -> Option<Mp3Header> {
    let b0 = *data.first()?;
    let b1 = *data.get(1)?;
    let b2 = *data.get(2)?;
    let b3 = *data.get(3)?;
    if b0 != 0xff || b1 & 0xe0 != 0xe0 {
        return None;
    }
    let version = (b1 >> 3) & 0x03;
    if version == 1 {
        return None;
    }
    let layer_bits = (b1 >> 1) & 0x03;
    if layer_bits == 0 {
        return None;
    }
    let bitrate_index = ((b2 >> 4) & 0x0f) as usize;
    if bitrate_index == 0 || bitrate_index == 15 {
        return None;
    }
    let sr_index = ((b2 >> 2) & 0x03) as usize;
    if sr_index == 3 {
        return None;
    }
    let padding = u64::from((b2 >> 1) & 1);
    let sample_rates: &[u32] = match version {
        3 => &[44_100, 48_000, 32_000],
        2 => &[22_050, 24_000, 16_000],
        _ => &[11_025, 12_000, 8_000],
    };
    let sample_rate = *sample_rates.get(sr_index)?;
    let bitrate_table: &[u64] = match (version, layer_bits) {
        (3, 3) => &[
            32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        (3, 2) => &[
            32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        (3, _) => &[
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        (_, 3) => &[
            32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        _ => &[8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    };
    let bitrate = bitrate_table
        .get(bitrate_index.saturating_sub(1))?
        .saturating_mul(1000);
    let sr = u64::from(sample_rate);
    let frame_length = match layer_bits {
        3 => (bitrate
            .saturating_mul(12)
            .checked_div(sr)
            .unwrap_or(0)
            .saturating_add(padding))
        .saturating_mul(4),
        2 => bitrate
            .saturating_mul(144)
            .checked_div(sr)
            .unwrap_or(0)
            .saturating_add(padding),
        _ if version == 3 => bitrate
            .saturating_mul(144)
            .checked_div(sr)
            .unwrap_or(0)
            .saturating_add(padding),
        _ => bitrate
            .saturating_mul(72)
            .checked_div(sr)
            .unwrap_or(0)
            .saturating_add(padding),
    };
    let samples_per_frame = match layer_bits {
        3 => 384,
        2 => 1152,
        _ if version == 3 => 1152,
        _ => 576,
    };
    Some(Mp3Header {
        frame_length: usize::try_from(frame_length).ok()?,
        sample_rate,
        channels: if (b3 >> 6) == 3 { 1 } else { 2 },
        samples_per_frame,
    })
}

pub(super) fn probe_mp3(
    reader: &mut TsReader,
    tracks: &[ProgramTrack],
) -> Result<HashMap<u16, Mp3Probe>> {
    let mp3_pids = tracks
        .iter()
        .filter(|track| track.codec == Codec::MP3)
        .map(|track| track.pid)
        .collect::<Vec<_>>();
    let mut found = HashMap::new();
    if mp3_pids.is_empty() {
        return Ok(found);
    }
    reader.rewind()?;
    for _ in 0..32_768 {
        let Some(packet) = reader.next_packet()? else {
            break;
        };
        if !mp3_pids.contains(&packet.pid) {
            continue;
        }
        for position in 0..packet.payload.len().saturating_sub(4) {
            if packet.payload.get(position) == Some(&0xff)
                && packet
                    .payload
                    .get(position.saturating_add(1))
                    .is_some_and(|byte| byte & 0xe0 == 0xe0)
                && let Some(header) =
                    parse_mp3_header(packet.payload.get(position..).unwrap_or(&[]))
            {
                found.entry(packet.pid).or_insert(Mp3Probe {
                    sample_rate: header.sample_rate,
                    channels: header.channels,
                });
                break;
            }
        }
        if found.len() == mp3_pids.len() {
            break;
        }
    }
    Ok(found)
}

pub(super) fn split_mp3_frames(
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
        return Err(Error::Limit("MP3 access unit size"));
    }
    track.aac_buffer.extend_from_slice(payload);
    loop {
        if track.aac_buffer.len() < 4 {
            return Ok(());
        }
        let sync_at_start = track.aac_buffer.first() == Some(&0xff)
            && track
                .aac_buffer
                .get(1)
                .is_some_and(|byte| byte & 0xe0 == 0xe0);
        if !sync_at_start {
            let Some(sync) = track.aac_buffer.windows(2).position(|value| {
                value.first() == Some(&0xff) && value.get(1).is_some_and(|byte| byte & 0xe0 == 0xe0)
            }) else {
                let keep = usize::from(track.aac_buffer.last() == Some(&0xff));
                let tail = track
                    .aac_buffer
                    .split_off(track.aac_buffer.len().saturating_sub(keep));
                track.aac_buffer = tail;
                return Ok(());
            };
            track.aac_buffer.drain(..sync);
            continue;
        }
        let Some(header) = parse_mp3_header(&track.aac_buffer) else {
            track.aac_buffer.drain(..1);
            continue;
        };
        if header.sample_rate != track.clock_rate || Some(header.channels) != track.channels {
            return Err(Error::Media(
                "MPEG-TS MP3 changes frame configuration".into(),
            ));
        }
        if header.frame_length > max_sample_size.saturating_add(4) {
            return Err(Error::Limit("MP3 access unit size"));
        }
        if track.aac_buffer.len() < header.frame_length {
            return Ok(());
        }
        let audio_ticks = track
            .aac_next_tick
            .ok_or_else(|| Error::Media("MP3 timestamp state is unavailable".into()))?;
        let pts = duration_from_ticks(audio_ticks, u64::from(track.clock_rate));
        output.push_back(DemuxedSample {
            unit: AccessUnit {
                nal_offsets: None,
                track_id: track.track_id,
                codec: Codec::MP3,
                pts,
                dts: Some(pts),
                rtp_timestamp: audio_ticks as u32,
                is_keyframe: true,
                data: Bytes::copy_from_slice(
                    track.aac_buffer.get(..header.frame_length).unwrap_or(&[]),
                ),
            },
            duration: Some(duration_from_ticks(
                u64::from(header.samples_per_frame),
                u64::from(track.clock_rate),
            )),
        });
        track.aac_next_tick = Some(audio_ticks.saturating_add(u64::from(header.samples_per_frame)));
        track.aac_buffer.drain(..header.frame_length);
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
        let mut data = vec![0u8; 417];
        data[0] = 0xff;
        data[1] = 0xfb;
        data[2] = 0x90;
        data[3] = 0x00;
        data
    }

    #[test]
    fn header_parses_mpeg1_layer3() {
        let header = parse_mp3_header(&frame()).expect("valid header");
        assert_eq!(header.frame_length, 417);
        assert_eq!(header.sample_rate, 44_100);
        assert_eq!(header.channels, 2);
        assert_eq!(header.samples_per_frame, 1152);
    }

    #[test]
    fn splitter_emits_frames_and_keeps_partial_tail() {
        let mut track = TrackState {
            pid: 0x101,
            track_id: 0,
            codec: Codec::MP3,
            clock_rate: 44_100,
            channels: Some(2),
            last_pts: None,
            last_dts: None,
            aac_buffer: Vec::new(),
            aac_next_tick: None,
        };
        let mut payload = frame();
        payload.extend_from_slice(&frame());
        payload.extend_from_slice(&frame()[..10]);
        let mut out = VecDeque::new();
        split_mp3_frames(&payload, 0, &mut track, 8 * 1024 * 1024, &mut out).unwrap();
        assert_eq!(out.len(), 2);
        let first = out.front().expect("first frame");
        assert_eq!(first.unit.data.len(), 417);
        assert_eq!(first.unit.pts, Duration::ZERO);
        let second = out.back().expect("second frame");
        assert!(second.unit.pts > first.unit.pts);
        assert_eq!(track.aac_buffer.len(), 10);
    }
}
