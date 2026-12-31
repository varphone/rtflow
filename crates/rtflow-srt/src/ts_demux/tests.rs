use super::*;

#[test]
fn timestamp_parsing() {
    // PTS = 90000 (1 second at 90kHz)
    // Encoding: 0010 PTS[32..30] 1 PTS[29..15] 1 PTS[14..0] 1
    // 90000 = 0x15F90
    // PTS[32..30] = 0, PTS[29..15] = 2, PTS[14..0] = 0x5F90 = 24464
    // Byte 0: 0010 000 1 = 0x21
    // Byte 1-2: 0000 0000 0000 010 1 = 0x00 0x05 (PTS[29..15]=2, shifted)
    // Byte 3-4: 0111 1111 0010 000 1 = 0xBF 0x21 (PTS[14..0]=24464)
    // Actually let's compute properly:
    // PTS = 90000
    // byte0 = 0x20 | ((PTS >> 29) & 0x0E) | 0x01 = 0x21
    // byte1 = (PTS >> 22) & 0xFF = 0x00
    // byte2 = ((PTS >> 14) & 0xFE) | 0x01 = 0x05
    // byte3 = (PTS >> 7) & 0xFF = 0xBF
    // byte4 = ((PTS << 1) & 0xFE) | 0x01 = 0x21
    let data = [0x21, 0x00, 0x05, 0xBF, 0x21];
    let ts = parse_timestamp(&data);
    assert_eq!(ts, 90000);
}

#[test]
fn aac_pes_is_split_into_raw_frames() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/h264-aac.ts");
    let data = std::fs::read(path).expect("fixture");
    let mut demuxer = TsStreamDemuxer::new();
    for chunk in data.chunks(188) {
        demuxer.push(chunk);
    }
    let units = demuxer.take_units();
    let audio: Vec<_> = units
        .iter()
        .filter(|unit| unit.codec == Codec::AAC)
        .collect();
    assert!(
        audio.len() >= 8,
        "expected split AAC frames, got {}",
        audio.len()
    );
    for unit in &audio {
        assert_ne!(unit.data[0], 0xFF, "ADTS header must be stripped");
    }
    for pair in audio.windows(2) {
        assert!(pair[1].pts > pair[0].pts, "AAC timestamps must advance");
        assert_eq!(
            pair[1].rtp_timestamp.wrapping_sub(pair[0].rtp_timestamp),
            1024,
            "AAC RTP timestamps must advance by one 1024-sample frame"
        );
    }
    let description = demuxer.description().expect("description");
    let track = description
        .tracks
        .iter()
        .find(|track| track.codec == Codec::AAC)
        .expect("audio track");
    assert_eq!(track.clock_rate, 48_000);
}

#[test]
fn timestamps_before_origin_are_clamped() {
    assert_eq!(relative_ticks(126_000, 127_920), 0);
    assert_eq!(relative_ticks(127_920, 127_920), 0);
    assert_eq!(relative_ticks(129_840, 127_920), 1_920);
}

#[test]
fn demuxes_external_gst_ts_sample_when_env_set() {
    let Ok(path) = std::env::var("GST_TS_SAMPLE") else {
        return;
    };
    let data = std::fs::read(&path).expect("sample file");
    let mut demuxer = TsStreamDemuxer::new();
    for chunk in data.chunks(188 * 7) {
        demuxer.push(chunk);
    }
    let units = demuxer.take_units();
    let mut counts: std::collections::HashMap<u8, usize> = std::collections::HashMap::new();
    for unit in &units {
        *counts.entry(unit.track_id).or_default() += 1;
    }
    eprintln!("units total={} per_track={:?}", units.len(), counts);
    for unit in units.iter().take(6) {
        eprintln!(
            "unit track={} codec={:?} pts={:?} dts={:?} rtp={} key={} len={}",
            unit.track_id,
            unit.codec,
            unit.pts,
            unit.dts,
            unit.rtp_timestamp,
            unit.is_keyframe,
            unit.data.len()
        );
    }
    eprintln!("description={:?}", demuxer.description());
    assert!(
        units.iter().any(|u| u.codec == Codec::H264),
        "no H264 units"
    );
    assert!(units.iter().any(|u| u.codec == Codec::AAC), "no AAC units");
}
#[test]
fn demuxer_creation() {
    let mut demuxer = TsStreamDemuxer::new();
    assert!(demuxer.description().is_none());
    assert!(demuxer.take_units().is_empty());
}
#[test]
fn section_pointer_out_of_bounds_is_ignored() {
    let mut demuxer = TsStreamDemuxer::new();
    // pointer=183 but only a few bytes follow: must not panic.
    demuxer.parse_pat(&[183, 0x00, 0xB0], true);
    demuxer.parse_pmt(&[183, 0x02, 0xB0], true);
    demuxer.parse_pat(&[], true);
    demuxer.parse_pmt(&[], true);
    // section_length smaller than the CRC size must not underflow.
    let mut pat = vec![0u8; 12];
    pat[1] = 0xB0;
    pat[2] = 0x02;
    demuxer.parse_pat(&pat, false);
    let mut pmt = vec![0u8; 12];
    pmt[1] = 0xB0;
    pmt[2] = 0x02;
    demuxer.parse_pmt(&pmt, false);
}

#[test]
fn truncations_and_mutations_never_panic() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/h264-aac.ts");
    let data = std::fs::read(path).expect("fixture");
    let sample = &data[..188 * 4];
    for len in 0..=sample.len() {
        let mut demuxer = TsStreamDemuxer::new();
        demuxer.push(&sample[..len]);
        let _ = demuxer.take_units();
        let _ = demuxer.description();
    }
    for pos in 0..sample.len() {
        for xor in [0xFFu8, 0x80, 0x01] {
            let mut mutated = sample.to_vec();
            mutated[pos] ^= xor;
            let mut demuxer = TsStreamDemuxer::new();
            demuxer.push(&mutated);
            let _ = demuxer.take_units();
            let _ = demuxer.description();
        }
    }
}
