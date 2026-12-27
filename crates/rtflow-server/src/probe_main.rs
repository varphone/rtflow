//! `rtflow-probe`: ffprobe-style inspector for media files and RTSP URLs.
//!
//! Files are demuxed through the same FileSource/Demuxer path the server
//! uses for playback and VOD; RTSP URLs get an OPTIONS + DESCRIBE exchange
//! parsed with the shared SDP parser. Output is JSON on stdout.

use bytes::BytesMut;
use clap::Parser;
use rtflow::core::error::{Error, Result};
use rtflow::{FileSource, FileSourceOptions, MediaDescription, MediaKind};
use std::collections::HashMap;
use std::process::ExitCode;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Debug, Parser)]
#[command(
    name = "rtflow-probe",
    version,
    about = "Inspect a media file or RTSP URL as JSON"
)]
struct Args {
    /// Media file path, or rtsp:// URL to probe with OPTIONS+DESCRIBE.
    source: String,
    /// File probe: stop after this many samples in total (0 = unlimited).
    #[arg(long, default_value_t = 0)]
    max_samples: usize,
    /// RTSP probe: per-request timeout in milliseconds.
    #[arg(long, default_value_t = 5000)]
    timeout_ms: u64,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    let timeout = Duration::from_millis(args.timeout_ms.max(1));
    let result = if args.source.starts_with("rtsp://") || args.source.starts_with("rtsps://") {
        probe_rtsp(&args.source, timeout).await
    } else {
        probe_file(&args.source, args.max_samples)
    };
    match result {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("rtflow-probe: {error:?}");
            ExitCode::FAILURE
        }
    }
}

fn track_json(track: &rtflow::TrackDescription) -> serde_json::Value {
    serde_json::json!({
        "id": track.id,
        "kind": match track.kind { MediaKind::Video => "video", MediaKind::Audio => "audio", _ => "unknown" },
        "codec": format!("{:?}", track.codec).to_lowercase(),
        "clock_rate": track.clock_rate,
        "channels": track.channels,
        "width": track.width,
        "height": track.height,
        "frame_rate": track.frame_rate.map(|(n, d)| serde_json::json!([n, d])),
        "extradata_len": track.extradata.len(),
        "fmtp": track.fmtp.as_deref(),
    })
}

fn probe_file(path: &str, max_samples: usize) -> Result<serde_json::Value> {
    let source = FileSource::open(path, FileSourceOptions::default())?;
    let description = source.description().clone();
    let mut demuxer = source.into_demuxer();
    let duration = demuxer.duration();
    let mut counts: HashMap<u8, (usize, Duration, Duration)> = HashMap::new();
    let mut total = 0usize;
    let mut truncated = false;
    while let Some(sample) = demuxer.next_sample()? {
        if max_samples > 0 && total >= max_samples {
            truncated = true;
            break;
        }
        total += 1;
        let entry =
            counts
                .entry(sample.unit.track_id)
                .or_insert((0, sample.unit.pts, sample.unit.pts));
        entry.0 += 1;
        entry.1 = entry.1.min(sample.unit.pts);
        entry.2 = entry.2.max(sample.unit.pts);
    }
    let tracks: Vec<serde_json::Value> = description
        .tracks
        .iter()
        .map(|track| {
            let mut value = track_json(track);
            if let Some((count, first, last)) = counts.get(&track.id) {
                value["samples"] = serde_json::json!(count);
                value["first_pts_ms"] = serde_json::json!(first.as_millis() as u64);
                value["last_pts_ms"] = serde_json::json!(last.as_millis() as u64);
            }
            value
        })
        .collect();
    Ok(serde_json::json!({
        "source": path,
        "kind": "file",
        "duration_ms": duration.map(|d| d.as_millis() as u64),
        "truncated": truncated,
        "tracks": tracks,
    }))
}

async fn probe_rtsp(url: &str, timeout: Duration) -> Result<serde_json::Value> {
    let rest = url
        .strip_prefix("rtsp://")
        .or_else(|| url.strip_prefix("rtsps://"))
        .unwrap_or(url);
    let authority = rest.split('/').next().unwrap_or(rest);
    let host_port = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:8554")
    };
    let mut stream = tokio::time::timeout(timeout, TcpStream::connect(&host_port))
        .await
        .map_err(|_| Error::Rtsp("connect timeout".into()))??;
    let mut buffer = BytesMut::with_capacity(4096);
    let options = rtsp_exchange(
        &mut stream,
        &mut buffer,
        &format!("OPTIONS {url} RTSP/1.0\r\nCSeq: 1\r\n\r\n"),
        timeout,
    )
    .await?;
    let describe = rtsp_exchange(
        &mut stream,
        &mut buffer,
        &format!("DESCRIBE {url} RTSP/1.0\r\nCSeq: 2\r\nAccept: application/sdp\r\n\r\n"),
        timeout,
    )
    .await?;
    let description = if describe.status == 200 {
        rtflow::rtsp::sdp::parse(&describe.body)?
    } else {
        MediaDescription::new("probe", Vec::new())
    };
    Ok(serde_json::json!({
        "source": url,
        "kind": "rtsp",
        "options_status": options.status,
        "public": options.headers.get("public"),
        "server": options.headers.get("server").or_else(|| describe.headers.get("server")),
        "describe_status": describe.status,
        "content_base": describe.headers.get("content-base"),
        "tracks": description.tracks.iter().map(track_json).collect::<Vec<_>>(),
    }))
}

struct Exchange {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn rtsp_exchange(
    stream: &mut TcpStream,
    buffer: &mut BytesMut,
    request: &str,
    timeout: Duration,
) -> Result<Exchange> {
    tokio::time::timeout(timeout, stream.write_all(request.as_bytes()))
        .await
        .map_err(|_| Error::Rtsp("write timeout".into()))??;
    let mut scratch = [0u8; 4096];
    loop {
        if let Some(message) = rtflow::rtsp::parse(buffer, 16 * 1024, 1024 * 1024)? {
            return match message {
                rtflow::rtsp::Message::Response(response) => {
                    let mut headers = HashMap::new();
                    for (k, v) in response.headers {
                        headers.insert(k.to_ascii_lowercase(), v);
                    }
                    Ok(Exchange {
                        status: response.status,
                        headers,
                        body: response.body,
                    })
                }
                rtflow::rtsp::Message::Request(_) => Err(Error::Rtsp("unexpected request".into())),
                _ => Err(Error::Rtsp("unexpected message".into())),
            };
        }
        let read = tokio::time::timeout(timeout, stream.read(&mut scratch))
            .await
            .map_err(|_| Error::Rtsp("read timeout".into()))??;
        if read == 0 {
            return Err(Error::Closed);
        }
        buffer.extend_from_slice(&scratch[..read]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_fixture_file_counts_samples() {
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/h264-aac.mp4"
        );
        let value = probe_file(fixture, 0).unwrap();
        assert_eq!(value["kind"], "file");
        let tracks = value["tracks"].as_array().unwrap();
        assert!(
            tracks
                .iter()
                .any(|t| t["codec"] == "h264" && t["samples"].as_u64().is_some_and(|n| n > 0))
        );
        assert!(
            tracks
                .iter()
                .any(|t| t["codec"] == "aac" && t["samples"].as_u64().is_some_and(|n| n > 0))
        );
    }
}
