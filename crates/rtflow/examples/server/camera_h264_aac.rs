//! Stream a local camera and microphone as H.264 + AAC over RTSP.
//!
//! The camera is captured with `v4l2src` (640x480@30 by default), decoded if
//! it delivers MJPEG, and encoded with the first available H.264 encoder
//! (hardware first, `x264enc` as the fallback). The microphone is captured
//! with `alsasrc` and encoded to AAC with `avenc_aac`. Both tracks share one
//! mount, so a single RTSP URL carries audio and video — and the same mount
//! can be served to HLS/FLV/WebRTC.
//!
//! ```bash
//! cargo run -p rtflow --example camera_h264_aac --features "gstreamer,server,logging" -- \
//!     --mic-device plughw:3,0
//! ```
//!
//! Play with `ffplay rtsp://127.0.0.1:8544/cam` or `vlc`; verify with
//! `ffprobe -show_streams` (expect `h264` and `aac`).

use clap::Parser;
use rtflow::protocols::gst::{
    AudioSourceConfig, EncoderConfig, GstPipelineBuilder, VideoSourceConfig,
};
use rtflow::{MountConfig, RtspServer, ServerConfig};
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(about = "Publish camera+microphone as H.264/AAC over RTSP with GStreamer")]
struct Args {
    /// V4L2 device node.
    #[arg(long, default_value = "/dev/video0")]
    device: String,
    /// Capture width.
    #[arg(long, default_value_t = 640)]
    width: u32,
    /// Capture height.
    #[arg(long, default_value_t = 480)]
    height: u32,
    /// Capture frame rate.
    #[arg(long, default_value_t = 30)]
    fps: u32,
    /// H.264 bitrate in kbit/s.
    #[arg(long, default_value_t = 2000)]
    bitrate: u32,
    /// Keyframe interval in frames. Bounds the start-up latency, because a
    /// player can only begin decoding at an IDR: 15 at 30 fps means at most
    /// 0.5 s behind live, 30 means 1 s. Costs a little bitrate.
    #[arg(long, default_value_t = 15)]
    gop: u32,
    /// Prefer a hardware H.264 encoder (v4l2/vaapi/nvenc). Off by default: a
    /// VA-API device that cannot import the capture buffers fails the pipeline,
    /// so software x264 is the predictable default.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    hardware: bool,
    /// ALSA capture device for the microphone.
    #[arg(long, default_value = "default")]
    mic_device: String,
    /// Microphone / AAC sample rate (e.g. 48000, 44100, 32000, 16000, 8000).
    #[arg(long, default_value_t = 48_000)]
    mic_rate: u32,
    /// Microphone channels.
    #[arg(long, default_value_t = 1)]
    mic_channels: u32,
    /// Startup replay window in milliseconds. 0 starts at the forced keyframe
    /// instead of replaying cached frames: lowest latency, but the player needs
    /// the encoder to honour a keyframe request.
    #[arg(long, default_value_t = 0)]
    startup_window_ms: u64,
    /// RTSP listen address.
    #[arg(long, default_value = "0.0.0.0:8544")]
    listen: String,
    /// Mount path (without the leading slash).
    #[arg(long, default_value = "cam")]
    mount: String,
    /// Stop after this many seconds; zero runs until Ctrl-C.
    #[arg(long, default_value_t = 0)]
    duration: u64,
}

#[tokio::main]
async fn main() -> rtflow::Result<()> {
    rtflow::logging::init();
    let args = Args::parse();

    if args.gop != 0 && !(1..=600).contains(&args.gop) {
        return Err(rtflow::Error::InvalidConfig(
            "gop must be 1..=600 frames (0 = one second)".into(),
        ));
    }
    if !(8_000..=96_000).contains(&args.mic_rate) {
        return Err(rtflow::Error::InvalidConfig(format!(
            "microphone sample rate {} is out of range (8000..=96000)",
            args.mic_rate
        )));
    }
    if !(1..=2).contains(&args.mic_channels) {
        return Err(rtflow::Error::InvalidConfig(
            "microphone channels must be 1 or 2".into(),
        ));
    }

    let listen = args.listen.parse().map_err(|error| {
        rtflow::Error::InvalidConfig(format!("invalid listen address {}: {error}", args.listen))
    })?;
    let server = RtspServer::bind(ServerConfig::new(listen)).await?;

    let source = GstPipelineBuilder::new()
        .video(VideoSourceConfig {
            device: args.device.clone(),
            width: args.width,
            height: args.height,
            framerate: args.fps,
        })
        .video_encoder(EncoderConfig {
            codec: rtflow::Codec::H264,
            bitrate: Some(args.bitrate),
            hardware: args.hardware,
        })
        .audio(AudioSourceConfig {
            device: args.mic_device.clone(),
            sample_rate: args.mic_rate,
            channels: args.mic_channels,
        })
        .audio_encoder(EncoderConfig::aac())
        .gop(args.gop)
        .build()?;

    let description = source.build_media_description();
    for track in &description.tracks {
        println!(
            "track {}: {:?} {:?} {} Hz",
            track.id, track.kind, track.codec, track.clock_rate
        );
    }

    let mount_path = format!("/{}", args.mount.trim_matches('/'));
    let handle = server
        .register_mount(
            mount_path.as_str(),
            MountConfig::Local {
                description: source.build_media_description(),
            },
        )
        .await?;
    // The server requests a keyframe on every PLAY, so a player starts at the
    // live edge instead of waiting for the next scheduled IDR.
    handle.set_startup_window(Duration::from_millis(args.startup_window_ms));
    let playback = source.play(handle.publisher()?)?;

    println!(
        "RTSP: rtsp://<host>{mount_path}  (H.264 + AAC, gop {} frames, startup window {} ms)",
        args.gop, args.startup_window_ms
    );
    println!("press Ctrl-C to stop");

    if args.duration == 0 {
        tokio::signal::ctrl_c().await?;
    } else {
        tokio::time::sleep(Duration::from_secs(args.duration)).await;
    }
    playback.stop();
    server.shutdown().await
}
