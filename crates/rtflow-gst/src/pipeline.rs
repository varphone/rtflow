//! GStreamer pipeline builder for media capture and encoding.

use gstreamer as gst;
use gstreamer::prelude::*;
use rtflow_media::{Codec, MediaKind};

/// Video source configuration.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct VideoSourceConfig {
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub framerate: u32,
}

impl VideoSourceConfig {
    /// Create a video source config for `device` at the given frame size.
    pub fn new(device: String, width: u32, height: u32, framerate: u32) -> Self {
        Self {
            device,
            width,
            height,
            framerate,
        }
    }
}

/// Audio source configuration.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct AudioSourceConfig {
    pub device: String,
    pub sample_rate: u32,
    pub channels: u32,
}

impl AudioSourceConfig {
    /// Create an audio source config for `device` at the given format.
    pub fn new(device: String, sample_rate: u32, channels: u32) -> Self {
        Self {
            device,
            sample_rate,
            channels,
        }
    }
}

/// Encoder configuration.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct EncoderConfig {
    pub codec: Codec,
    pub bitrate: Option<u32>,
    pub hardware: bool,
}

impl EncoderConfig {
    /// Create an encoder config for `codec` (None bitrate = encoder default).
    pub fn new(codec: Codec, bitrate: Option<u32>, hardware: bool) -> Self {
        Self {
            codec,
            bitrate,
            hardware,
        }
    }

    pub fn h264_hardware() -> Self {
        Self {
            codec: Codec::H264,
            bitrate: None,
            hardware: true,
        }
    }
    pub fn h264_software(bitrate: u32) -> Self {
        Self {
            codec: Codec::H264,
            bitrate: Some(bitrate),
            hardware: false,
        }
    }
    pub fn h265_hardware() -> Self {
        Self {
            codec: Codec::H265,
            bitrate: None,
            hardware: true,
        }
    }
    pub fn aac() -> Self {
        Self {
            codec: Codec::Aac,
            bitrate: None,
            hardware: false,
        }
    }
    /// Opus audio (RFC 7587: 48 kHz RTP clock, 20 ms frames).
    pub fn opus() -> Self {
        Self {
            codec: Codec::Opus,
            bitrate: None,
            hardware: false,
        }
    }
}

/// Track information derived from GStreamer caps.
#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub kind: MediaKind,
    pub codec: Codec,
    pub clock_rate: u32,
    pub channels: Option<u8>,
    pub payload_type: u8,
    pub caps: gst::Caps,
}

/// Chain elements returned by pipeline construction.
pub(super) struct ChainElements {
    pub caps: gst::Caps,
    /// The encoder element, when the chain has one: used to force a keyframe
    /// when a new player asks for one.
    pub encoder: Option<gst::Element>,
}

/// Try to create an element, returning None if the factory is not available.
fn try_element(name: &str) -> Option<gst::Element> {
    gst::ElementFactory::make(name).build().ok()
}

/// Build a video capture + encode chain.
pub(super) fn build_video_chain(
    pipeline: &gst::Pipeline,
    config: &VideoSourceConfig,
    enc: &EncoderConfig,
    gop: u32,
) -> Result<ChainElements, PipelineError> {
    // Only H.264 encoding is implemented; claiming a different codec in
    // the SDP while emitting H.264 would produce an undecodable stream.
    if enc.codec != rtflow_media::Codec::H264 {
        return Err(PipelineError(
            "GStreamer video encoder supports H.264 only".into(),
        ));
    }
    let src = gst::ElementFactory::make("v4l2src")
        .property("device", &config.device)
        .build()?;

    let convert = gst::ElementFactory::make("videoconvert").build()?;

    let encoder = if enc.hardware {
        try_element("vpuenc_h264")
            .or_else(|| try_element("v4l2h264enc"))
            .or_else(|| try_element("nvh264enc"))
            .or_else(|| try_element("vaapih264enc"))
            .unwrap_or(tune_x264(gst::ElementFactory::make("x264enc").build()?)?)
    } else {
        tune_x264(
            gst::ElementFactory::make("x264enc")
                .property("bitrate", enc.bitrate.unwrap_or(2000))
                .build()?,
        )?
    };

    // A live stream needs periodic IDRs: with the default `key-int-max=0`
    // (automatic) x264enc only emits one every few seconds, so a late subscriber
    // waits that long for its first decodable frame. One second also bounds the
    // freeze after a player falls behind and has to wait for a keyframe again.
    // GOP length bounds the latency a new subscriber sees: it can only start
    // decoding at an IDR, so the playout position is 0..gop/fps behind live.
    // 0 means the default of one second.
    let gop = if gop == 0 {
        config.framerate.max(1)
    } else {
        gop
    };
    if encoder.find_property("key-int-max").is_some() {
        encoder.set_property("key-int-max", gop.max(1));
    }
    if encoder.find_property("key-int-min").is_some() {
        encoder.set_property("key-int-min", gop.max(1) / 2);
    }

    // Prefer MJPEG from the camera when a JPEG decoder is available: at
    // 640x480@30 raw YUYV needs ~18 MB/s of USB bandwidth (and UVC cameras
    // often fall back to ~2/3 of the requested rate), while the same stream
    // as MJPEG is a few MB/s.
    let jpegdec = gst::ElementFactory::find("jpegdec").map(|_| {
        gst::ElementFactory::make("jpegdec")
            .build()
            .expect("jpegdec factory exists")
    });

    // `h264parse` is required: without it the encoder hands out
    // `stream-format=avc` (length-prefixed) buffers, while rtflow's RTP
    // packetiser expects Annex-B. `config-interval=-1` repeats SPS/PPS before
    // every IDR, so a player can start even when the SDP has no
    // `sprop-parameter-sets`.
    let parser = gst::ElementFactory::make("h264parse")
        .property("config-interval", -1)
        .build()?;

    let sink = gst::ElementFactory::make("appsink")
        .property("name", "video-sink")
        .property("emit-signals", true)
        .property("sync", false)
        .property(
            "caps",
            gst::Caps::builder("video/x-h264")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .build(),
        )
        .build()?;

    let mut elements = vec![
        src.clone(),
        convert.clone(),
        encoder.clone(),
        parser.clone(),
        sink.clone(),
    ];
    if let Some(jpegdec) = &jpegdec {
        elements.push(jpegdec.clone());
    }
    pipeline.add_many(elements.iter())?;

    let caps = gst::Caps::builder("video/x-raw")
        .field("width", config.width as i32)
        .field("height", config.height as i32)
        .field("framerate", gst::Fraction::new(config.framerate as i32, 1))
        .build();

    match &jpegdec {
        Some(jpegdec) => {
            let source_caps = gst::Caps::builder("image/jpeg")
                .field("width", config.width as i32)
                .field("height", config.height as i32)
                .field("framerate", gst::Fraction::new(config.framerate as i32, 1))
                .build();
            src.link_filtered(jpegdec, &source_caps)?;
            jpegdec.link(&convert)?;
        }
        None => {
            src.link_filtered(&convert, &caps)?;
        }
    }
    convert.link(&encoder)?;
    encoder.link(&parser)?;
    parser.link(&sink)?;

    let output_caps = parser
        .static_pad("src")
        .and_then(|pad| pad.current_caps())
        .unwrap_or_else(|| gst::Caps::builder("video/x-h264").build());

    Ok(ChainElements {
        caps: output_caps,
        encoder: Some(encoder),
    })
}

/// Apply the low-latency defaults to an `x264enc` instance.
///
/// `tune` is a flags property, so the string form has to go through
/// `set_property_from_str`; setting it with `property()` panics at runtime.
/// The value is best-effort: older builds may not expose every flag.
fn tune_x264(encoder: gst::Element) -> std::result::Result<gst::Element, PipelineError> {
    if encoder.find_property("tune").is_some() {
        encoder.set_property_from_str("tune", "zerolatency");
    }
    if encoder.find_property("speed-preset").is_some() {
        encoder.set_property_from_str("speed-preset", "ultrafast");
    }
    Ok(encoder)
}

/// Build an audio capture + encode chain.
pub(super) fn build_audio_chain(
    pipeline: &gst::Pipeline,
    config: &AudioSourceConfig,
    enc: &EncoderConfig,
) -> Result<ChainElements, PipelineError> {
    let src = try_element("pulsesrc")
        .or_else(|| try_element("alsasrc"))
        .ok_or_else(|| {
            gstreamer::glib::Error::new(
                gst::CoreError::MissingPlugin,
                "no audio source element available (need pulsesrc or alsasrc)",
            )
        })?;
    // Both pulsesrc and alsasrc take the device as a string property; without
    // it the element picks the system default, which is rarely the camera mic.
    if !config.device.is_empty() {
        src.set_property("device", &config.device);
    }

    let convert = gst::ElementFactory::make("audioconvert").build()?;
    // The encoder input rate is the configured one (`--mic-rate`), so the
    // advertised clock rate and the payload always agree; the ALSA plugin may
    // hand us a different capture rate, which `audioresample` converts.
    let resample = gst::ElementFactory::make("audioresample").build()?;

    let encoder = match enc.codec {
        Codec::Aac => try_element("avenc_aac")
            .or_else(|| try_element("faac"))
            .ok_or_else(|| {
                gstreamer::glib::Error::new(
                    gst::CoreError::MissingPlugin,
                    "no AAC encoder available",
                )
            })?,
        Codec::Opus => try_element("opusenc").ok_or_else(|| {
            gstreamer::glib::Error::new(
                gst::CoreError::MissingPlugin,
                "no Opus encoder available (need gst-plugins-good opusenc)",
            )
        })?,
        Codec::Pcma => gst::ElementFactory::make("alawenc").build()?,
        Codec::Pcmu => gst::ElementFactory::make("mulawenc").build()?,
        _ => {
            return Err(gstreamer::glib::Error::new(
                gst::CoreError::Negotiation,
                &format!("unsupported audio codec: {:?}", enc.codec),
            )
            .into());
        }
    };

    // Optional bitrate (kbit/s) for encoders that take one; Opus defaults to
    // opusenc's own 64 kbit/s when unset.
    if enc.codec == Codec::Opus
        && let Some(kbps) = enc.bitrate
        && encoder.find_property("bitrate").is_some()
    {
        // `opusenc:bitrate` is a signed gint (bits/s).
        let bits = i32::try_from(kbps.saturating_mul(1000)).unwrap_or(i32::MAX);
        encoder.set_property("bitrate", bits);
    }

    // `avenc_aac` emits `audio/mpeg` (ADTS) and no parser in this chain can
    // convert it to raw access units, so the ADTS header is stripped in the
    // appsink callback instead (see app_sink::strip_adts).
    let sink = gst::ElementFactory::make("appsink")
        .property("name", "audio-sink")
        .property("emit-signals", true)
        .property("sync", false)
        .build()?;

    pipeline.add_many([&src, &convert, &resample, &encoder, &sink])?;

    // Opus only accepts 8/12/16/24/48 kHz input, while its RTP clock is
    // always 48 kHz: resample to a supported rate when the configured one is
    // not in that set.
    let encoder_rate = match enc.codec {
        Codec::Opus => match config.sample_rate {
            8_000 | 12_000 | 16_000 | 24_000 | 48_000 => config.sample_rate,
            _ => 48_000,
        },
        _ => config.sample_rate,
    };
    let encoder_caps = gst::Caps::builder("audio/x-raw")
        .field("rate", encoder_rate as i32)
        .field("channels", config.channels as i32)
        .build();

    // The source keeps its native format (a mono USB microphone cannot be
    // forced to 44.1 kHz stereo); audioconvert/audioresample produce exactly
    // what the encoder and the SDP advertise.
    src.link(&convert)?;
    convert.link(&resample)?;
    resample.link_filtered(&encoder, &encoder_caps)?;
    encoder.link(&sink)?;

    let output_caps = encoder
        .static_pad("src")
        .and_then(|pad| pad.current_caps())
        .unwrap_or_else(|| gst::Caps::builder("audio/mpeg").build());

    Ok(ChainElements {
        caps: output_caps,
        encoder: None,
    })
}

/// Error type for pipeline operations.
#[derive(Debug)]
pub struct PipelineError(pub String);

impl std::fmt::Display for PipelineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for PipelineError {}

impl From<gstreamer::glib::Error> for PipelineError {
    fn from(e: gstreamer::glib::Error) -> Self {
        Self(e.to_string())
    }
}

impl From<gstreamer::glib::BoolError> for PipelineError {
    fn from(e: gstreamer::glib::BoolError) -> Self {
        Self(e.to_string())
    }
}

impl From<gst::StateChangeError> for PipelineError {
    fn from(e: gst::StateChangeError) -> Self {
        Self(format!("state change failed: {e:?}"))
    }
}

impl From<PipelineError> for rtflow_core::error::Error {
    fn from(e: PipelineError) -> Self {
        rtflow_core::error::Error::Media(e.0)
    }
}
