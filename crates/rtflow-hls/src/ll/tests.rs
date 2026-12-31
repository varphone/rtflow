use super::*;

#[test]
fn blocking_reload_query_is_not_propagated_to_media_uris() {
    assert_eq!(query_suffix("_HLS_msn=21&_HLS_part=9"), "");
    assert_eq!(query_suffix("token=abc&_HLS_msn=21"), "?token=abc");
    assert_eq!(query_suffix("_HLS_skip=YES&key=x"), "?key=x");
    assert_eq!(query_suffix("token=abc"), "?token=abc");
}

fn bx(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let size = u32::try_from(body.len().saturating_add(8)).unwrap_or(u32::MAX);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out
}

fn test_segment() -> (Vec<u8>, usize, u32) {
    let mfhd = bx(b"mfhd", &[0, 0, 0, 0, 0, 0, 0, 1]);
    let mut trun_body: Vec<u8> = Vec::new();
    trun_body.extend_from_slice(&0x0000_0201u32.to_be_bytes());
    trun_body.extend_from_slice(&1u32.to_be_bytes());
    trun_body.extend_from_slice(&0u32.to_be_bytes());
    trun_body.extend_from_slice(&4u32.to_be_bytes());
    let trun = bx(b"trun", &trun_body);
    let tfhd = bx(b"tfhd", &[0, 2, 0, 0, 0, 0, 0, 1]);
    let traf_body: Vec<u8> = [tfhd.clone(), trun].concat();
    let traf = bx(b"traf", &traf_body);
    let moof_body: Vec<u8> = [mfhd.clone(), traf].concat();
    let moof_len = u32::try_from(moof_body.len().saturating_add(8)).unwrap_or(u32::MAX);
    let moof = bx(b"moof", &moof_body);
    let styp = bx(b"styp", &[0, 0, 0, 0, 0, 0, 0, 0]);
    let off_pos = 16usize
        .saturating_add(8)
        .saturating_add(mfhd.len())
        .saturating_add(8)
        .saturating_add(tfhd.len())
        .saturating_add(8)
        .saturating_add(8);
    let mut seg: Vec<u8> = [styp, moof].concat();
    if let Some(dst) = seg.get_mut(off_pos..off_pos.saturating_add(4)) {
        dst.copy_from_slice(&moof_len.to_be_bytes());
    }
    seg.extend_from_slice(&bx(b"mdat", &[1, 2, 3, 4]));
    (seg, off_pos, moof_len)
}

fn read_u32(bytes: &[u8], pos: usize) -> u32 {
    bytes
        .get(pos..pos.saturating_add(4))
        .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
        .map_or(0, u32::from_be_bytes)
}

#[test]
fn inject_emsg_shifts_moof_size_and_trun_offset() {
    let (segment, off_pos, moof_len) = test_segment();
    let event = rtflow_media::scte35::SpliceInsert {
        event_id: 42,
        ..Default::default()
    };
    let events = vec![(Duration::from_secs(1), event)];
    let out = inject_emsg(&segment, &events, Duration::ZERO);
    assert!(out.windows(4).any(|window| window == b"emsg"));
    let delta = u32::try_from(out.len().saturating_sub(segment.len())).unwrap_or(u32::MAX);
    assert_eq!(read_u32(&out, 16), moof_len.saturating_add(delta));
    let shifted = off_pos.saturating_add(usize::try_from(delta).unwrap_or(usize::MAX));
    assert_eq!(read_u32(&out, shifted), moof_len.saturating_add(delta));
    assert_eq!(
        out.get(out.len().saturating_sub(4)..),
        Some([1, 2, 3, 4].as_slice())
    );
    assert_eq!(inject_emsg(&segment, &[], Duration::ZERO), segment);
}

#[test]
fn take_cues_bounds_ends_by_next_cue() {
    let mut pending: VecDeque<(Duration, String)> = VecDeque::new();
    pending.push_back((Duration::ZERO, "A".to_string()));
    pending.push_back((Duration::from_secs(1), "B".to_string()));
    pending.push_back((Duration::from_secs(2), String::new()));
    let cues = take_cues_for_window(&mut pending, Duration::from_secs(3));
    assert_eq!(cues.len(), 2);
    assert_eq!(
        cues.first().map(|cue| (cue.start, cue.end)),
        Some((Duration::ZERO, Duration::from_secs(1)))
    );
    assert_eq!(
        cues.get(1).map(|cue| (cue.start, cue.end)),
        Some((Duration::from_secs(1), Duration::from_secs(2)))
    );
}
