//! Local device capture for rtflow: cameras (V4L2) and microphones (ALSA).
//!
//! The crate turns a local capture device into a normal rtflow publisher, so
//! the stream is distributed by every output the framework already has
//! (RTSP, HLS, HTTP-FLV, WebRTC, recording, ...).
//!
//! Capability summary:
//!
//! - **MJPEG** is passed through as `Codec::JPEG` (one complete JPEG image per
//!   AccessUnit, every frame a keyframe), which plays over RTSP/JPEG without
//!   transcoding. This is the default and the only compressed format.
//! - **NV12 / YUYV** are captured as raw frames and handed to a
//!   [`VideoEncoder`] supplied by the application (hardware encoder,
//!   GStreamer, ...); rtflow itself never encodes.
//! - **Microphone** capture produces G.711 (A-law/u-law) audio, which every
//!   output carries without transcoding.
//!
//! Devices are Linux-only; the configuration types exist on other platforms so
//! callers compile, but opening a device returns
//! [`rtflow_core::error::Error::Unsupported`].

#![deny(clippy::arithmetic_side_effects)]
pub mod audio_types;
mod clock;
pub mod g711;
pub mod video_types;

pub use audio_types::{MicrophoneCodec, MicrophoneConfig, MicrophoneStats, SAMPLE_RATE};
pub use video_types::{
    CameraConfig, CameraFormat, CameraFormatSupport, CameraInfo, CameraStats, CameraStatsSnapshot,
    DEFAULT_DEVICE, DEFAULT_FPS, DEFAULT_HEIGHT, DEFAULT_WIDTH, EncodedFrame, VideoEncoder,
    VideoFrame,
};

#[cfg(all(target_os = "linux", feature = "camera"))]
mod video;
#[cfg(all(target_os = "linux", feature = "camera"))]
pub use video::{CameraSource, CameraTask};

#[cfg(not(all(target_os = "linux", feature = "camera")))]
mod video_stub;
#[cfg(not(all(target_os = "linux", feature = "camera")))]
pub use video_stub::{CameraSource, CameraTask};

#[cfg(all(target_os = "linux", feature = "microphone"))]
mod audio;
#[cfg(all(target_os = "linux", feature = "microphone"))]
pub use audio::{MicrophoneSource, MicrophoneTask};

#[cfg(not(all(target_os = "linux", feature = "microphone")))]
mod audio_stub;
#[cfg(not(all(target_os = "linux", feature = "microphone")))]
pub use audio_stub::{MicrophoneSource, MicrophoneTask};
