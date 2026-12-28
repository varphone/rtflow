#![cfg(all(feature = "webrtc", feature = "http-server", feature = "rtsp-server"))]

//! Opt-in live WHEP latency/throughput probe against a running server and a
//! real camera (or any RTSP upstream).
//!
//! ```bash
//! WHEP_URL=http://127.0.0.1:8080/whep/cameras/front \
//! RTSP_DIRECT=rtsp://admin:pass@192.168.5.136/Streaming/Channels/101 \
//! cargo test -p rtflow --features webrtc --test protocols whep_latency -- --ignored --nocapture
//! ```
//!
//! Measured: signaling+ICE+DTLS+first-IDR start latency, steady-state frame
//! rate/bitrate, delay variation (arrival vs. RTP stream time) and gaps. The
//! optional RTSP_DIRECT baseline measures the camera/network jitter without the
//! WebRTC path.

use std::time::{Duration, Instant};

use rtflow::client::whep::{WhepClient, WhepClientOptions};
use rtflow::client::{ClientOptions, RtspClient, UpstreamTransport};
use rtflow::rtsp::auth::Credentials;

struct Sample {
    at: Instant,
    pts: Duration,
    bytes: usize,
    keyframe: bool,
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn env_seconds(name: &str, default: u64) -> Duration {
    Duration::from_secs(
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default),
    )
}

fn summarize(label: &str, samples: &[Sample]) {
    if samples.len() < 2 {
        eprintln!("{label}: not enough samples ({})", samples.len());
        return;
    }
    let first_at = samples[0].at;
    let first_pts = samples[0].pts;
    let mut delays = Vec::with_capacity(samples.len());
    let mut bytes = 0usize;
    let mut keyframes = 0usize;
    let mut max_gap = Duration::ZERO;
    for (index, sample) in samples.iter().enumerate() {
        let arrival = sample.at.saturating_duration_since(first_at);
        let stream = sample.pts.saturating_sub(first_pts);
        delays.push(arrival.as_secs_f64() - stream.as_secs_f64());
        bytes += sample.bytes;
        if sample.keyframe {
            keyframes += 1;
        }
        if index > 0 {
            let gap = sample.at.saturating_duration_since(samples[index - 1].at);
            if gap > max_gap {
                max_gap = gap;
            }
        }
    }
    let span = samples
        .last()
        .expect("samples")
        .at
        .saturating_duration_since(first_at)
        .as_secs_f64();
    let fps = (samples.len() - 1) as f64 / span.max(1e-6);
    let mbps = bytes as f64 * 8.0 / span.max(1e-6) / 1_000_000.0;
    let jitter: f64 = delays
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .sum::<f64>()
        / (delays.len() - 1) as f64;
    let min_delay = delays.iter().cloned().fold(f64::INFINITY, f64::min);
    let max_delay = delays.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let drift = delays.last().copied().unwrap_or(0.0) - delays[0];
    eprintln!(
        "{label}: {} frames in {span:.1}s -> {fps:.1} fps, {mbps:.2} Mbit/s, {keyframes} keyframes",
        samples.len()
    );
    eprintln!(
        "{label}: delay-vs-stream min {:.1} ms, max {:.1} ms, jitter {:.2} ms, drift {:+.1} ms, max gap {:.1} ms",
        min_delay * 1000.0,
        max_delay * 1000.0,
        jitter * 1000.0,
        drift * 1000.0,
        max_gap.as_secs_f64() * 1000.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn whep_live_latency_and_throughput() {
    let url = std::env::var("WHEP_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:8080/whep/cameras/front".to_string());
    let runs = env_usize("WHEP_RUNS", 3);
    let seconds = env_seconds("WHEP_SECONDS", 20);

    let mut starts = Vec::new();
    for run in 0..runs {
        let begin = Instant::now();
        let mut session = WhepClient::connect(url.clone(), WhepClientOptions::default())
            .await
            .expect("WHEP connect");
        let first = session
            .next_timeout(Duration::from_secs(15))
            .await
            .expect("next")
            .expect("first access unit");
        let first_frame = begin.elapsed();
        // A browser cannot decode until the next IDR, so the first keyframe is
        // the latency that matters for a join.
        let mut first_keyframe = None;
        let keyframe_deadline = begin + Duration::from_secs(6);
        while first_keyframe.is_none() && Instant::now() < keyframe_deadline {
            match session.next_timeout(Duration::from_secs(2)).await {
                Ok(Some(unit)) => {
                    if std::env::var("WHEP_TRACE").is_ok() {
                        eprintln!(
                            "  unit pts={:?} keyframe={} bytes={}",
                            unit.pts,
                            unit.is_keyframe,
                            unit.data.len()
                        );
                    }
                    if unit.is_keyframe {
                        first_keyframe = Some(begin.elapsed());
                    }
                }
                Ok(None) => continue,
                Err(_) => break,
            }
        }
        eprintln!(
            "run {run}: connect + first frame {first_frame:?}, first keyframe {:?} (pts {:?})",
            first_keyframe, first.pts
        );
        starts.push(first_frame);
        session.close().await.ok();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if !starts.is_empty() {
        let min = starts.iter().min().expect("min");
        let max = starts.iter().max().expect("max");
        let mean = starts.iter().sum::<Duration>() / starts.len() as u32;
        eprintln!("start latency: min {min:?}, mean {mean:?}, max {max:?}");
    }

    let samples = steady_state(url.clone(), seconds, "WHEP".to_string()).await;
    summarize("WHEP", &samples);

    // Optional baseline: pull the camera directly over RTSP so the camera and
    // network jitter can be separated from the WHEP path.
    if let Ok(rtsp_url) = std::env::var("RTSP_DIRECT") {
        let transport = match std::env::var("RTSP_TRANSPORT").as_deref() {
            Ok("tcp") => UpstreamTransport::TcpInterleaved,
            Ok("udp") => UpstreamTransport::Udp,
            _ => UpstreamTransport::Auto,
        };
        // Credentials come from the URL userinfo (the client does not extract
        // them itself when they are passed as a plain string).
        let mut parsed = url::Url::parse(&rtsp_url).expect("RTSP URL");
        let username = parsed.username().to_string();
        let password = parsed.password().unwrap_or_default().to_string();
        parsed.set_username("").ok();
        parsed.set_password(None).ok();
        let options = ClientOptions::builder()
            .transport(transport)
            .credentials(Credentials { username, password })
            .build()
            .expect("client options");
        let mut session = RtspClient::connect(parsed, options)
            .await
            .expect("RTSP connect");
        session.play().await.expect("RTSP play");
        let begin = Instant::now();
        let mut direct = Vec::new();
        while begin.elapsed() < seconds {
            match session.next().await {
                Some(Ok(unit)) => direct.push(Sample {
                    at: Instant::now(),
                    pts: unit.pts,
                    bytes: unit.data.len(),
                    keyframe: unit.is_keyframe,
                }),
                Some(Err(error)) => {
                    eprintln!("RTSP-direct receive error: {error}");
                    break;
                }
                None => break,
            }
        }
        summarize("RTSP-direct", &direct);
    }

    // Concurrent clients: how the server scales and whether per-client
    // delivery stays clean.
    let clients = env_usize("WHEP_CLIENTS", 0);
    if clients > 1 {
        let begin = Instant::now();
        let mut tasks = Vec::new();
        for index in 0..clients {
            let url = url.clone();
            tasks.push(tokio::spawn(async move {
                steady_state(url, seconds, format!("client-{index}")).await
            }));
        }
        for (index, task) in tasks.into_iter().enumerate() {
            let samples = task.await.expect("client task");
            summarize(&format!("concurrent[{index}]"), &samples);
        }
        eprintln!("concurrent phase wall: {:?}", begin.elapsed());
    }
}

async fn steady_state(url: String, seconds: Duration, label: String) -> Vec<Sample> {
    let begin = Instant::now();
    let mut session = match WhepClient::connect(url, WhepClientOptions::default()).await {
        Ok(session) => session,
        Err(error) => {
            eprintln!("{label}: connect failed: {error}");
            return Vec::new();
        }
    };
    let mut samples = Vec::new();
    while begin.elapsed() < seconds {
        match session.next_timeout(Duration::from_secs(2)).await {
            Ok(Some(unit)) => samples.push(Sample {
                at: Instant::now(),
                pts: unit.pts,
                bytes: unit.data.len(),
                keyframe: unit.is_keyframe,
            }),
            Ok(None) => continue,
            Err(error) => {
                eprintln!("{label}: receive error: {error}");
                break;
            }
        }
    }
    session.close().await.ok();
    samples
}
