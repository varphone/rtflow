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
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

/// Set up an AppSink callback for push mode.
///
/// Each new sample is zero-copy converted and pushed to the publisher.
pub fn setup_push_callback(
    appsink: &gst_app::AppSink,
    publisher: Arc<LocalPublisher>,
    track_id: u8,
    codec: Codec,
    clock_rate: u32,
    origin: Arc<OnceLock<Instant>>,
) {
    // Timestamps follow the *capture* clock (the buffer PTS) instead of a frame
    // counter: a UVC camera does not always deliver the nominal 30 fps (auto
    // exposure, USB bandwidth), and counting frames at 1/30 s made the stream
    // clock run slower than wall time — players then resynchronise and the
    // displayed position jumps back and forth. Each track is normalised to its
    // own first PTS, which is safe because both pipelines start together, and
    // is forced to be strictly increasing because capture PTS can repeat
    // (msec-granularity drivers) which receivers discard as duplicates.
    let base = Arc::new(AtomicU64::new(u64::MAX));
    let last_ticks = Arc::new(AtomicU64::new(0));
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

                // Buffers without a PTS (some sources omit it) fall back to the
                // arrival instant on the shared mount origin.
                let arrival = *origin.get_or_init(Instant::now);
                let raw = meta.pts.map_or_else(
                    || arrival.elapsed().as_nanos() as u64,
                    |time| time.nseconds(),
                );
                let mut start = base.load(Ordering::Relaxed);
                if start == u64::MAX {
                    base.store(raw, Ordering::Relaxed);
                    start = raw;
                }
                let mut ticks = (u128::from(raw.saturating_sub(start)) * u128::from(clock_rate)
                    / 1_000_000_000) as u64;
                let previous = last_ticks.load(Ordering::Relaxed);
                if ticks <= previous {
                    // Capture PTS repeated (msec-granularity drivers) or went
                    // backwards. Small steps are nudged by one tick; a large
                    // backwards jump (device reset) rebases the origin so the
                    // timeline keeps advancing instead of freezing.
                    if ticks.saturating_add(u64::from(clock_rate)) < previous {
                        let offset_ns =
                            previous.saturating_mul(1_000_000_000) / u64::from(clock_rate);
                        base.store(raw.saturating_sub(offset_ns), Ordering::Relaxed);
                    }
                    ticks = previous.saturating_add(1);
                }
                last_ticks.store(ticks, Ordering::Relaxed);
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
