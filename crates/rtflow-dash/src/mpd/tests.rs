use super::*;
use bytes::Bytes;
use rtflow_media::{Codec, TrackDescription};

fn test_description() -> MediaDescription {
    MediaDescription {
        session_name: "test".into(),
        tracks: vec![
            TrackDescription {
                simulcast_id: None,
                extradata: Default::default(),
                id: 0,
                kind: MediaKind::Video,
                codec: Codec::H264,
                clock_rate: rtflow_media::clock::VIDEO_CLOCK_RATE,
                channels: None,
                payload_type: 96,
                fmtp: None,
                control: "trackID=0".into(),
                width: Some(1280),
                height: Some(720),
                frame_rate: Some((30, 1)),
                crypto: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
            },
            TrackDescription {
                simulcast_id: None,
                extradata: Default::default(),
                id: 1,
                kind: MediaKind::Audio,
                codec: Codec::AAC,
                clock_rate: 44100,
                channels: Some(2),
                payload_type: 97,
                fmtp: None,
                control: "trackID=1".into(),
                width: None,
                height: None,
                frame_rate: None,
                crypto: None,
                direction: None,
                ptime: None,
                rtcp: None,
                bandwidth_as: None,
                rtx: None,
            },
        ],
        connection: None,
    }
}

fn segment(sequence: u64, timestamp_secs: u64) -> Segment {
    Segment {
        sequence,
        duration: Duration::from_secs(2),
        init: Bytes::new(),
        data: Bytes::new(),
        starts_with_keyframe: true,
        discontinuity: false,
        discontinuity_sequence: None,
        timestamp: Duration::from_secs(timestamp_secs),
        format: rtflow_hls::segmenter::SegmentFormat::Fmp4,
        subtitles: Vec::new(),
        events: Vec::new(),
    }
}

fn video_rep<'a>(
    description: &'a MediaDescription,
    segments: &'a [Segment],
    codec: Option<&str>,
) -> MpdVideoTrack<'a> {
    let track = description
        .tracks
        .iter()
        .find(|track| track.kind == MediaKind::Video)
        .expect("video track");
    MpdVideoTrack {
        id: track.id,
        track,
        segments,
        codec: codec.map(str::to_owned),
        dimensions: None,
    }
}

fn audio_rep<'a>(description: &'a MediaDescription, segments: &'a [Segment]) -> MpdAudioTrack<'a> {
    let track = description
        .tracks
        .iter()
        .find(|track| track.kind == MediaKind::Audio)
        .expect("audio track");
    MpdAudioTrack {
        id: track.id,
        track,
        segments,
    }
}

#[test]
fn generates_per_track_mpd() {
    let description = test_description();
    let video = vec![segment(1, 0), segment(2, 2)];
    let audio = vec![segment(1, 0), segment(2, 2)];
    let video_rep = video_rep(&description, &video, None);
    let audio_rep = audio_rep(&description, &audio);
    let mpd = generate_mpd(
        &[video_rep],
        &[audio_rep],
        &description,
        &MpdConfig::default(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        Duration::ZERO,
    );

    assert!(mpd.contains("<?xml version=\"1.0\""));
    assert!(mpd.contains("type=\"dynamic\""));
    assert!(mpd.contains("urn:mpeg:dash:profile:isoff-live:2011"));
    assert_eq!(mpd.matches("<AdaptationSet").count(), 2);
    assert_eq!(mpd.matches("<SegmentTemplate").count(), 2);
    assert!(mpd.contains("initialization=\"video-0-init.mp4\""));
    assert!(mpd.contains("media=\"video-0-$Number$.m4s\""));
    assert!(mpd.contains("initialization=\"audio-init.mp4\""));
    assert!(mpd.contains("media=\"audio-$Number$.m4s\""));
    assert!(mpd.contains("codecs=\"avc1.42E01E\""));
    assert!(mpd.contains("codecs=\"mp4a.40.2\""));
    assert!(mpd.contains("<Representation id=\"video-0\""));
    assert!(mpd.contains("<Representation id=\"audio\""));
    assert!(mpd.contains("startNumber=\"1\""));
    assert!(mpd.contains("<UTCTiming"));
    assert!(mpd.contains("<S t=\"0\" d=\"180000\"/>"));
    assert!(mpd.contains("<S t=\"180000\" d=\"180000\"/>"));
    assert!(mpd.contains("<S t=\"0\" d=\"88200\"/>"));
    assert!(mpd.contains("<S t=\"88200\" d=\"88200\"/>"));
    assert!(mpd.contains("suggestedPresentationDelay="));
    assert!(mpd.contains("maximumSegmentDuration="));
    assert!(mpd.contains("publishTime="));
    assert!(mpd.contains("width=\"1280\""));
    assert!(mpd.contains("height=\"720\""));
    assert!(mpd.contains("frameRate=\"30/1\""));
    assert!(mpd.contains("audioSamplingRate=\"44100\""));
}

#[test]
fn multiple_video_tracks_become_representations() {
    let mut description = test_description();
    let mut second = description.tracks[0].clone();
    second.id = 1;
    second.width = Some(640);
    second.height = Some(360);
    description.tracks.push(second);
    let first_segments = vec![segment(1, 0)];
    let second_segments = vec![segment(1, 0)];
    let first = MpdVideoTrack {
        id: 0,
        track: &description.tracks[0],
        segments: &first_segments,
        codec: None,
        dimensions: None,
    };
    let second = MpdVideoTrack {
        id: 1,
        track: &description.tracks[1],
        segments: &second_segments,
        codec: None,
        dimensions: None,
    };
    let mpd = generate_mpd(
        &[first, second],
        &[],
        &description,
        &MpdConfig::default(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        Duration::ZERO,
    );
    assert_eq!(mpd.matches("<AdaptationSet").count(), 1);
    assert_eq!(mpd.matches("<Representation id=\"video-").count(), 2);
    assert!(mpd.contains("initialization=\"video-0-init.mp4\""));
    assert!(mpd.contains("initialization=\"video-1-init.mp4\""));
    assert!(mpd.contains("video-0-$Number$.m4s"));
    assert!(mpd.contains("video-1-$Number$.m4s"));
}

#[test]
fn multiple_audio_tracks_become_adaptation_sets() {
    let mut description = test_description();
    let mut second = description.tracks[1].clone();
    second.id = 2;
    description.tracks.push(second);
    let first_segments = vec![segment(1, 0)];
    let second_segments = vec![segment(1, 0)];
    let first = MpdAudioTrack {
        id: 1,
        track: &description.tracks[1],
        segments: &first_segments,
    };
    let second = MpdAudioTrack {
        id: 2,
        track: &description.tracks[2],
        segments: &second_segments,
    };
    let mpd = generate_mpd(
        &[],
        &[first, second],
        &description,
        &MpdConfig::default(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        Duration::ZERO,
    );
    assert_eq!(mpd.matches("mimeType=\"audio/mp4\"").count(), 2);
    assert!(mpd.contains("initialization=\"audio-1-init.mp4\""));
    assert!(mpd.contains("initialization=\"audio-2-init.mp4\""));
    assert!(mpd.contains("audio-1-$Number$.m4s"));
    assert!(mpd.contains("audio-2-$Number$.m4s"));
}

#[test]
fn http_utc_timing_url_is_emitted() {
    let description = test_description();
    let segments = vec![segment(1, 0)];
    let video = video_rep(&description, &segments, None);
    let config = MpdConfig {
        utc_timing_url: Some("/api/v1/time".into()),
        ..MpdConfig::default()
    };
    let mpd = generate_mpd(
        &[video],
        &[],
        &description,
        &config,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        Duration::ZERO,
    );
    assert!(mpd.contains("urn:mpeg:dash:utc:http-iso:2014"), "{mpd}");
    assert!(mpd.contains("value=\"/api/v1/time\""), "{mpd}");
}

#[test]
fn estimates_frame_rate_from_trun() {
    let samples = 2u32;
    let tick = 3600u32;
    let trun_size = 20 + samples * 16;
    let mut data = Vec::new();
    data.extend_from_slice(&trun_size.to_be_bytes());
    data.extend_from_slice(b"trun");
    data.extend_from_slice(&0x000f01u32.to_be_bytes());
    data.extend_from_slice(&samples.to_be_bytes());
    data.extend_from_slice(&0u32.to_be_bytes());
    for _ in 0..samples {
        data.extend_from_slice(&tick.to_be_bytes());
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(&0i32.to_be_bytes());
    }
    let mut segment = segment(1, 0);
    segment.data = Bytes::from(data);
    assert_eq!(video_frame_rate(&[segment], 90_000), Some((25, 1)));
}

#[test]
fn query_is_propagated_to_init_and_media() {
    let description = test_description();
    let video = vec![segment(7, 0)];
    let audio = vec![segment(7, 0)];
    let video_rep = video_rep(&description, &video, Some("avc1.640028"));
    let audio_rep = audio_rep(&description, &audio);
    let mpd = generate_mpd_q(
        &[video_rep],
        &[audio_rep],
        &description,
        &MpdConfig::default(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        Duration::ZERO,
        "token=abc",
    );
    assert!(mpd.contains("initialization=\"video-0-init.mp4?token=abc\""));
    assert!(mpd.contains("media=\"video-0-$Number$.m4s?token=abc\""));
    assert!(mpd.contains("initialization=\"audio-init.mp4?token=abc\""));
    assert!(mpd.contains("media=\"audio-$Number$.m4s?token=abc\""));
    assert!(mpd.contains("codecs=\"avc1.640028\""));
}

#[test]
fn audio_only_mpd_uses_audio_mime() {
    let mut description = test_description();
    description
        .tracks
        .retain(|track| track.kind == MediaKind::Audio);
    let audio = vec![segment(1, 0)];
    let mpd = generate_mpd(
        &[],
        &[audio_rep(&description, &audio)],
        &description,
        &MpdConfig::default(),
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        Duration::ZERO,
    );
    assert_eq!(mpd.matches("<AdaptationSet").count(), 1);
    assert!(mpd.contains("mimeType=\"audio/mp4\""));
    assert!(!mpd.contains(" video-init.mp4"));
    assert!(mpd.contains("audioSamplingRate=\"44100\""));
}

#[test]
fn generates_static_mpd_for_vod() {
    let description = test_description();
    let video = vec![segment(0, 0), segment(1, 2)];
    let audio = vec![segment(0, 0), segment(1, 2)];
    let video_rep = video_rep(&description, &video, None);
    let audio_rep = audio_rep(&description, &audio);
    let mpd = generate_static_mpd(
        &[video_rep],
        &[audio_rep],
        &description,
        &MpdConfig::default(),
        Duration::from_secs(4),
        "token=abc",
    );
    assert!(mpd.contains("type=\"static\""));
    assert!(mpd.contains("mediaPresentationDuration=\"PT4.000S\""));
    assert!(mpd.contains("duration=\"PT4.000S\""));
    assert!(mpd.contains("initialization=\"video-0-init.mp4?token=abc\""));
    assert!(mpd.contains("initialization=\"audio-init.mp4?token=abc\""));
    assert!(mpd.contains("media=\"video-0-$Number$.m4s?token=abc\""));
    assert!(mpd.contains("media=\"audio-$Number$.m4s?token=abc\""));
    assert_eq!(mpd.matches("<AdaptationSet").count(), 2);
}

#[test]
fn format_duration_works() {
    assert_eq!(format_duration(Duration::from_secs(2)), "PT2.000S");
    assert_eq!(format_duration(Duration::from_millis(1500)), "PT1.500S");
    assert_eq!(format_duration(Duration::from_secs(30)), "PT30.000S");
}
