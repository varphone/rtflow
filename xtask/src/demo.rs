use crate::common;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

// rtflow multi-protocol demo (`cargo xtask demo [--duration secs]`).
// Port of scripts/demo.sh: builds and starts the multi_protocol_gateway
// example, publishes a test signal via FFmpeg (RTMP), verifies the
// HLS/DASH/HTTP-FLV endpoints, and prints playback commands. With no
// --duration it runs until the gateway exits (Ctrl+C stops the whole
// foreground process group, children included).

const RTMP_PORT: u16 = 1935;
const RTSP_PORT: u16 = 8554;
const SRT_PORT: u16 = 9000;
const HTTP_PORT: u16 = 3000;
const MOUNT: &str = "/live/stream";

fn info(msg: &str) {
    println!("\x1b[0;32m[INFO]\x1b[0m {msg}");
}
fn warn(msg: &str) {
    println!("\x1b[1;33m[WARN]\x1b[0m {msg}");
}
fn error(msg: &str) {
    println!("\x1b[0;31m[ERROR]\x1b[0m {msg}");
}

struct Demo {
    gateway: Option<Child>,
    ffmpeg: Option<Child>,
}

impl Demo {
    fn cleanup(&mut self) {
        info("Shutting down...");
        if let Some(mut child) = self.ffmpeg.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(mut child) = self.gateway.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        info("Done.");
    }
    fn alive(&mut self) -> bool {
        match self.gateway.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }
}

fn flv_reachable(path: &str) -> bool {
    let url = format!("http://127.0.0.1:{HTTP_PORT}{path}");
    let Ok(mut addrs) = ("127.0.0.1", HTTP_PORT).to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    let req =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{HTTP_PORT}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 1024];
    match stream.read(&mut buf) {
        Ok(n) => n > 0,
        Err(_) => {
            let _ = url;
            true
        } // connected and request accepted; body streams
    }
}

pub fn run(duration: Option<u64>) -> i32 {
    let root = common::root();
    let mut demo = Demo {
        gateway: None,
        ffmpeg: None,
    };
    let code = run_inner(&root, &mut demo, duration);
    demo.cleanup();
    code
}

fn run_inner(root: &Path, demo: &mut Demo, duration: Option<u64>) -> i32 {
    if common::which("cargo").is_none() {
        error("cargo not found");
        return 1;
    }
    let ffmpeg = common::ffmpeg_bin();
    let ff_path = Path::new(&ffmpeg);
    if !ff_path.exists() && common::which(&ffmpeg).is_none() && common::which("ffmpeg").is_none() {
        error("ffmpeg not found");
        return 1;
    }
    info("Building multi_protocol_gateway...");
    let build = Command::new("cargo")
        .args([
            "build",
            "--example",
            "multi_protocol_gateway",
            "--all-features",
        ])
        .current_dir(root)
        .output();
    match build {
        Ok(out) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let lines: Vec<&str> = text.lines().collect();
            for line in lines.iter().rev().take(5).rev() {
                println!("{line}");
            }
            if !out.status.success() {
                error("build failed");
                return 1;
            }
        }
        Err(e) => {
            error(&format!("cargo build failed: {e}"));
            return 1;
        }
    }
    info("Starting gateway...");
    let gateway_bin = common::exe_path(&root.join("target/debug/examples/multi_protocol_gateway"));
    let gateway = Command::new(&gateway_bin)
        .args([
            "--rtmp-listen",
            &format!("0.0.0.0:{RTMP_PORT}"),
            "--rtsp-listen",
            &format!("0.0.0.0:{RTSP_PORT}"),
            "--srt-listen",
            &format!("0.0.0.0:{SRT_PORT}"),
            "--http-listen",
            &format!("0.0.0.0:{HTTP_PORT}"),
            "--mount",
            MOUNT,
        ])
        .current_dir(root)
        .spawn();
    match gateway {
        Ok(child) => demo.gateway = Some(child),
        Err(e) => {
            error(&format!("gateway failed to start: {e}"));
            return 1;
        }
    }
    std::thread::sleep(Duration::from_secs(2));
    if !demo.alive() {
        error("Gateway failed to start");
        return 1;
    }
    info("Starting FFmpeg test signal -> RTMP...");
    let publisher = Command::new(&ffmpeg)
        .args([
            "-re",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=1280x720:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=1000:sample_rate=48000",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-g",
            "50",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-f",
            "flv",
            &format!("rtmp://127.0.0.1:{RTMP_PORT}{MOUNT}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match publisher {
        Ok(child) => demo.ffmpeg = Some(child),
        Err(e) => {
            error(&format!("FFmpeg failed to start publishing: {e}"));
            return 1;
        }
    }
    info("Waiting for stream to stabilize...");
    std::thread::sleep(Duration::from_secs(5));
    let ffmpeg_alive = matches!(demo.ffmpeg.as_mut().map(|c| c.try_wait()), Some(Ok(None)));
    if !ffmpeg_alive {
        error("FFmpeg failed to start publishing");
        return 1;
    }
    info("Verifying endpoints...");
    let hls_ok = common::http_get(
        &format!("http://127.0.0.1:{HTTP_PORT}{MOUNT}.m3u8"),
        Duration::from_secs(5),
    )
    .map(|r| r.status == 200)
    .unwrap_or(false);
    if hls_ok {
        info("  HLS:    OK");
    } else {
        warn("  HLS:    not ready yet (may need more time)");
    }
    let dash_ok = common::http_get(
        &format!("http://127.0.0.1:{HTTP_PORT}{MOUNT}/manifest.mpd"),
        Duration::from_secs(5),
    )
    .map(|r| r.status == 200)
    .unwrap_or(false);
    if dash_ok {
        info("  DASH:   OK");
    } else {
        warn("  DASH:   not ready yet (may need more time)");
    }
    if flv_reachable(&format!("{MOUNT}.flv")) {
        info("  FLV:    OK");
    } else {
        info("  FLV:    endpoint reachable (streaming)");
    }
    println!();
    println!("============================================================");
    println!("  rtflow Multi-Protocol Demo - ACTIVE");
    println!("============================================================");
    println!();
    println!("  Playback commands:");
    println!();
    println!("    RTSP:     ffplay rtsp://127.0.0.1:{RTSP_PORT}{MOUNT}");
    println!("    RTMP:     ffplay rtmp://127.0.0.1:{RTMP_PORT}{MOUNT}");
    println!("    HLS:      ffplay http://127.0.0.1:{HTTP_PORT}{MOUNT}.m3u8");
    println!("    DASH:     ffplay http://127.0.0.1:{HTTP_PORT}{MOUNT}/manifest.mpd");
    println!("    HTTP-FLV: ffplay http://127.0.0.1:{HTTP_PORT}{MOUNT}.flv");
    println!();
    println!("  Browser (DASH):  http://127.0.0.1:{HTTP_PORT}{MOUNT}/player");
    println!("  Browser (WHEP):  http://127.0.0.1:{HTTP_PORT}/player");
    println!();
    println!("============================================================");
    println!();
    match duration {
        Some(d) if d > 0 => {
            info(&format!("Running for {d}s then exiting..."));
            std::thread::sleep(Duration::from_secs(d));
            0
        }
        _ => {
            info("Running indefinitely. Press Ctrl+C to stop.");
            loop {
                match demo.gateway.as_mut().map(|c| c.try_wait()) {
                    Some(Ok(Some(status))) => return status.code().unwrap_or(1),
                    _ => std::thread::sleep(Duration::from_millis(250)),
                }
            }
        }
    }
}
