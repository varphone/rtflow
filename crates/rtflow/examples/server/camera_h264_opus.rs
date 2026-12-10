//! Stream a local camera and microphone as H.264 + Opus over RTSP.
//!
//! Same capture path as `camera_h264_aac`, but the microphone is encoded to
//! Opus (RFC 7587) instead of AAC. Opus is what WebRTC expects, so this is the
//! configuration to use when the same mount is also served to
//! `/whep`/`/whip`: a single publish feeds RTSP, HLS, FLV and WebRTC without a
//! transcode step.
//!
//! ```bash
//! cargo run -p rtflow --example camera_h264_opus --features "gstreamer,server,logging" -- \
//!     --mic-device plughw:3,0
//! ```
//!
//! Play with `ffplay rtsp://127.0.0.1:8545/cam` or `vlc`; verify with
//! `ffprobe -show_streams` (expect `h264` and `opus`).

use clap::Parser;
use rtflow::protocols::gst::{
    AudioSourceConfig, EncoderConfig, GstPipelineBuilder, VideoSourceConfig,
};
use rtflow::{MountConfig, RtspServer, ServerConfig};
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(about = "Publish camera+microphone as H.264/Opus over RTSP with GStreamer")]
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
    /// Keyframe interval in frames (0 = one second). Bounds start-up latency.
    #[arg(long, default_value_t = 15)]
    gop: u32,
    /// Prefer a hardware H.264 encoder; falls back to x264.
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    hardware: bool,
    /// ALSA capture device for the microphone.
    #[arg(long, default_value = "default")]
    mic_device: String,
    /// Microphone sample rate. Opus only accepts 8000/12000/16000/24000/48000
    /// (its RTP clock is always 48 kHz).
    #[arg(long, default_value_t = 48_000)]
    mic_rate: u32,
    /// Microphone channels (Opus supports 1 or 2).
    #[arg(long, default_value_t = 1)]
    mic_channels: u32,
    /// Opus bitrate in kbit/s; 0 keeps the encoder default (64).
    #[arg(long, default_value_t = 48)]
    audio_bitrate: u32,
    /// Startup replay window in milliseconds (0 = start at the forced keyframe).
    #[arg(long, default_value_t = 0)]
    startup_window_ms: u64,
    /// RTSP listen address.
    #[arg(long, default_value = "0.0.0.0:8545")]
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
    if !matches!(args.mic_rate, 8_000 | 12_000 | 16_000 | 24_000 | 48_000) {
        return Err(rtflow::Error::InvalidConfig(format!(
            "Opus accepts 8000, 12000, 16000, 24000 or 48000 Hz, not {}",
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

    let mut audio_encoder = EncoderConfig::opus();
    if args.audio_bitrate > 0 {
        audio_encoder.bitrate = Some(args.audio_bitrate);
    }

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
        .audio_encoder(audio_encoder)
        .gop(args.gop)
        .build()?;

    let description = source.build_media_description();
    for track in &description.tracks {
        println!(
            "track {}: {:?} {:?} {} Hz pt={} fmtp={:?}",
            track.id, track.kind, track.codec, track.clock_rate, track.payload_type, track.fmtp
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
        "RTSP: rtsp://<host>{mount_path}  (H.264 + Opus, gop {} frames, startup window {} ms)",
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
