//! Hardware-in-the-loop check: a camera and a microphone given the same
//! caller-provided origin must both report PTS measured from that origin
//! (not from their own spawn time).
#![cfg(all(target_os = "linux", feature = "camera", feature = "microphone"))]

use rtflow_capture::{CameraConfig, CameraSource, MicrophoneConfig, MicrophoneSource};
use rtflow_mount::{MountConfig, MountRegistry};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::test]
#[ignore = "requires a real V4L2 camera and ALSA microphone (RTFLOW_CAPTURE_VIDEO / RTFLOW_CAPTURE_AUDIO)"]
async fn shared_origin_offsets_video_and_audio_pts() {
    let video_device =
        std::env::var("RTFLOW_CAPTURE_VIDEO").unwrap_or_else(|_| "/dev/video0".into());
    let audio_device = std::env::var("RTFLOW_CAPTURE_AUDIO").unwrap_or_else(|_| "default".into());
    let camera_config = CameraConfig {
        device: video_device.into(),
        ..CameraConfig::default()
    };
    let camera_info = CameraSource::probe(&camera_config).expect("probe V4L2 camera");
    let microphone_config = MicrophoneConfig {
        device: audio_device,
        track_id: 1,
        ..MicrophoneConfig::default()
    };
    let mut description = CameraSource::description(&camera_info);
    description
        .tracks
        .extend(microphone_config.description().tracks);

    let registry = Arc::new(MountRegistry::new(4));
    let mount = registry
        .register(
            Arc::from("/capture/shared-origin"),
            MountConfig::Local { description },
        )
        .expect("register mount");
    let video_publisher = mount.publisher().expect("video publisher");
    let audio_publisher = mount.publisher().expect("audio publisher");
    let (mut frames, _startup) = mount.subscribe_with_startup();

    // A deliberately old origin makes the assertion unambiguous: PTS must be
    // about ten seconds, not near zero as with per-source Instant::now().
    let offset = Duration::from_secs(10);
    let origin = Instant::now() - offset;
    let camera = CameraSource::spawn_with_origin(video_publisher, camera_config, origin)
        .expect("spawn camera capture");
    let microphone =
        MicrophoneSource::spawn_with_origin(audio_publisher, microphone_config, origin)
            .expect("spawn microphone capture");

    let mut video_pts = None;
    let mut audio_pts = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while (video_pts.is_none() || audio_pts.is_none()) && tokio::time::Instant::now() < deadline {
        let unit = tokio::time::timeout(Duration::from_secs(2), frames.recv())
            .await
            .expect("capture frame timeout")
            .expect("capture stream ended");
        match unit.kind() {
            rtflow_media::MediaKind::Video if video_pts.is_none() => video_pts = Some(unit.pts),
            rtflow_media::MediaKind::Audio if audio_pts.is_none() => audio_pts = Some(unit.pts),
            _ => {}
        }
    }
    camera.shutdown();
    microphone.shutdown();

    let video_pts = video_pts.expect("no camera frame");
    let audio_pts = audio_pts.expect("no microphone frame");
    let upper = Duration::from_secs(20);
    for (name, pts) in [("video", video_pts), ("audio", audio_pts)] {
        assert!(
            pts >= offset && pts <= upper,
            "{name} PTS {pts:?} was not measured from the shared origin (expected {offset:?}..={upper:?})"
        );
    }
    let difference = video_pts.abs_diff(audio_pts);
    assert!(
        difference <= Duration::from_secs(5),
        "video/audio first-frame PTS differ by {difference:?} (shared origin drift)"
    );
}
