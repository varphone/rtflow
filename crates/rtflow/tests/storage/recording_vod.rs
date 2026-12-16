use rtflow::{
    Codec, Demuxer, MountConfig, RecordOutcome, RecordingCatalog, RecordingConfig,
    RecordingDemuxer, RecordingVodSource, RtspServer, SegmentRecorder, ServerConfig,
    client::{ClientOptions, RtspClient},
    protocol::range::{NptPosition, NptRange},
    proxy::UpstreamTransport,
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
    let config = RecordingConfig {
        directory: directory.clone(),
        segment_duration: Duration::from_millis(100),
        max_segment_bytes: 1024 * 1024,
        max_disk_bytes: 8 * 1024 * 1024,
        max_segments: 8,
        queue_capacity: 8,
        sync_on_finalize: false,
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
