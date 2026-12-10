//! Push mode: AppSink callback delivers frames to LocalPublisher.
//!
//! The GStreamer pipeline runs continuously. When a new sample arrives
//! at the AppSink, it is zero-copy converted to Bytes and pushed into
//! the RTSP mount's broadcast channel.

use super::buffer::buffer_to_bytes;
use gstreamer as gst;
use gstreamer_app as gst_app;
use rtflow_media::{AccessUnit, Codec};
use rtflow_mount::LocalPublisher;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

/// Set up an AppSink callback for push mode.
///
/// Each new sample is zero-copy converted and pushed to the publisher.
pub fn setup_push_callback(
    appsink: &gst_app::AppSink,
    publisher: Arc<LocalPublisher>,
    track_id: u8,
    codec: Codec,
    clock_rate: u32,
    step_ticks: u64,
) {
    // GStreamer capture sources do not share a time base (v4l2src may report
    // the monotonic uptime, alsasrc the running time since PLAYING), and their
    // PTS can be duplicated. The publisher therefore derives a nominal,
    // strictly increasing timeline from the access-unit counter: one frame per
    // `step_ticks`, which is what a live stream needs for RTP timestamps and
    // for A/V alignment.
    let counter = Arc::new(AtomicU64::new(0));
    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Error)?;
                let buffer = sample.buffer_owned().ok_or(gst::FlowError::Error)?;

                let (data, meta) = buffer_to_bytes(buffer)?;
                // AAC encoders hand out ADTS frames; the RTP packetiser
                // (RFC 3640) writes its own AU header, so drop the ADTS one.
                let data = if codec == Codec::Aac {
                    strip_adts(data)
                } else {
                    data
                };

                let index = counter.fetch_add(1, Ordering::Relaxed);
                let ticks = index.saturating_mul(step_ticks);
                let pts = Duration::from_nanos(
                    ticks.saturating_mul(1_000_000_000) / u64::from(clock_rate),
                );

                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id,
                    codec,
                    pts,
                    dts: None,
                    rtp_timestamp: ticks as u32,
                    is_keyframe: meta.is_keyframe,
                    data,
                };

                match publisher.try_push(unit) {
                    Ok(_) => Ok(gst::FlowSuccess::Ok),
                    Err(_) => Err(gst::FlowError::Error),
                }
            })
            .build(),
    );
}

/// Remove a leading ADTS header (7 or 9 bytes) from an AAC access unit.
///
/// The encoder path in this crate produces `audio/mpeg` in ADTS framing; the
/// mount expects raw access units. Anything that does not look like ADTS is
/// passed through unchanged.
fn strip_adts(data: bytes::Bytes) -> bytes::Bytes {
    const SYNC_MASK: u8 = 0xF6;
    const SYNC_PATTERN: u8 = 0xF0;
    if data.len() >= 7 && data[0] == 0xFF && (data[1] & SYNC_MASK) == SYNC_PATTERN {
        let header = if data[1] & 0x01 == 0 { 9 } else { 7 };
        if data.len() > header {
            return data.slice(header..);
        }
    }
    data
}
