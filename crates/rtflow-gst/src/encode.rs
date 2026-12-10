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
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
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
            input: Codec::Jpeg,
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
        if self.input != Codec::Jpeg {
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

/// Decode + encode element (JPEG -> H.264).
pub struct Transcoder {
    name: String,
    config: TranscoderConfig,
    input: mpsc::SyncSender<AccessUnit>,
    output: Mutex<mpsc::Receiver<Result<AccessUnit>>>,
    stop: Arc<AtomicBool>,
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
        let thread_stop = Arc::clone(&stop);
        let thread_config = config.clone();
        let worker = std::thread::Builder::new()
            .name("rtflow-transcoder".into())
            .spawn(move || {
                run_worker(thread_config, input_rx, output_tx, thread_stop);
            })
            .map_err(|error| Error::Media(format!("cannot start transcoder: {error}")))?;

        Ok(Self {
            name: format!("transcoder:{:?}->{:?}", config.input, config.output),
            output: Mutex::new(output_rx),
            input: input_tx,
            config,
            stop,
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
        let wait = Duration::from_millis(u64::from(1_000 / self.config.fps.max(1)) * 2);
        let mut out = Vec::new();
        let rx = self
            .output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Ok(result) = rx.recv_timeout(wait) {
            out.push(result?);
        }
        Ok(out)
    }

    /// Stop the worker and release the pipeline.
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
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
) {
    let resources = match build_pipeline(&config) {
        Ok(resources) => resources,
        Err(error) => {
            let _ = output.send(Err(error));
            return;
        }
    };
    let PipelineResources {
        pipeline,
        appsrc,
        appsink,
    } = resources;
    if pipeline.set_state(gst::State::Playing).is_err() {
        let _ = output.send(Err(Error::Media("transcoder play failed".into())));
        return;
    }

    // Output timestamps follow the encoder's own PTS (derived from the pushed
    // frames, i.e. capture time), not a frame counter: a counter drifts from
    // wall time whenever frames are late or dropped, and players resynchronise
    // by jumping the displayed position.
    let mut base: Option<u64> = None;
    let mut last_ticks: u64 = 0;
    let timeout = gst::ClockTime::from_nseconds(10_000_000);
    while !stop.load(Ordering::Relaxed) {
        // Push at most one input frame per iteration, then drain outputs.
        match input.recv_timeout(Duration::from_millis(10)) {
            Ok(unit) => {
                let mut buffer = gst::Buffer::from_slice(unit.data.clone());
                let pts = gst::ClockTime::from_nseconds(unit.pts.as_nanos() as u64);
                if let Some(buffer) = buffer.get_mut() {
                    buffer.set_pts(Some(pts));
                }
                if appsrc.push_buffer(buffer).is_err() {
                    let _ = output.send(Err(Error::Media("transcoder push failed".into())));
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        while let Some(sample) = appsink.try_pull_sample(timeout) {
            let Some(buffer) = sample.buffer_owned() else {
                continue;
            };
            match buffer_to_bytes(buffer) {
                Ok((data, meta)) => {
                    let raw = meta.pts.map_or(0, |time| time.nseconds());
                    let start = *base.get_or_insert(raw);
                    let mut ticks = (u128::from(raw.saturating_sub(start))
                        * u128::from(VIDEO_CLOCK_RATE)
                        / 1_000_000_000) as u64;
                    if ticks <= last_ticks {
                        ticks = last_ticks.saturating_add(1);
                    }
                    last_ticks = ticks;
                    let pts = Duration::from_nanos(
                        ticks.saturating_mul(1_000_000_000) / u64::from(VIDEO_CLOCK_RATE),
                    );
                    let unit = AccessUnit {
                        nal_offsets: None,
                        track_id: config.track_id,
                        codec: config.output,
                        pts,
                        dts: None,
                        rtp_timestamp: ticks as u32,
                        is_keyframe: meta.is_keyframe,
                        data,
                    };
                    if output.try_send(Ok(unit)).is_err() {
                        // Downstream is behind: dropping the newest keeps the
                        // latency bounded, matching the pipeline's policy.
                    }
                }
                Err(_) => {
                    let _ =
                        output.send(Err(Error::Media("transcoder sample mapping failed".into())));
                    break;
                }
            }
        }
    }
    let _ = pipeline.set_state(gst::State::Null);
}

struct PipelineResources {
    pipeline: gst::Pipeline,
    appsrc: gst_app::AppSrc,
    appsink: gst_app::AppSink,
}

fn make(name: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|error| Error::Media(format!("GStreamer element '{name}': {error}")))
}

fn build_pipeline(config: &TranscoderConfig) -> Result<PipelineResources> {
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

    pipeline
        .add_many([&appsrc, &decode, &convert, &encoder, &parser, &appsink])
        .map_err(|error| Error::Media(format!("transcoder pipeline: {error}")))?;
    gst::Element::link_many([&appsrc, &decode, &convert, &encoder, &parser, &appsink])
        .map_err(|error| Error::Media(format!("transcoder link: {error}")))?;

    Ok(PipelineResources {
        pipeline,
        appsrc: appsrc
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| Error::Media("appsrc downcast failed".into()))?,
        appsink: appsink
            .downcast::<gst_app::AppSink>()
            .map_err(|_| Error::Media("appsink downcast failed".into()))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_jpeg_to_h264() {
        let config = TranscoderConfig::default();
        assert_eq!(config.input, Codec::Jpeg);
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
                output: Codec::Vp8,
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
