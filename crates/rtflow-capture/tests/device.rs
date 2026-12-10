//! Real-device tests for the camera source.
//!
//! These need a V4L2 capture device (default `/dev/video0`) and are ignored by
//! default so CI without hardware stays green:
//!
//! ```bash
//! cargo test -p rtflow-capture --features camera --test device -- --ignored
//! ```

#![cfg(all(target_os = "linux", feature = "camera"))]

use rtflow_capture::{CameraConfig, CameraFormat, CameraSource};

fn device_available() -> bool {
    std::path::Path::new("/dev/video0").exists()
}

#[test]
#[ignore = "needs a V4L2 camera at /dev/video0"]
fn probes_the_default_camera_at_640x480_30fps() {
    if !device_available() {
        eprintln!("no /dev/video0, skipping");
        return;
    }
    let info = CameraSource::probe(&CameraConfig::default()).expect("probe camera");
    assert_eq!(info.width, 640);
    assert_eq!(info.height, 480);
    assert_eq!(info.fps, 30);
    assert_eq!(info.format, CameraFormat::Mjpeg);
    assert!(!info.format_description.is_empty());
    let fourccs: Vec<[u8; 4]> = info.supported.iter().map(|entry| entry.fourcc).collect();
    assert!(
        fourccs.contains(b"MJPG"),
        "camera should advertise MJPEG, got {fourccs:?}"
    );
}

#[test]
#[ignore = "needs a V4L2 camera at /dev/video0"]
fn probes_nv12_when_the_camera_supports_it() {
    if !device_available() {
        eprintln!("no /dev/video0, skipping");
        return;
    }
    let config = CameraConfig {
        format: CameraFormat::Nv12,
        ..CameraConfig::default()
    };
    let info = CameraSource::probe(&config).expect("probe NV12");
    assert_eq!(info.format, CameraFormat::Nv12);
    assert_eq!((info.width, info.height), (640, 480));
    assert!(
        info.stride >= 640,
        "NV12 stride should cover a 640px row, got {}",
        info.stride
    );
    assert!(
        info.frame_bytes >= 640 * 480 * 3 / 2,
        "NV12 frame should hold a full 4:2:0 image, got {}",
        info.frame_bytes
    );
}

#[test]
#[ignore = "needs a V4L2 camera at /dev/video0"]
fn rejects_a_non_capture_device() {
    // /dev/video1 on UVC cameras is a metadata node: capture must be refused.
    let config = CameraConfig {
        device: "/dev/video1".into(),
        ..CameraConfig::default()
    };
    match CameraSource::probe(&config) {
        Ok(info) => panic!("metadata node should not be a capture device: {info:?}"),
        Err(error) => {
            let message = error.to_string();
            assert!(
                message.contains("not a video capture device"),
                "unexpected error: {message}"
            );
        }
    }
}
