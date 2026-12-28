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

/// Where a track's raw timeline comes from. Chosen by its first sample and
/// kept for the lifetime of the callback: a track that starts with real
/// buffer PTS must never jump to an arrival-based epoch later (and vice
/// versa), and a missing PTS must not move its timeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClockDomain {
    Pts,
    Arrival,
}

/// Normalises one track onto the shared mount clock.
///
/// `shared_base` is the raw timestamp of the first sample seen across all
/// tracks of the mount, so audio and video keep their relative offset instead
/// of each starting at zero. A later large backwards jump (device reset /
/// pipeline restart) re-anchors only this track; the other tracks keep the
/// shared base.
pub(crate) struct TrackClock {
    shared_base: Arc<AtomicU64>,
    base: u64,
    initialized: bool,
    domain: Option<ClockDomain>,
    last_ticks: u64,
    last_raw: u64,
    last_arrival_ns: u64,
}

impl TrackClock {
    pub(crate) fn new(shared_base: Arc<AtomicU64>) -> Self {
        Self {
            shared_base,
            base: 0,
            initialized: false,
            domain: None,
            last_ticks: 0,
            last_raw: 0,
            last_arrival_ns: 0,
        }
    }

    /// Feed one sample and return its RTP timestamp in `clock_rate` ticks.
    pub(crate) fn observe(&mut self, pts_ns: Option<u64>, arrival_ns: u64, clock_rate: u32) -> u64 {
        let domain = *self.domain.get_or_insert(if pts_ns.is_some() {
            ClockDomain::Pts
        } else {
            ClockDomain::Arrival
        });
        let raw = match domain {
            ClockDomain::Pts => match pts_ns {
                Some(value) => value,
                // The track started with real PTS; a later buffer without one
                // continues that timeline by the arrival delta instead of
                // mixing in an unrelated arrival epoch.
                None => self
                    .last_raw
                    .saturating_add(arrival_ns.saturating_sub(self.last_arrival_ns)),
            },
            ClockDomain::Arrival => arrival_ns,
        };
        if !self.initialized {
            let shared = self.shared_base.load(Ordering::Acquire);
            let base = if shared == u64::MAX {
                match self.shared_base.compare_exchange(
                    u64::MAX,
                    raw,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => raw,
                    Err(actual) => actual,
                }
            } else {
                shared
            };
            self.base = base;
            self.initialized = true;
        }
        let ticks_for = |base: u64| -> u64 {
            (u128::from(raw.saturating_sub(base))
                .checked_mul(u128::from(clock_rate))
                .and_then(|v| v.checked_div(1_000_000_000))
                .unwrap_or(0)) as u64
        };
        let mut ticks = ticks_for(self.base);
        if ticks <= self.last_ticks {
            // A large backwards jump means the capture clock restarted. Keep
            // this track's timeline moving by shifting only its own base.
            if raw.saturating_add(1_000_000_000) < self.last_raw {
                let previous_ns = (u128::from(self.last_ticks)
                    .checked_mul(1_000_000_000)
                    .and_then(|v| v.checked_div(u128::from(clock_rate)))
                    .unwrap_or(0)) as u64;
                self.base = raw.saturating_sub(previous_ns);
                ticks = ticks_for(self.base);
            }
            if ticks <= self.last_ticks {
                ticks = self.last_ticks.saturating_add(1);
            }
        }
        self.last_ticks = ticks;
        self.last_raw = raw;
        self.last_arrival_ns = arrival_ns;
        ticks
    }
}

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
    let shared_base = Arc::new(AtomicU64::new(u64::MAX));
    setup_push_callback_with_clock(
        appsink,
        publisher,
        track_id,
        codec,
        clock_rate,
        origin,
        shared_base,
    );
}

/// Like [`setup_push_callback`] with an explicit shared base for all tracks of
/// one mount. The first sample (any track) establishes the base.
pub fn setup_push_callback_with_clock(
    appsink: &gst_app::AppSink,
    publisher: Arc<LocalPublisher>,
    track_id: u8,
    codec: Codec,
    clock_rate: u32,
    origin: Arc<OnceLock<Instant>>,
    shared_base: Arc<AtomicU64>,
) {
    // A zero clock rate from a malformed description must not reach the
    // divisions in the sample callback (panicking across FFI aborts).
    let clock_rate = clock_rate.max(1);
    // Each track is normalised onto the shared base above; a common origin and
    // base keep audio/video relative timing, and each track is forced strictly
    // increasing because capture PTS can repeat (msec-granularity drivers).
    let mut clock = TrackClock::new(shared_base);
    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Error)?;
                let buffer = sample.buffer_owned().ok_or(gst::FlowError::Error)?;

                let (data, meta) = buffer_to_bytes(buffer)?;
                // AAC encoders hand out ADTS frames; the RTP packetiser
                // (RFC 3640) writes its own AU header, so drop the ADTS one.
                let data = if codec == Codec::AAC {
                    strip_adts(data)
                } else {
                    data
                };

                // Buffers without a PTS (some sources omit it) fall back to the
                // arrival instant on the shared mount origin.
                let arrival = *origin.get_or_init(Instant::now);
                let arrival_ns = arrival.elapsed().as_nanos() as u64;
                let ticks =
                    clock.observe(meta.pts.map(|time| time.nseconds()), arrival_ns, clock_rate);
                let pts = Duration::from_nanos(
                    ticks
                        .saturating_mul(1_000_000_000)
                        .checked_div(u64::from(clock_rate))
                        .unwrap_or(0),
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
    let first = data.first().copied().unwrap_or(0);
    let second = data.get(1).copied().unwrap_or(0);
    if data.len() >= 7 && first == 0xFF && (second & SYNC_MASK) == SYNC_PATTERN {
        let header = if second & 0x01 == 0 { 9 } else { 7 };
        if data.len() > header {
            return data.slice(header..);
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_base_preserves_audio_video_offset() {
        let base = Arc::new(AtomicU64::new(u64::MAX));
        let mut audio = TrackClock::new(base.clone());
        let mut video = TrackClock::new(base.clone());
        let audio_first = audio.observe(Some(1_000_000_000), 0, 90_000);
        let video_first = video.observe(Some(1_100_000_000), 0, 90_000);
        assert_eq!(audio_first, 1);
        assert_eq!(video_first, 9_000, "video starts 100 ms after audio");
        assert_eq!(
            audio.observe(Some(1_033_000_000), 33_000_000, 90_000),
            2_970
        );
    }

    #[test]
    fn missing_pts_continues_without_mixing_epochs() {
        let base = Arc::new(AtomicU64::new(u64::MAX));
        let mut clock = TrackClock::new(base);
        assert_eq!(clock.observe(Some(5_000_000_000), 0, 90_000), 1);
        // Missing PTS: advance the PTS timeline by the arrival delta (40 ms).
        let ticks = clock.observe(None, 40_000_000, 90_000);
        assert_eq!(ticks, 3_600);
        // The next real PTS continues the same timeline.
        assert_eq!(
            clock.observe(Some(5_080_000_000), 80_000_000, 90_000),
            7_200
        );
    }

    #[test]
    fn arrival_domain_ignores_late_pts() {
        let base = Arc::new(AtomicU64::new(u64::MAX));
        let mut clock = TrackClock::new(base);
        assert_eq!(clock.observe(None, 100_000_000, 48_000), 1);
        // A PTS appearing later must not jump the already arrival-based track.
        let ticks = clock.observe(Some(9_000_000_000), 140_000_000, 48_000);
        assert_eq!(ticks, 1_920, "40 ms at 48 kHz from the shared origin");
    }

    #[test]
    fn large_backwards_jump_reanchors_only_this_track() {
        let base = Arc::new(AtomicU64::new(u64::MAX));
        let mut clock = TrackClock::new(base.clone());
        assert_eq!(clock.observe(Some(10_000_000_000), 0, 90_000), 1);
        let before = clock.observe(Some(10_100_000_000), 100_000_000, 90_000);
        assert_eq!(before, 9_000);
        // Device reset: PTS jumps back by an hour; the timeline still advances.
        let after = clock.observe(Some(6_400_000_000), 200_000_000, 90_000);
        assert!(after > before, "{after} must be monotonic after re-anchor");
    }
}
