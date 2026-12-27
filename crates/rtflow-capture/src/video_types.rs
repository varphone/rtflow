//! Camera configuration and frame types (platform independent).

use bytes::Bytes;
use rtflow_core::error::{Error, Result};
use rtflow_media::{Codec, MediaDescription};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

/// Default device node.
pub const DEFAULT_DEVICE: &str = "/dev/video0";
/// Default capture width.
pub const DEFAULT_WIDTH: u32 = 640;
/// Default capture height.
pub const DEFAULT_HEIGHT: u32 = 480;
/// Default capture rate.
pub const DEFAULT_FPS: u32 = 30;

/// Pixel format requested from the camera.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
#[non_exhaustive]
pub enum CameraFormat {
    /// Motion-JPEG: every buffer is a complete JPEG image (default).
    #[default]
    Mjpeg,
    /// Raw 8-bit 4:2:0 semi-planar (needs an encoder to stream).
    Nv12,
    /// Raw 8-bit 4:2:2 packed (needs an encoder to stream).
    Yuyv,
}

impl CameraFormat {
    /// V4L2 four-character code for this format.
    pub const fn fourcc(self) -> [u8; 4] {
        match self {
            Self::Mjpeg => *b"MJPG",
            Self::Nv12 => *b"NV12",
            Self::Yuyv => *b"YUYV",
        }
    }

    /// Human-readable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mjpeg => "mjpeg",
            Self::Nv12 => "nv12",
            Self::Yuyv => "yuyv",
        }
    }

    /// Reverse of [`CameraFormat::as_str`], for CLI/config parsing.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mjpeg" | "mjpg" | "jpeg" => Some(Self::Mjpeg),
            "nv12" => Some(Self::Nv12),
            "yuyv" | "yuy2" => Some(Self::Yuyv),
            _ => None,
        }
    }

    /// Recognise a driver fourcc.
    pub fn from_fourcc(fourcc: &[u8; 4]) -> Option<Self> {
        match fourcc {
            b"MJPG" => Some(Self::Mjpeg),
            b"NV12" => Some(Self::Nv12),
            b"YUYV" => Some(Self::Yuyv),
            _ => None,
        }
    }

    /// True for formats that arrive compressed and can be streamed as-is.
    pub const fn is_compressed(self) -> bool {
        matches!(self, Self::Mjpeg)
    }

    /// Expected buffer size for raw formats (`None` for MJPEG).
    pub const fn frame_size(self, width: u32, height: u32) -> Option<usize> {
        let pixels = match (width as usize).checked_mul(height as usize) {
            Some(pixels) => pixels,
            None => return None,
        };
        match self {
            Self::Mjpeg => None,
            Self::Nv12 => match pixels.checked_mul(3) {
                Some(tripled) => tripled.checked_div(2),
                None => None,
            },
            Self::Yuyv => pixels.checked_mul(2),
        }
    }
}

/// Camera capture configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CameraConfig {
    /// Device node (`/dev/video0`).
    pub device: PathBuf,
    /// Requested width in pixels.
    pub width: u32,
    /// Requested height in pixels.
    pub height: u32,
    /// Requested frame rate (`30` by default).
    pub fps: u32,
    /// Pixel format to request.
    pub format: CameraFormat,
    /// Driver buffers to queue (4 is enough for 1080p MJPEG).
    pub buffers: u32,
    /// How long to wait for a frame before giving up on this attempt.
    pub poll_timeout: Duration,
}

impl Default for CameraConfig {
    fn default() -> Self {
        Self {
            device: PathBuf::from(DEFAULT_DEVICE),
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
            fps: DEFAULT_FPS,
            format: CameraFormat::Mjpeg,
            buffers: 4,
            poll_timeout: Duration::from_secs(2),
        }
    }
}

impl CameraConfig {
    /// Validate the configuration before touching a device.
    pub fn validate(&self) -> Result<()> {
        if self.device.as_os_str().is_empty() {
            return Err(Error::InvalidConfig("camera device path is empty".into()));
        }
        if self.width == 0 || self.height == 0 {
            return Err(Error::InvalidConfig(
                "camera width/height must be non-zero".into(),
            ));
        }
        if self.width > 16_384 || self.height > 16_384 {
            return Err(Error::InvalidConfig(
                "camera resolution is out of range".into(),
            ));
        }
        if !(1..=240).contains(&self.fps) {
            return Err(Error::InvalidConfig("camera fps must be 1..=240".into()));
        }
        if !(2..=32).contains(&self.buffers) {
            return Err(Error::InvalidConfig("camera buffers must be 2..=32".into()));
        }
        if self.poll_timeout.is_zero() {
            return Err(Error::InvalidConfig(
                "camera poll timeout must be positive".into(),
            ));
        }
        Ok(())
    }
}

/// One pixel format the device advertises.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CameraFormatSupport {
    /// Driver fourcc.
    pub fourcc: [u8; 4],
    /// Driver description (e.g. `Motion-JPEG, compressed`).
    pub description: String,
    /// Recognised format, when rtflow knows it.
    pub format: Option<CameraFormat>,
}

/// Negotiated capture parameters.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CameraInfo {
    pub device: PathBuf,
    /// Width actually negotiated (may differ from the request).
    pub width: u32,
    /// Height actually negotiated.
    pub height: u32,
    /// Frame rate requested (the driver may round it).
    pub fps: u32,
    /// Format actually negotiated.
    pub format: CameraFormat,
    /// Driver description of the negotiated pixel format.
    pub format_description: String,
    /// Bytes per line reported by the driver.
    pub stride: u32,
    /// Maximum buffer size reported by the driver.
    pub frame_bytes: u32,
    /// All formats the device advertises.
    pub supported: Vec<CameraFormatSupport>,
}

/// Capture counters (shared with the capture thread).
#[derive(Debug, Default)]
pub struct CameraStats {
    pub(crate) frames: AtomicU64,
    pub(crate) bytes: AtomicU64,
    pub(crate) dropped: AtomicU64,
    pub(crate) errors: AtomicU64,
}

/// Point-in-time copy of [`CameraStats`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CameraStatsSnapshot {
    /// Frames captured from the device.
    pub frames: u64,
    /// Payload bytes captured.
    pub bytes: u64,
    /// Frames the mount refused (no subscriber / queue full).
    pub dropped: u64,
    /// Driver or encoder errors while streaming.
    pub errors: u64,
}

impl CameraStats {
    /// Read the counters.
    pub fn snapshot(&self) -> CameraStatsSnapshot {
        CameraStatsSnapshot {
            frames: self.frames.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
        }
    }
}

/// A captured frame handed to a [`VideoEncoder`].
#[derive(Clone, Copy, Debug)]
pub struct VideoFrame<'a> {
    /// Raw payload (JPEG image, NV12 plane, or packed YUYV).
    pub data: &'a [u8],
    /// Pixel format of `data`.
    pub format: CameraFormat,
    pub width: u32,
    pub height: u32,
    /// Bytes per line reported by the driver.
    pub stride: u32,
    /// Driver frame sequence number.
    pub sequence: u32,
    /// Presentation time since the capture started.
    pub pts: Duration,
}

/// One encoded access unit produced by a [`VideoEncoder`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedFrame {
    /// Encoded payload (Annex-B for H.264/H.265).
    pub data: Bytes,
    /// Whether this frame is a keyframe.
    pub is_keyframe: bool,
}

/// Turns raw camera frames into streamable access units.
///
/// rtflow never encodes by itself: raw formats (NV12/YUYV) are only streamed
/// when the application supplies an encoder (hardware M2M, GStreamer, ...).
pub trait VideoEncoder: Send {
    /// Codec the encoder produces.
    fn codec(&self) -> Codec;

    /// Mount description describing the encoded track.
    fn description(&self, info: &CameraInfo) -> MediaDescription;

    /// Encode one captured frame (an encoder may return zero, one, or several
    /// access units, e.g. when a frame is held back for reordering).
    fn encode(&mut self, frame: &VideoFrame<'_>) -> Result<Vec<EncodedFrame>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_640x480_at_30fps_mjpeg() {
        let config = CameraConfig::default();
        assert_eq!(config.device, PathBuf::from("/dev/video0"));
        assert_eq!((config.width, config.height), (640, 480));
        assert_eq!(config.fps, 30);
        assert_eq!(config.format, CameraFormat::Mjpeg);
        config.validate().expect("default is valid");
    }

    #[test]
    fn rejects_invalid_configuration() {
        assert!(
            CameraConfig {
                width: 0,
                ..CameraConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            CameraConfig {
                fps: 0,
                ..CameraConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            CameraConfig {
                buffers: 1,
                ..CameraConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            CameraConfig {
                poll_timeout: Duration::ZERO,
                ..CameraConfig::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn supports_the_documented_formats() {
        assert_eq!(CameraFormat::Mjpeg.fourcc(), *b"MJPG");
        assert_eq!(CameraFormat::Nv12.fourcc(), *b"NV12");
        assert_eq!(CameraFormat::Yuyv.fourcc(), *b"YUYV");
        assert_eq!(CameraFormat::parse("mjpeg"), Some(CameraFormat::Mjpeg));
        assert_eq!(CameraFormat::parse("NV12"), Some(CameraFormat::Nv12));
        assert_eq!(CameraFormat::parse("yuy2"), Some(CameraFormat::Yuyv));
        assert_eq!(CameraFormat::parse("h264"), None);
        assert_eq!(CameraFormat::from_fourcc(b"NV12"), Some(CameraFormat::Nv12));
        assert!(CameraFormat::Mjpeg.is_compressed());
        assert!(!CameraFormat::Nv12.is_compressed());
    }

    #[test]
    fn raw_frame_sizes_match_the_pixel_layout() {
        assert_eq!(
            CameraFormat::Nv12.frame_size(640, 480),
            Some(640 * 480 * 3 / 2)
        );
        assert_eq!(CameraFormat::Yuyv.frame_size(640, 480), Some(640 * 480 * 2));
        assert_eq!(CameraFormat::Mjpeg.frame_size(640, 480), None);
    }
}
