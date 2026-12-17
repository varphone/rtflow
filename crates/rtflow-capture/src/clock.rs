//! Shared PTS origin for camera and microphone capture.

use std::time::{Duration, Instant};

/// Presentation timestamp for a capture event, measured from the shared
/// session origin passed to `CameraSource::spawn_with_origin` and
/// `MicrophoneSource::spawn_with_origin`.
#[cfg_attr(
    not(all(target_os = "linux", any(feature = "camera", feature = "microphone"))),
    allow(dead_code)
)]
pub(crate) fn pts_since(origin: Instant, at: Instant) -> Duration {
    at.saturating_duration_since(origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_origin_keeps_video_and_audio_pts_aligned() {
        let origin = Instant::now();
        let video = pts_since(origin, origin + Duration::from_millis(100));
        let audio = pts_since(origin, origin + Duration::from_millis(101));
        assert_eq!(video, Duration::from_millis(100));
        assert_eq!(audio, Duration::from_millis(101));
        assert!(audio > video);
        assert_eq!(
            pts_since(origin + Duration::from_millis(200), origin),
            Duration::ZERO
        );
    }
}
