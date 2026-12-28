//! Transcode supervisor (v1): external ffmpeg workers turn one
//! source mount into per-height rendition mounts. Input is pulled
//! from this same server over RTSP loopback and each rendition is
//! published back over RTSP, so transcoded outputs behave like any
//! other Publisher mount. Requires an ffmpeg binary with libx264
//! and RTSP dynamic publishers enabled. Adaptive switching across
//! renditions (HLS multivariant aggregation) is not included;
//! each rendition is an independent mount.

use crate::config::{Config, TranscodeRendition, TranscodeSource};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

/// Spawn one reconnecting ffmpeg worker per configured rendition.
pub fn spawn(
    config: &Arc<Config>,
    cancel: CancellationToken,
    tasks: &mut Vec<tokio::task::JoinHandle<()>>,
) {
    if config.transcode.is_empty() {
        return;
    }
    if !config.rtsp.enabled {
        tracing::warn!("transcode configured but RTSP is disabled; loopback input unavailable");
        return;
    }
    let port = config.rtsp.listen.port();
    for source in &config.transcode {
        for rendition in &source.renditions {
            let source = source.clone();
            let rendition = *rendition;
            let cancel = cancel.clone();
            tasks.push(tokio::spawn(async move {
                run_worker(source, rendition, port, cancel).await;
            }));
        }
    }
}

fn output_mount(source: &TranscodeSource, rendition: &TranscodeRendition) -> String {
    format!("/transcoded/{}/{}p", source.name, rendition.height)
}

fn ffmpeg_args(
    source: &TranscodeSource,
    rendition: &TranscodeRendition,
    rtsp_port: u16,
) -> Vec<String> {
    let input = format!("rtsp://127.0.0.1:{rtsp_port}{}", source.source);
    let output = format!(
        "rtsp://127.0.0.1:{rtsp_port}{}",
        output_mount(source, rendition)
    );
    let audio_bitrate = rendition.audio_bitrate_kbps.unwrap_or(128);
    vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "warning".to_string(),
        "-rtsp_transport".to_string(),
        "tcp".to_string(),
        "-i".to_string(),
        input,
        "-vf".to_string(),
        format!("scale=-2:{}", rendition.height),
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "veryfast".to_string(),
        "-b:v".to_string(),
        format!("{}k", rendition.video_bitrate_kbps),
        "-c:a".to_string(),
        "aac".to_string(),
        "-b:a".to_string(),
        format!("{audio_bitrate}k"),
        "-f".to_string(),
        "rtsp".to_string(),
        "-rtsp_transport".to_string(),
        "tcp".to_string(),
        output,
    ]
}

async fn run_worker(
    source: TranscodeSource,
    rendition: TranscodeRendition,
    rtsp_port: u16,
    cancel: CancellationToken,
) {
    let program = source
        .ffmpeg
        .clone()
        .unwrap_or_else(|| "ffmpeg".to_string());
    let mut backoff = Duration::from_secs(1);
    loop {
        if cancel.is_cancelled() {
            return;
        }
        let args = ffmpeg_args(&source, &rendition, rtsp_port);
        tracing::info!(
            program = %program,
            source = %source.source,
            output = %output_mount(&source, &rendition),
            height = rendition.height,
            "transcode worker starting"
        );
        let spawned = Command::new(&program)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn();
        match spawned {
            Err(error) => {
                tracing::error!(
                    %error,
                    program = %program,
                    "transcode worker: cannot spawn ffmpeg (installed with libx264?)"
                );
                return;
            }
            Ok(mut child) => {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = child.kill().await;
                        return;
                    }
                    status = child.wait() => {
                        tracing::warn!(
                            ?status,
                            source = %source.source,
                            height = rendition.height,
                            "transcode worker exited; restarting after backoff"
                        );
                    }
                }
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = backoff
            .checked_mul(2)
            .unwrap_or(Duration::from_secs(30))
            .min(Duration::from_secs(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_args_build_loopback_pipeline() {
        let source = TranscodeSource {
            name: "cam1".to_string(),
            source: "/live/camera1".to_string(),
            ffmpeg: None,
            renditions: Vec::new(),
        };
        let rendition = TranscodeRendition {
            height: 720,
            video_bitrate_kbps: 2500,
            audio_bitrate_kbps: None,
        };
        let args = ffmpeg_args(&source, &rendition, 28554);
        assert!(
            args.iter()
                .any(|arg| arg == "rtsp://127.0.0.1:28554/live/camera1")
        );
        assert!(args.iter().any(|arg| arg == "scale=-2:720"));
        assert!(args.iter().any(|arg| arg == "2500k"));
        assert!(args.iter().any(|arg| arg == "128k"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("rtsp://127.0.0.1:28554/transcoded/cam1/720p")
        );
        assert_eq!(output_mount(&source, &rendition), "/transcoded/cam1/720p");
    }
}
