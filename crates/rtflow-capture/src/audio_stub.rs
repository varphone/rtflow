//! Stub microphone source for non-Linux targets or when the feature is off.

use crate::audio_types::MicrophoneConfig;
use rtflow_core::error::{Error, Result};
use rtflow_mount::LocalPublisher;

/// Local microphone source (unavailable on this platform).
pub struct MicrophoneSource;

impl MicrophoneSource {
    /// Start capturing (always fails on this platform).
    pub fn spawn(_publisher: LocalPublisher, _config: MicrophoneConfig) -> Result<MicrophoneTask> {
        Err(Error::Unsupported(
            "microphone capture needs Linux (ALSA) and the microphone feature".to_string(),
        ))
    }
}

/// Placeholder task so callers compile on every platform.
pub struct MicrophoneTask;

impl MicrophoneTask {
    /// Stop capturing (no-op).
    pub fn shutdown(self) {}
}
