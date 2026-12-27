use rtflow::{
    Codec, Demuxer, MountConfig, Mp4Muxer, Muxer, RecordOutcome, RecordingCatalog, RecordingConfig,
    RecordingDemuxer, RecordingFormat, RecordingVodSource, RtspServer, SegmentRecorder,
    ServerConfig,
    client::UpstreamTransport,
    client::{ClientOptions, RtspClient},
    rtsp::range::{NptPosition, NptRange},
};
use std::{path::PathBuf, sync::Arc, time::Duration};

/// The RTSP sender rebases RTP timestamps to 0 at each PLAY, so identify the
/// recorded frames by an index embedded in their payload instead of by
/// absolute RTP timestamp.
fn marked_unit(sequence: u32) -> rtflow::media::AccessUnit {
    let mut unit = rtflow_testkit::unit(0, Codec::H264, sequence);
    let mut data = unit.data.to_vec();
    data.extend_from_slice(&[
        0x80 | ((sequence >> 7) as u8 & 0x7f),
        0x80 | (sequence as u8 & 0x7f),
    ]);
    unit.data = data.into();
    unit
}

fn unit_sequence(unit: &rtflow::media::AccessUnit) -> u32 {
    let data = &unit.data;
    (u32::from(data[data.len() - 2] & 0x7f) << 7) | u32::from(data[data.len() - 1] & 0x7f)
}

fn temporary_directory() -> PathBuf {
    std::env::temp_dir().join(format!(
        "rtsp-recording-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[tokio::test]
async fn segmented_recording_recovers_seeks_and_streams_as_vod() {
    let directory = temporary_directory();
    let description = rtflow_testkit::description("archive", &[Codec::H264]);
    let config = {
        let mut cfg = RecordingConfig::default();
        cfg.format = RecordingFormat::Native;
        cfg.directory = directory.clone();
        cfg.segment_duration = Duration::from_millis(100);
        cfg.max_segment_bytes = 1024 * 1024;
        cfg.max_disk_bytes = 8 * 1024 * 1024;
        cfg.max_segments = 8;
        cfg.queue_capacity = 8;
        cfg.sync_on_finalize = false;
        cfg
    };
    let recorder = SegmentRecorder::start(config, description.clone())
        .await
        .unwrap();
    let sink = recorder.sink();
    for sequence in [0, 6, 12] {
        assert_eq!(
            sink.try_record(marked_unit(sequence)),
            RecordOutcome::Accepted
        );
    }
    let report = recorder.shutdown().await.unwrap();
    assert_eq!(report.accepted_units, 3);
    assert_eq!(report.finalized_segments, 3);

    std::fs::write(directory.join("interrupted.partial"), b"incomplete").unwrap();
    assert_eq!(RecordingCatalog::recover(&directory).unwrap(), 1);
    let catalog = RecordingCatalog::scan(&directory, 1024 * 1024).unwrap();
    assert_eq!(catalog.description, description);
    assert_eq!(catalog.segments.len(), 3);

    let mut seekable = RecordingDemuxer::open(&directory, 1024 * 1024).unwrap();
    seekable.seek(Duration::from_millis(100)).unwrap();
    let sought = seekable.next_sample().unwrap().unwrap();
    assert_eq!(sought.unit.pts, Duration::from_millis(120));

    let source = Arc::new(RecordingVodSource::open(&directory, 1024 * 1024).unwrap());
    let server = RtspServer::bind(ServerConfig::new("127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let mount = server
        .register_mount(Arc::from("/archive"), MountConfig::Vod { source })
        .await
        .unwrap();
    let url = url::Url::parse(&format!("rtsp://{}/archive", server.local_addr())).unwrap();
    let options = ClientOptions::builder()
        .transport(UpstreamTransport::TcpInterleaved)
        .play_range(NptRange {
            start: NptPosition::Time(Duration::from_millis(100)),
            end: None,
        })
        .build()
        .unwrap();
    let mut client = RtspClient::connect(url, options).await.unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(1), client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(frame.codec, Codec::H264);
    assert_eq!(unit_sequence(&frame), 6);
    client.pause().await.unwrap();
    client.play().await.unwrap();
    let resumed = tokio::time::timeout(Duration::from_secs(1), client.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(unit_sequence(&resumed), 12);

    let default_options = ClientOptions::builder()
        .transport(UpstreamTransport::TcpInterleaved)
        .build()
        .unwrap();
    let default_url = url::Url::parse(&format!("rtsp://{}/archive", server.local_addr())).unwrap();
    let mut independent = RtspClient::connect(default_url, default_options)
        .await
        .unwrap();
    let beginning = tokio::time::timeout(Duration::from_secs(1), independent.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(unit_sequence(&beginning), 0);
    drop((client, independent, mount));
    server.shutdown().await.unwrap();
    std::fs::remove_dir_all(directory).unwrap();
}

fn marked_mp4_unit(sequence: u32) -> rtflow::media::AccessUnit {
    let mut unit = marked_unit(sequence);
    // Prepend SPS/PPS so the MP4 writer can build avcC from the first
    // keyframe (real encoders send them in-band ahead of the IDR).
    let sps: &[u8] = &[0x67, 0x42, 0x00, 0x1e, 0xda, 0x02, 0x80, 0xf6, 0xe0];
    let pps: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
    let mut data = Vec::new();
    data.extend_from_slice(&[0, 0, 0, 1]);
    data.extend_from_slice(sps);
    data.extend_from_slice(&[0, 0, 0, 1]);
    data.extend_from_slice(pps);
    data.extend_from_slice(&unit.data);
    unit.data = data.into();
    unit.is_keyframe = true;
    unit
}

#[tokio::test]
async fn segmented_mp4_recording_scans_and_reads_as_vod() {
    let directory = temporary_directory();
    let description = rtflow_testkit::description("archive", &[Codec::H264]);
    let config = {
        let mut cfg = RecordingConfig::default();
        cfg.format = RecordingFormat::Mp4;
        cfg.directory = directory.clone();
        cfg.segment_duration = Duration::from_millis(100);
        cfg.max_segment_bytes = 1024 * 1024;
        cfg.max_disk_bytes = 8 * 1024 * 1024;
        cfg.max_segments = 8;
        cfg.queue_capacity = 8;
        cfg.sync_on_finalize = false;
        cfg
    };
    let recorder = SegmentRecorder::start(config, description.clone())
        .await
        .unwrap();
    let sink = recorder.sink();
    for sequence in [0, 6, 12] {
        assert_eq!(
            sink.try_record(marked_mp4_unit(sequence)),
            RecordOutcome::Accepted
        );
    }
    let report = recorder.shutdown().await.unwrap();
    assert_eq!(report.accepted_units, 3);
    assert_eq!(report.finalized_segments, 3);

    let mp4_count = std::fs::read_dir(&directory)
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "mp4"))
        .count();
    assert_eq!(mp4_count, 3, "expected three .mp4 segment files");

    let catalog = RecordingCatalog::scan(&directory, 1024 * 1024).unwrap();
    assert_eq!(catalog.segments.len(), 3);
    assert_eq!(catalog.description.tracks.len(), 1);
    assert_eq!(catalog.description.tracks[0].codec, Codec::H264);
    assert_eq!(catalog.description.tracks[0].clock_rate, 90_000);

    let mut demuxer = RecordingDemuxer::open(&directory, 1024 * 1024).unwrap();
    let mut sequences = Vec::new();
    while let Some(sample) = demuxer.next_sample().unwrap() {
        sequences.push(unit_sequence(&sample.unit));
    }
    assert_eq!(sequences, vec![0, 6, 12]);

    let mut seekable = RecordingDemuxer::open(&directory, 1024 * 1024).unwrap();
    seekable.seek(Duration::from_millis(100)).unwrap();
    let sought = seekable.next_sample().unwrap().unwrap();
    assert_eq!(unit_sequence(&sought.unit), 6);

    std::fs::remove_dir_all(directory).unwrap();
}

#[tokio::test]
async fn mp4_muxer_trait_roundtrip() {
    let directory = temporary_directory();
    std::fs::create_dir_all(&directory).unwrap();
    let description = rtflow_testkit::description("archive", &[Codec::H264]);
    let mut muxer: Box<dyn Muxer> =
        Box::new(Mp4Muxer::create(&directory, &description, Duration::ZERO, 1024 * 1024).unwrap());
    for sequence in 0..6u32 {
        muxer.write_unit(&marked_mp4_unit(sequence)).unwrap();
    }
    assert!(muxer.finish().unwrap().is_empty());
    let mut demuxer = RecordingDemuxer::open(&directory, 1024 * 1024).unwrap();
    let mut sequences = Vec::new();
    while let Some(sample) = demuxer.next_sample().unwrap() {
        sequences.push(unit_sequence(&sample.unit));
    }
    assert_eq!(sequences, vec![0, 1, 2, 3, 4, 5]);
    std::fs::remove_dir_all(directory).unwrap();
}
