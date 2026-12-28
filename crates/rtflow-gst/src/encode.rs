//! Encoding as a pipeline element: decode + encode a compressed frame into
//! another codec without touching the source element.
//!
//! [`Transcoder`] is the encode-only counterpart of `GStreamerSource`: it takes
//! rtflow [`AccessUnit`]s (for example the JPEG frames a camera source pushes)
//! through an `appsrc -> decode -> convert -> encode -> appsink` pipeline and
//! emits H.264 access units that every rtflow output can carry (HLS, FLV,
//! WebRTC, recording).
//!
//! It implements [`rtflow_pipeline::Element`]: `process()` only hands the frame
//! to the encoder worker and drains whatever the encoder finished, so the
//! pipeline never blocks on a slow encoder. Frames still buffered inside the
//! encoder are emitted on the following `process()` calls.

use crate::buffer::buffer_to_bytes;
use futures::future::BoxFuture;
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use rtflow_core::error::{Error, Result};
use rtflow_media::{AccessUnit, Codec, MediaDescription, TrackDescription};
use rtflow_pipeline::{Element, ElementOutput, StateTransition};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// RTP clock for the encoded video.
const VIDEO_CLOCK_RATE: u32 = 90_000;
/// Bounded queue between the pipeline element and the encoder worker.
const INPUT_QUEUE: usize = 8;

/// Frame source and target for a [`Transcoder`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TranscoderConfig {
    /// Input codec (must be JPEG today).
    pub input: Codec,
    /// Output codec (must be H.264 today).
    pub output: Codec,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Frame rate, used for timestamps and the keyframe interval.
    pub fps: u32,
    /// Target bitrate in kbit/s (software encoder).
    pub bitrate_kbps: u32,
    /// Prefer a hardware encoder; falls back to `x264enc`.
    pub hardware: bool,
    /// Track id of the emitted access units.
    pub track_id: u8,
}

impl Default for TranscoderConfig {
    fn default() -> Self {
        Self {
            input: Codec::JPEG,
            output: Codec::H264,
            width: 640,
            height: 480,
            fps: 30,
            bitrate_kbps: 2_000,
            hardware: false,
            track_id: 0,
        }
    }
}

impl TranscoderConfig {
    /// Validate the configuration before building a pipeline.
    pub fn validate(&self) -> Result<()> {
        if self.input != Codec::JPEG {
            return Err(Error::Unsupported(format!(
                "transcoder input {:?} is not supported yet (JPEG only)",
                self.input
            )));
        }
        if self.output != Codec::H264 {
            return Err(Error::Unsupported(format!(
                "transcoder output {:?} is not supported yet (H.264 only)",
                self.output
            )));
        }
        if self.width == 0 || self.height == 0 || self.width > 16_384 || self.height > 16_384 {
            return Err(Error::InvalidConfig(
                "transcoder width/height is out of range".into(),
            ));
        }
        if !(1..=240).contains(&self.fps) {
            return Err(Error::InvalidConfig(
                "transcoder fps must be 1..=240".into(),
            ));
        }
        if !(16..=100_000).contains(&self.bitrate_kbps) {
            return Err(Error::InvalidConfig(
                "transcoder bitrate must be 16..=100000 kbit/s".into(),
            ));
        }
        Ok(())
    }

    /// Mount description for the encoded track.
    pub fn description(&self) -> MediaDescription {
        MediaDescription::new(
            "transcoder",
            vec![TrackDescription::h264_video(
                self.track_id,
                &[],
                &[],
                self.width,
                self.height,
                self.fps,
            )],
        )
    }
}

/// Condvar-based wakeup used to block the worker until input or shutdown.
struct WorkerWake {
    pending: Mutex<bool>,
    cv: Condvar,
}

impl WorkerWake {
    fn new() -> Self {
        Self {
            pending: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    fn notify(&self) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pending = true;
        self.cv.notify_all();
    }

    fn wait(&self, stop: &AtomicBool) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*pending && !stop.load(Ordering::Relaxed) {
            pending = self
                .cv
                .wait(pending)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *pending = false;
    }
}

/// Decode + encode element (JPEG -> H.264).
pub struct Transcoder {
    name: String,
    config: TranscoderConfig,
    input: mpsc::SyncSender<AccessUnit>,
    output: Mutex<mpsc::Receiver<Result<AccessUnit>>>,
    stop: Arc<AtomicBool>,
    wake: Arc<WorkerWake>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Transcoder {
    /// Build the encoding pipeline and start its worker thread.
    ///
    /// Fails when the required GStreamer elements are missing, so a misconfigured
    /// deployment is reported at start-up rather than at the first frame.
    pub fn new(config: TranscoderConfig) -> Result<Self> {
        config.validate()?;
        gst::init().map_err(|error| Error::Media(format!("GStreamer init failed: {error}")))?;
        for element in ["appsrc", "jpegdec", "videoconvert", "appsink"] {
            if gst::ElementFactory::find(element).is_none() {
                return Err(Error::Unsupported(format!(
                    "GStreamer element '{element}' is missing"
                )));
            }
        }
        if !config.hardware && gst::ElementFactory::find("x264enc").is_none() {
            return Err(Error::Unsupported(
                "GStreamer element 'x264enc' is missing".into(),
            ));
        }

        let (input_tx, input_rx) = mpsc::sync_channel(INPUT_QUEUE);
        let (output_tx, output_rx) = mpsc::sync_channel(INPUT_QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(WorkerWake::new());
        let thread_stop = Arc::clone(&stop);
        let thread_wake = Arc::clone(&wake);
        let thread_config = config.clone();
        let worker = std::thread::Builder::new()
            .name("rtflow-transcoder".into())
            .spawn(move || {
                run_worker(thread_config, input_rx, output_tx, thread_stop, thread_wake);
            })
            .map_err(|error| Error::Media(format!("cannot start transcoder: {error}")))?;

        Ok(Self {
            name: format!("transcoder:{:?}->{:?}", config.input, config.output),
            output: Mutex::new(output_rx),
            input: input_tx,
            config,
            stop,
            wake,
            worker: Mutex::new(Some(worker)),
        })
    }

    /// Configuration in use.
    pub fn config(&self) -> &TranscoderConfig {
        &self.config
    }

    /// Mount description for the encoded track.
    pub fn description(&self) -> MediaDescription {
        self.config.description()
    }

    /// Blocking helper for non-pipeline users: feed one frame and collect every
    /// access unit the encoder produces (waiting up to two frame intervals).
    pub fn encode(&self, unit: AccessUnit) -> Result<Vec<AccessUnit>> {
        self.input
            .try_send(unit)
            .map_err(|_| Error::Limit("transcoder input queue"))?;
        self.wake.notify();
        let wait_ms = u64::from(1_000u32.checked_div(self.config.fps.max(1)).unwrap_or(0))
            .checked_mul(2)
            .unwrap_or_default();
        let wait = Duration::from_millis(wait_ms);
        let mut out = Vec::new();
        // Poll without holding the output lock across the wait: locking
        // only per attempt lets pipeline `process()` calls drain encoder
        // output in between instead of starving behind this blocking helper.
        let mut last_received = Instant::now();
        loop {
            let next = {
                let rx = self
                    .output
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                rx.try_recv()
            };
            match next {
                Ok(result) => {
                    out.push(result?);
                    last_received = Instant::now();
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if last_received.elapsed() >= wait {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        Ok(out)
    }

    /// Stop the worker and release the pipeline.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.notify();
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = worker.join();
        }
    }
}

impl Drop for Transcoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wake.notify();
    }
}

impl Element for Transcoder {
    fn name(&self) -> &str {
        &self.name
    }

    fn change_state<'a>(&'a self, transition: StateTransition) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if transition.to == rtflow_pipeline::PipelineState::Stopped {
                self.stop.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
    }

    fn process<'a>(&'a self, input: AccessUnit) -> BoxFuture<'a, Result<ElementOutput>> {
        Box::pin(async move {
            // Non-blocking hand-off: a full encoder queue drops the frame, which
            // is the right trade-off for a live stream (the alternative would
            // stall the whole pipeline).
            if self.input.try_send(input).is_err() {
                return Ok(ElementOutput::Drop);
            }
            self.wake.notify();
            let mut units = Vec::new();
            {
                let rx = self
                    .output
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                while let Ok(result) = rx.try_recv() {
                    units.push(result?);
                }
            }
            Ok(match units.len() {
                0 => ElementOutput::Drop,
                1 => ElementOutput::One(units.remove(0)),
                _ => ElementOutput::Many(units),
            })
        })
    }
}

fn run_worker(
    config: TranscoderConfig,
    input: mpsc::Receiver<AccessUnit>,
    output: mpsc::SyncSender<Result<AccessUnit>>,
    stop: Arc<AtomicBool>,
    wake: Arc<WorkerWake>,
) {
    let output_state = Arc::new(Mutex::new((None::<u64>, 0u64)));
    let resources = match build_pipeline(&config, output.clone(), output_state) {
        Ok(resources) => resources,
        Err(error) => {
            let _ = output.send(Err(error));
            return;
        }
    };
    let PipelineResources { pipeline, appsrc } = resources;
    if pipeline.set_state(gst::State::Playing).is_err() {
        let _ = output.send(Err(Error::Media("transcoder play failed".into())));
        return;
    }

    // Block until an input frame arrives or shutdown is requested. Output is
    // delivered by the appsink callback directly into `output`, so the worker
    // has no idle poll/try_pull loop.
    while !stop.load(Ordering::Relaxed) {
        let unit = match input.try_recv() {
            Ok(unit) => unit,
            Err(mpsc::TryRecvError::Empty) => {
                wake.wait(&stop);
                continue;
            }
            Err(mpsc::TryRecvError::Disconnected) => break,
        };
        let mut buffer = gst::Buffer::from_slice(unit.data);
        let pts = gst::ClockTime::from_nseconds(unit.pts.as_nanos() as u64);
        if let Some(buffer) = buffer.get_mut() {
            buffer.set_pts(Some(pts));
        }
        if appsrc.push_buffer(buffer).is_err() {
            let _ = output.try_send(Err(Error::Media("transcoder push failed".into())));
            break;
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
}

struct PipelineResources {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
}

/// Map an encoder output PTS (nanoseconds, or 0 when GStreamer gives none)
/// into the monotonic 90 kHz RTP timeline shared by the transcoder output.
fn map_output_pts(state: &mut (Option<u64>, u64), raw: u64) -> (Duration, u64) {
    let start = *state.0.get_or_insert(raw);
    let mut ticks = (u128::from(raw.saturating_sub(start))
        .checked_mul(u128::from(VIDEO_CLOCK_RATE))
        .and_then(|v| v.checked_div(1_000_000_000))
        .unwrap_or(0)) as u64;
    if ticks <= state.1 {
        ticks = state.1.saturating_add(1);
    }
    state.1 = ticks;
    let pts = Duration::from_nanos(
        ticks
            .saturating_mul(1_000_000_000)
            .checked_div(u64::from(VIDEO_CLOCK_RATE))
            .unwrap_or(0),
    );
    (pts, ticks)
}

fn make(name: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|error| Error::Media(format!("GStreamer element '{name}': {error}")))
}

fn build_pipeline(
    config: &TranscoderConfig,
    output: mpsc::SyncSender<Result<AccessUnit>>,
    output_state: Arc<Mutex<(Option<u64>, u64)>>,
) -> Result<PipelineResources> {
    let pipeline = gst::Pipeline::new();
    let appsrc = make("appsrc")?;
    appsrc.set_property("is-live", true);
    appsrc.set_property("format", gst::Format::Time);
    appsrc.set_property("stream-type", gst_app::AppStreamType::Stream);
    appsrc.set_property(
        "caps",
        gst::Caps::builder("image/jpeg")
            .field("width", config.width as i32)
            .field("height", config.height as i32)
            .field("framerate", gst::Fraction::new(config.fps as i32, 1))
            .build(),
    );

    let decode = make("jpegdec")?;
    let convert = make("videoconvert")?;
    let encoder = if config.hardware {
        make("vaapih264enc")
            .or_else(|_| make("v4l2h264enc"))
            .or_else(|_| {
                make("x264enc").inspect(|encoder| {
                    encoder.set_property("bitrate", config.bitrate_kbps);
                })
            })?
    } else {
        let encoder = make("x264enc")?;
        encoder.set_property("bitrate", config.bitrate_kbps);
        encoder
    };
    if encoder.find_property("tune").is_some() {
        encoder.set_property_from_str("tune", "zerolatency");
    }
    if encoder.find_property("key-int-max").is_some() {
        encoder.set_property("key-int-max", config.fps.saturating_mul(2).max(1));
    }
    let parser = make("h264parse")?;
    parser.set_property("config-interval", -1);
    let appsink = make("appsink")?;
    appsink.set_property("sync", false);
    appsink.set_property(
        "caps",
        gst::Caps::builder("video/x-h264")
            .field("stream-format", "byte-stream")
            .field("alignment", "au")
            .build(),
    );
    let appsink = appsink
        .downcast::<gst_app::AppSink>()
        .map_err(|_| Error::Media("appsink downcast failed".into()))?;
    let config_cb = config.clone();
    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Error)?;
                let Some(buffer) = sample.buffer_owned() else {
                    return Err(gst::FlowError::Error);
                };
                let (data, meta) = match buffer_to_bytes(buffer) {
                    Ok(value) => value,
                    Err(_) => {
                        let _ = output
                            .try_send(Err(Error::Media("transcoder sample mapping failed".into())));
                        return Err(gst::FlowError::Error);
                    }
                };
                // Output timestamps follow the encoder's own PTS (derived from
                // the pushed frames), not a frame counter: a counter drifts from
                // wall time whenever frames are late or dropped.
                let raw = meta.pts.map_or(0, |time| time.nseconds());
                let (pts, ticks) = {
                    let mut state = output_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    map_output_pts(&mut state, raw)
                };
                let unit = AccessUnit {
                    nal_offsets: None,
                    track_id: config_cb.track_id,
                    codec: config_cb.output,
                    pts,
                    dts: None,
                    rtp_timestamp: ticks as u32,
                    is_keyframe: meta.is_keyframe,
                    data,
                };
                // Downstream is behind: dropping the newest keeps latency bounded.
                let _ = output.try_send(Ok(unit));
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    let appsink_element: gst::Element = appsink.clone().upcast();
    pipeline
        .add_many([
            &appsrc,
            &decode,
            &convert,
            &encoder,
            &parser,
            &appsink_element,
        ])
        .map_err(|error| Error::Media(format!("transcoder pipeline: {error}")))?;
    gst::Element::link_many([
        &appsrc,
        &decode,
        &convert,
        &encoder,
        &parser,
        &appsink_element,
    ])
    .map_err(|error| Error::Media(format!("transcoder link: {error}")))?;

    Ok(PipelineResources {
        pipeline,
        appsrc: appsrc
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| Error::Media("appsrc downcast failed".into()))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_pts_outputs_still_advance_the_rtp_timeline() {
        let mut state = (None, 0);
        let (pts_a, ticks_a) = map_output_pts(&mut state, 0);
        let (pts_b, ticks_b) = map_output_pts(&mut state, 0);
        assert_eq!((ticks_a, ticks_b), (1, 2));
        assert!(pts_b > pts_a, "PTS must be strictly increasing");
    }

    #[test]
    fn encoder_pts_drives_monotonic_90khz_ticks() {
        let mut state = (None, 0);
        let (_, first) = map_output_pts(&mut state, 1_000_000_000);
        let (_, second) = map_output_pts(&mut state, 1_040_000_000);
        // The first sample is nudged from 0 to 1 by the monotonic guard; the
        // second advances by exactly 40 ms at 90 kHz.
        assert_eq!(first, 1);
        assert_eq!(second, 3_600);
        // A late/duplicate timestamp is nudged forward instead of going back.
        let (_, late) = map_output_pts(&mut state, 1_020_000_000);
        assert_eq!(late, 3_601);
    }

    #[test]
    fn defaults_are_jpeg_to_h264() {
        let config = TranscoderConfig::default();
        assert_eq!(config.input, Codec::JPEG);
        assert_eq!(config.output, Codec::H264);
        config.validate().expect("default is valid");
        let description = config.description();
        assert_eq!(description.tracks[0].codec, Codec::H264);
        assert_eq!(description.tracks[0].clock_rate, 90_000);
    }

    #[test]
    fn rejects_unsupported_directions_and_ranges() {
        assert!(
            TranscoderConfig {
                input: Codec::H264,
                ..TranscoderConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            TranscoderConfig {
                output: Codec::VP8,
                ..TranscoderConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            TranscoderConfig {
                width: 0,
                ..TranscoderConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            TranscoderConfig {
                fps: 0,
                ..TranscoderConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            TranscoderConfig {
                bitrate_kbps: 0,
                ..TranscoderConfig::default()
            }
            .validate()
            .is_err()
        );
    }
}
