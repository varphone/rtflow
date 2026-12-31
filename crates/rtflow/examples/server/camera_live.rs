//! Stream a local camera (and optionally its microphone) over RTSP.
//!
//! Defaults match a typical UVC camera: `/dev/video0`, 640x480, 30 fps, MJPEG.
//! MJPEG is passed through as JPEG/RTP (every frame is a keyframe), so any
//! player that understands RTP/JPEG (VLC, ffmpeg, GStreamer) can watch it with
//! no transcoding. Add `--mic` to publish the camera/USB microphone as G.711
//! on a second track of the same mount.
//!
//! ```bash
//! cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging"
//! cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging" -- --list-formats
//! cargo run -p rtflow --example camera_live --features "capture,rtsp-server,logging" -- \
//!     --mic --mic-device plughw:3,0
//! ```
//!
//! Play: `vlc rtsp://127.0.0.1:8554/cam` or
//! `ffplay -rtsp_transport tcp rtsp://127.0.0.1:8554/cam`.

use clap::Parser;
use rtflow::capture::{
    CameraConfig, CameraFormat, CameraSource, MicrophoneCodec, MicrophoneConfig, MicrophoneSource,
};
use rtflow::{MediaDescription, MountConfig, RtspServer, ServerConfig, TrackDescription};
use std::{path::PathBuf, sync::Arc};

#[derive(Debug, Parser)]
#[command(about = "Publish a local V4L2 camera (and microphone) over RTSP")]
struct Args {
    /// V4L2 device node.
    #[arg(long, default_value = "/dev/video0")]
    device: PathBuf,
    /// Capture width.
    #[arg(long, default_value_t = 640)]
    width: u32,
    /// Capture height.
    #[arg(long, default_value_t = 480)]
    height: u32,
    /// Capture frame rate.
    #[arg(long, default_value_t = 30)]
    fps: u32,
    /// Pixel format: mjpeg (default), nv12, yuyv. Raw formats need an encoder
    /// and are rejected by this example.
    #[arg(long, default_value = "mjpeg")]
    format: String,
    /// Mount path (without the leading slash).
    #[arg(long, default_value = "cam")]
    mount: String,
    /// RTSP listen address.
    #[arg(long, default_value = "0.0.0.0:8554")]
    listen: String,
    /// Print the device formats and the negotiated parameters, then exit.
    #[arg(long)]
    list_formats: bool,
    /// Also capture a microphone into track 1 (G.711).
    #[arg(long)]
    mic: bool,
    /// ALSA capture device.
    #[arg(long, default_value = "default")]
    mic_device: String,
    /// Microphone companding law: alaw (default) or ulaw.
    #[arg(long, default_value = "alaw")]
    mic_codec: String,
}

#[tokio::main]
async fn main() -> rtflow::Result<()> {
    rtflow::logging::init();
    let args = Args::parse();

    let format = CameraFormat::parse(&args.format).ok_or_else(|| {
        rtflow::Error::InvalidConfig(format!(
            "unknown camera format {:?} (use mjpeg, nv12 or yuyv)",
            args.format
        ))
    })?;
    let camera = CameraConfig {
        device: args.device.clone(),
        width: args.width,
        height: args.height,
        fps: args.fps,
        format,
        ..CameraConfig::default()
    };

    if args.list_formats {
        let info = CameraSource::probe(&camera)?;
        println!("device:   {}", info.device.display());
        println!(
            "negotiated: {}x{}@{} {} ({})",
            info.width,
            info.height,
            info.fps,
            info.format.as_str(),
            info.format_description
        );
        println!("stride:   {}", info.stride);
        println!("buffer:   {} bytes", info.frame_bytes);
        println!("formats:");
        for entry in &info.supported {
            println!(
                "  {}  {}  {}",
                String::from_utf8_lossy(&entry.fourcc),
                entry
                    .format
                    .map(|format| format.as_str())
                    .unwrap_or("unsupported"),
                entry.description
            );
        }
        return Ok(());
    }

    if !format.is_compressed() {
        return Err(rtflow::Error::Unsupported(format!(
            "{} is a raw format; pass it through a VideoEncoder with \
             CameraSource::spawn_encoded() instead of this example",
            format.as_str()
        )));
    }

    let mic = if args.mic {
        let codec = match args.mic_codec.to_ascii_lowercase().as_str() {
            "alaw" => MicrophoneCodec::Alaw,
            "ulaw" | "mulaw" => MicrophoneCodec::Ulaw,
            other => {
                return Err(rtflow::Error::InvalidConfig(format!(
                    "unknown microphone codec {other:?} (use alaw or ulaw)"
                )));
            }
        };
        Some(MicrophoneConfig {
            device: args.mic_device.clone(),
            codec,
            track_id: 1,
            ..MicrophoneConfig::default()
        })
    } else {
        None
    };

    let info = CameraSource::probe(&camera)?;
    println!(
        "camera: {}x{}@{} {} ({})",
        info.width,
        info.height,
        info.fps,
        info.format.as_str(),
        info.format_description
    );

    let listen = args.listen.parse().map_err(|error| {
        rtflow::Error::InvalidConfig(format!("invalid listen address {}: {error}", args.listen))
    })?;
    let server = RtspServer::bind(ServerConfig::new(listen)).await?;

    let mut tracks = vec![TrackDescription::jpeg_video(0, info.width, info.height)];
    if let Some(mic) = &mic {
        tracks.push(mic.track());
    }
    let description = MediaDescription::new("camera", tracks);
    let mount_path = format!("/{}", args.mount.trim_matches('/'));
    let mount = server
        .register_mount(
            Arc::from(mount_path.as_str()),
            MountConfig::Local { description },
        )
        .await?;

    // Audio and video share one timestamp origin so their PTS stay aligned.
    let origin = std::time::Instant::now();
    let camera_task = CameraSource::spawn_with_origin(mount.publisher()?, camera, origin)?;
    let mic_task = match &mic {
        Some(config) => Some(MicrophoneSource::spawn_with_origin(
            mount.publisher()?,
            config.clone(),
            origin,
        )?),
        None => None,
    };

    println!("RTSP: rtsp://<host>:8554{mount_path}");
    if mic.is_some() {
        println!("  video: track 0 (JPEG/RTP), audio: track 1 (G.711)");
    }
    println!("press Ctrl-C to stop");

    tokio::signal::ctrl_c().await?;
    if let Some(task) = mic_task {
        task.shutdown();
    }
    camera_task.shutdown();
    server.shutdown().await
}
