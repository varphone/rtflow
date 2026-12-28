//! V4L2 camera capture (Linux).
//!
//! Frames are pulled from the driver with memory-mapped streaming I/O and
//! pushed into a mount as normal `AccessUnit`s. MJPEG buffers are complete
//! JPEG images, so they go out as `Codec::JPEG` with one copy into `Bytes`
//! (the driver buffer is reused by the kernel). NV12/YUYV are raw and need an
//! application-supplied [`VideoEncoder`].

use crate::video_types::{
    CameraConfig, CameraFormat, CameraFormatSupport, CameraInfo, CameraStats, CameraStatsSnapshot,
    VideoEncoder, VideoFrame,
};
use bytes::Bytes;
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec, MediaDescription, TrackDescription};
use rtflow_mount::{LocalPublisher, PushResult};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use v4l::buffer::Type;
use v4l::format::FourCC;
use v4l::io::mmap::Stream as MmapStream;
use v4l::io::traits::{CaptureStream, Stream as StreamTrait};
use v4l::prelude::*;
use v4l::video::Capture;

/// RTP clock for video payloads.
const RTP_VIDEO_CLOCK: u64 = 90_000;

/// Local camera source.
pub struct CameraSource;

impl CameraSource {
    /// Open the device, negotiate the requested format and return the result
    /// without streaming (useful for `--list-formats` style diagnostics).
    pub fn probe(config: &CameraConfig) -> Result<CameraInfo> {
        config.validate()?;
        let device = open_device(&config.device)?;
        negotiate(&device, config)
    }

    /// Mount description for a probed camera (JPEG track).
    pub fn description(info: &CameraInfo) -> MediaDescription {
        MediaDescription::new(
            "camera",
            vec![TrackDescription::jpeg_video(0, info.width, info.height)],
        )
    }

    /// Start streaming MJPEG frames into `publisher`.
    ///
    /// Raw formats are rejected: use [`CameraSource::spawn_encoded`] with an
    /// encoder for NV12/YUYV.
    pub fn spawn(publisher: LocalPublisher, config: CameraConfig) -> Result<CameraTask> {
        if !config.format.is_compressed() {
            return Err(Error::Unsupported(format!(
                "camera format {} needs an encoder; use spawn_encoded()",
                config.format.as_str()
            )));
        }
        Self::start(publisher, config, None, Instant::now())
    }

    /// Like [`spawn`](Self::spawn) but timestamps are measured from `origin`.
    ///
    /// Pass the same origin to a [`MicrophoneSource`](crate::MicrophoneSource)
    /// so audio and video PTS share one clock and keep their capture offset.
    pub fn spawn_with_origin(
        publisher: LocalPublisher,
        config: CameraConfig,
        origin: Instant,
    ) -> Result<CameraTask> {
        if !config.format.is_compressed() {
            return Err(Error::Unsupported(format!(
                "camera format {} needs an encoder; use spawn_encoded_with_origin()",
                config.format.as_str()
            )));
        }
        Self::start(publisher, config, None, origin)
    }

    /// Start streaming raw frames through `encoder`.
    pub fn spawn_encoded(
        publisher: LocalPublisher,
        config: CameraConfig,
        encoder: Box<dyn VideoEncoder>,
    ) -> Result<CameraTask> {
        Self::spawn_encoded_with_origin(publisher, config, encoder, Instant::now())
    }

    /// Like [`spawn_encoded`](Self::spawn_encoded) with a caller-provided
    /// timestamp origin shared with an audio source.
    pub fn spawn_encoded_with_origin(
        publisher: LocalPublisher,
        config: CameraConfig,
        encoder: Box<dyn VideoEncoder>,
        origin: Instant,
    ) -> Result<CameraTask> {
        if config.format.is_compressed() {
            return Err(Error::InvalidConfig(
                "spawn_encoded() is for raw formats; use spawn() for MJPEG".into(),
            ));
        }
        Self::start(publisher, config, Some(encoder), origin)
    }

    fn start(
        publisher: LocalPublisher,
        config: CameraConfig,
        encoder: Option<Box<dyn VideoEncoder>>,
        origin: Instant,
    ) -> Result<CameraTask> {
        config.validate()?;
        let cancel = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(CameraStats::default());
        let (ready_tx, ready_rx) = mpsc::channel::<Result<CameraInfo>>();
        let thread_cancel = Arc::clone(&cancel);
        let thread_stats = Arc::clone(&stats);
        let thread_config = config.clone();
        let handle = std::thread::Builder::new()
            .name("rtflow-camera".into())
            .spawn(move || {
                run_capture(
                    thread_config,
                    publisher,
                    encoder,
                    thread_cancel,
                    thread_stats,
                    ready_tx,
                    origin,
                );
            })
            .map_err(|error| Error::Media(format!("cannot start camera thread: {error}")))?;

        // The thread reports the negotiated parameters once the device is open;
        // a failure surfaces here instead of as a silent background error.
        let info = match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(info)) => info,
            Ok(Err(error)) => {
                cancel.store(true, Ordering::Relaxed);
                let _ = handle.join();
                return Err(error);
            }
            Err(_) => {
                cancel.store(true, Ordering::Relaxed);
                return Err(Error::Media("camera did not become ready in time".into()));
            }
        };
        Ok(CameraTask {
            info,
            stats,
            cancel,
            handle: Some(handle),
        })
    }
}

/// A running camera capture task.
pub struct CameraTask {
    info: CameraInfo,
    stats: Arc<CameraStats>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl CameraTask {
    /// Negotiated capture parameters.
    pub fn info(&self) -> &CameraInfo {
        &self.info
    }

    /// Capture counters.
    pub fn stats(&self) -> CameraStatsSnapshot {
        self.stats.snapshot()
    }

    /// Stop capturing and wait for the device to be released.
    pub fn shutdown(mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CameraTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn open_device(path: &Path) -> Result<Device> {
    Device::with_path(path)
        .map_err(|error| Error::Media(format!("cannot open camera {}: {error}", path.display())))
}

/// Capability check, format negotiation and parameter setup.
fn negotiate(device: &Device, config: &CameraConfig) -> Result<CameraInfo> {
    let caps = device
        .query_caps()
        .map_err(|error| Error::Media(format!("camera query_caps failed: {error}")))?;
    if !caps
        .capabilities
        .contains(v4l::capability::Flags::VIDEO_CAPTURE)
    {
        return Err(Error::Unsupported(format!(
            "{} is not a video capture device (capabilities {:#x})",
            config.device.display(),
            caps.capabilities.bits()
        )));
    }

    let mut supported = Vec::new();
    if let Ok(descriptions) = device.enum_formats() {
        for description in descriptions {
            supported.push(CameraFormatSupport {
                fourcc: description.fourcc.repr,
                description: description.description,
                format: CameraFormat::from_fourcc(&description.fourcc.repr),
            });
        }
    }

    let requested = v4l::Format::new(
        config.width,
        config.height,
        FourCC::new(&config.format.fourcc()),
    );
    let actual = device.set_format(&requested).map_err(|error| {
        let available = supported
            .iter()
            .map(|entry| String::from_utf8_lossy(&entry.fourcc).into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        Error::Media(format!(
            "camera {} does not accept {}x{} {}: {error} (available: {available})",
            config.device.display(),
            config.width,
            config.height,
            config.format.as_str(),
        ))
    })?;
    let format = CameraFormat::from_fourcc(&actual.fourcc.repr).unwrap_or(config.format);
    let format_description = supported
        .iter()
        .find(|entry| entry.fourcc == actual.fourcc.repr)
        .map(|entry| entry.description.clone())
        .unwrap_or_else(|| format.as_str().to_owned());

    // Frame rate is best effort: UVC often ignores SET_PARM and paces the
    // device itself. Failure is not fatal (we still get frames).
    if let Ok(mut params) = device.params() {
        params.interval = v4l::Fraction::new(1, config.fps.max(1));
        let _ = device.set_params(&params);
    }

    Ok(CameraInfo {
        device: config.device.clone(),
        width: actual.width,
        height: actual.height,
        fps: config.fps,
        format,
        format_description,
        stride: actual.stride,
        frame_bytes: actual.size,
        supported,
    })
}

fn run_capture(
    config: CameraConfig,
    publisher: LocalPublisher,
    mut encoder: Option<Box<dyn VideoEncoder>>,
    cancel: Arc<AtomicBool>,
    stats: Arc<CameraStats>,
    ready: mpsc::Sender<Result<CameraInfo>>,
    origin: Instant,
) {
    let device = match open_device(&config.device) {
        Ok(device) => device,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let info = match negotiate(&device, &config) {
        Ok(info) => info,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let mut stream = match MmapStream::with_buffers(&device, Type::VideoCapture, config.buffers) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = ready.send(Err(Error::Media(format!(
                "camera {} streaming failed: {error}",
                config.device.display()
            ))));
            return;
        }
    };
    stream.set_timeout(config.poll_timeout);
    let codec = encoder.as_ref().map(|encoder| encoder.codec());
    // Report the negotiated parameters before the first frame so the caller
    // can register the mount with the right description.
    if ready.send(Ok(info.clone())).is_err() {
        return;
    }
    tracing::info!(
        device = %info.device.display(),
        width = info.width,
        height = info.height,
        fps = info.fps,
        format = %info.format_description,
        codec = ?codec,
        "camera capture started"
    );

    let mut consecutive_errors = 0u32;
    while !cancel.load(Ordering::Relaxed) {
        let (buffer, meta) = match stream.next() {
            Ok(frame) => {
                consecutive_errors = 0;
                frame
            }
            Err(error) => {
                let retryable = matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                );
                if !retryable {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(error = %error, "camera frame read failed");
                    if consecutive_errors >= 10 {
                        tracing::error!("camera: too many consecutive errors, stopping");
                        break;
                    }
                }
                continue;
            }
        };
        let used = (meta.bytesused as usize).min(buffer.len());
        if used == 0 {
            continue;
        }
        let pts = crate::clock::pts_since(origin, std::time::Instant::now());
        let rtp_timestamp = rtp_timestamp(pts);
        let frame = VideoFrame {
            data: &buffer[..used],
            format: info.format,
            width: info.width,
            height: info.height,
            stride: info.stride,
            sequence: meta.sequence,
            pts,
        };

        if let Some(encoder) = encoder.as_mut() {
            match encoder.encode(&frame) {
                Ok(units) => {
                    for unit in units {
                        push(
                            &publisher,
                            &stats,
                            encoder.codec(),
                            unit.data,
                            unit.is_keyframe,
                            pts,
                            rtp_timestamp,
                        );
                    }
                }
                Err(error) => {
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(error = %error, "camera encoder failed");
                }
            }
        } else {
            // MJPEG: one complete JPEG image per buffer, every frame independent.
            push(
                &publisher,
                &stats,
                Codec::JPEG,
                Bytes::copy_from_slice(frame.data),
                true,
                pts,
                rtp_timestamp,
            );
        }
    }
    let _ = StreamTrait::stop(&mut stream);
    tracing::info!("camera capture stopped");
}

#[allow(clippy::too_many_arguments)]
fn push(
    publisher: &LocalPublisher,
    stats: &CameraStats,
    codec: Codec,
    data: Bytes,
    is_keyframe: bool,
    pts: Duration,
    rtp_timestamp: u32,
) {
    stats.frames.fetch_add(1, Ordering::Relaxed);
    stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
    let unit = AccessUnit {
        track_id: 0,
        codec,
        pts,
        dts: None,
        rtp_timestamp,
        is_keyframe,
        data,
        nal_offsets: None,
    };
    match publisher.try_push(unit) {
        Ok(PushResult::Accepted) => {}
        Ok(_) => {
            stats.dropped.fetch_add(1, Ordering::Relaxed);
        }
        Err(error) => {
            stats.dropped.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(error = %error, "camera frame rejected by mount");
        }
    }
}

fn rtp_timestamp(pts: Duration) -> u32 {
    let ticks = (pts.as_micros() as u64).saturating_mul(RTP_VIDEO_CLOCK) / 1_000_000;
    ticks as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtp_timestamp_uses_the_90khz_clock() {
        assert_eq!(rtp_timestamp(Duration::ZERO), 0);
        assert_eq!(rtp_timestamp(Duration::from_secs(1)), 90_000);
        assert_eq!(rtp_timestamp(Duration::from_millis(500)), 45_000);
    }
}
