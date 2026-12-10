//! Stub camera source for non-Linux targets or when the feature is off.

use crate::video_types::{CameraConfig, CameraInfo, VideoEncoder};
use rtflow_core::error::{Error, Result};
use rtflow_mount::LocalPublisher;

/// Local camera source (unavailable on this platform).
pub struct CameraSource;

impl CameraSource {
    /// Always fails on this platform.
    pub fn probe(_config: &CameraConfig) -> Result<CameraInfo> {
        Err(unsupported())
    }

    /// Start streaming (always fails on this platform).
    pub fn spawn(_publisher: LocalPublisher, _config: CameraConfig) -> Result<CameraTask> {
        Err(unsupported())
    }

    /// Start streaming raw frames (always fails on this platform).
    pub fn spawn_encoded(
        _publisher: LocalPublisher,
        _config: CameraConfig,
        _encoder: Box<dyn VideoEncoder>,
    ) -> Result<CameraTask> {
        Err(unsupported())
    }
}

/// Placeholder task so callers compile on every platform.
pub struct CameraTask;

impl CameraTask {
    /// Stop capturing (no-op).
    pub fn shutdown(self) {}
}

fn unsupported() -> Error {
    Error::Unsupported("camera capture needs Linux (V4L2) and the camera feature".to_string())
}
