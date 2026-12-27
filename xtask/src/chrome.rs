use crate::common::{self, Procs};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;

// Chrome headless smoke: WHEP AV1 + HLS AV1/VP9 playback in a real browser
// (`cargo xtask test chrome`). Port of scripts/chrome-smoke/run.py + cdp.mjs:
// the static page server and the CDP WebSocket driver are implemented here
// (sync std TCP + a minimal masked-frame WebSocket client), so no Python or
// Node is required. Output lines RESULT/SCREENSHOT/TIMEOUT/PASS/FAIL match
// the former harness exactly.
//
// Prerequisites (environment overridable):
//   CHROME_BIN  chrome-headless-shell (Chrome for Testing) or google-chrome
//   FFMPEG_BIN  ffmpeg with libsvtav1 + libvpx-vp9 (newer than 6.1 for
//               AV1/VP9 RTP SDP)
//   SERVER_BIN  rtflow-server binary (default: target/debug/rtflow-server;
//               build with: cargo build -p rtflow-server)
//
// Fixed loopback ports: 8554 RTSP, 3000 HTTP, 8000 pages, 9222 CDP.

struct Ctx {
    root: PathBuf,
    smoke: PathBuf,
    work: PathBuf,
    state_dir: PathBuf,
    server_bin: String,
    ffmpeg: String,
    chrome: String,
    procs: Procs,
}

fn temp_unique(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{tag}-{}-{}", common::now_ms(), std::process::id()))
}

impl Ctx {
    fn spawn(&mut self, argv: &[String], log_path: &Path, cwd: Option<&Path>) -> u32 {
        self.procs.spawn(argv, log_path, cwd)
    }
    fn cleanup(&mut self) {
        self.procs.terminate_remaining();
        if std::env::var("KEEP_WORK").ok().as_deref() == Some("1") {
            println!("logs kept under {}", self.work.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.work);
        }
        let _ = std::fs::remove_dir_all(&self.state_dir);
        let _ = std::fs::remove_file(self.smoke.join("www/hls.min.js"));
    }
}

fn serve_www(www: PathBuf) {
    let listener = match TcpListener::bind("127.0.0.1:8000") {
        Ok(l) => l,
        Err(e) => {
            eprintln!("www server bind 127.0.0.1:8000: {e}");
            return;
        }
    };
    for conn in listener.incoming() {
        let Ok(mut stream) = conn else { continue };
        let www = www.clone();
        std::thread::spawn(move || handle_www_conn(&mut stream, &www));
    }
}

fn handle_www_conn(stream: &mut TcpStream, www: &Path) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut buf = [0u8; 8192];
    let n = match stream.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
    let mut parts = req.split_whitespace();
    let _method = parts.next().unwrap_or_default();
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");
    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.contains("..") {
        let _ = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    match std::fs::read(www.join(rel)) {
        Ok(body) => {
            let ctype = if rel.ends_with(".html") {
                "text/html"
            } else if rel.ends_with(".js") {
                "text/javascript"
            } else {
                "application/octet-stream"
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
        Err(_) => {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}

pub fn run() -> i32 {
    let root = common::root();
    let smoke = root.join("scripts/chrome-smoke");
    let mut ctx = Ctx {
        state_dir: std::env::temp_dir().join("rtflow-chrome-smoke-state"),
        server_bin: common::server_bin("debug"),
        ffmpeg: common::ffmpeg_bin(),
        chrome: std::env::var("CHROME_BIN")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| {
                common::which("chrome-headless-shell").map(|p| p.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "chrome-headless-shell".to_string()),
        procs: Procs::new(),
        work: temp_unique("rtflow-chrome-smoke"),
        root,
        smoke,
    };
    std::fs::create_dir_all(&ctx.work).expect("create workdir");
    let code = run_inner(&mut ctx);
    ctx.cleanup();
    code
}

fn run_inner(ctx: &mut Ctx) -> i32 {
    let www = ctx.smoke.join("www");
    let _ = std::fs::create_dir_all(&www);
    let hls_src = ctx.root.join("crates/rtflow-admin/src/assets/hls.min.js");
    let _ = std::fs::copy(&hls_src, www.join("hls.min.js"));
    let _ = std::fs::remove_dir_all(ctx.state_dir.clone());
    // Generate the server config in the workdir so state_dir follows
    // temp_dir() on every platform (no hard-coded /tmp path).
    let cfg = ctx.work.join("config.toml");
    let state_posix = ctx.state_dir.to_string_lossy().replace('\\', "/");
    let cfg_text = format!(
        "[server]\nname = \"chrome-smoke\"\nstate_dir = \"{state_posix}\"\n\n[rtsp]\nlisten = \"127.0.0.1:8554\"\n\n[http]\nlisten = \"127.0.0.1:3000\"\nadmin = false\n\n[hls]\nenabled = true\nlow_latency = false\n"
    );
    let _ = std::fs::write(&cfg, cfg_text);
    let root_clone = ctx.root.clone();
    ctx.spawn(
        &[
            ctx.server_bin.clone(),
            "--config".into(),
            cfg.to_string_lossy().into_owned(),
        ],
        &ctx.work.join("server.log"),
        Some(&root_clone),
    );
    let www_thread_dir = www.clone();
    std::thread::spawn(move || serve_www(www_thread_dir));
    let profile = ctx.work.join("chrome-profile");
    ctx.spawn(
        &[
            ctx.chrome.clone(),
            "--no-sandbox".into(),
            "--disable-gpu".into(),
            "--disable-dev-shm-usage".into(),
            "--disable-web-security".into(),
            "--autoplay-policy=no-user-gesture-required".into(),
            "--remote-debugging-port=9222".into(),
            format!("--user-data-dir={}", profile.display()),
            "about:blank".into(),
        ],
        &ctx.work.join("chrome.log"),
        None,
    );
    std::thread::sleep(Duration::from_secs(3));
    let ff = ctx.ffmpeg.clone();
    ctx.spawn(
        &[
            ff.clone(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "warning".into(),
            "-nostdin".into(),
            "-re".into(),
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "testsrc2=size=640x360:rate=25".into(),
            "-c:v".into(),
            "libsvtav1".into(),
            "-preset".into(),
            "12".into(),
            "-crf".into(),
            "45".into(),
            "-g".into(),
            "50".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-strict".into(),
            "-2".into(),
            "-rtsp_transport".into(),
            "tcp".into(),
            "-f".into(),
            "rtsp".into(),
            "rtsp://127.0.0.1:8554/live/av1".into(),
        ],
        &ctx.work.join("av1.log"),
        None,
    );
    ctx.spawn(
        &[
            ff,
            "-hide_banner".into(),
            "-loglevel".into(),
            "warning".into(),
            "-nostdin".into(),
            "-re".into(),
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "testsrc2=size=640x360:rate=25".into(),
            "-c:v".into(),
            "libvpx-vp9".into(),
            "-deadline".into(),
            "realtime".into(),
            "-cpu-used".into(),
            "8".into(),
            "-g".into(),
            "50".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-strict".into(),
            "-2".into(),
            "-rtsp_transport".into(),
            "tcp".into(),
            "-f".into(),
            "rtsp".into(),
            "rtsp://127.0.0.1:8554/live/vp9".into(),
        ],
        &ctx.work.join("vp9.log"),
        None,
    );
    std::thread::sleep(Duration::from_secs(12));
    let mut fail = false;
    let check = |ctx: &mut Ctx, fail: &mut bool, name: &str, url: &str, shot: &str| {
        let shot_path = ctx.work.join(shot);
        let rc = cdp_drive(url, &shot_path, 70);
        if rc == 0 {
            println!("PASS {name}");
        } else if std::env::var("KEEP_WORK").ok().as_deref() == Some("1") {
            println!("FAIL {name} (logs kept under {})", ctx.work.display());
            *fail = true;
        } else {
            println!(
                "FAIL {name} (logs under {} were removed; rerun for detail)",
                ctx.work.display()
            );
            *fail = true;
        }
    };
    check(
        ctx,
        &mut fail,
        "whep-av1",
        "http://127.0.0.1:8000/whep.html",
        "whep-av1.png",
    );
    check(
        ctx,
        &mut fail,
        "hls-av1",
        "http://127.0.0.1:8000/hls.html?src=http://127.0.0.1:3000/hls/live/av1/index.m3u8",
        "hls-av1.png",
    );
    check(
        ctx,
        &mut fail,
        "hls-vp9",
        "http://127.0.0.1:8000/hls.html?src=http://127.0.0.1:3000/hls/live/vp9/index.m3u8",
        "hls-vp9.png",
    );
    if fail { 1 } else { 0 }
}

fn rand_bytes(n: usize) -> Vec<u8> {
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let mut buf = vec![0u8; n];
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    let mut seed =
        (common::now_ms() as u64) ^ ((std::process::id() as u64) << 32) ^ 0x9E3779B97F4A7C15;
    (0..n)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed & 0xFF) as u8
        })
        .collect()
}

struct Ws {
    reader: std::io::BufReader<TcpStream>,
    writer: TcpStream,
}

impl Ws {
    fn connect(ws_url: &str) -> Result<Ws, String> {
        use base64::Engine;
        let rest = ws_url
            .strip_prefix("ws://")
            .ok_or_else(|| format!("bad ws url: {ws_url}"))?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (host, port) =
            parse_authority(authority).ok_or_else(|| format!("bad ws authority: {authority}"))?;
        let mut addrs = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?;
        let addr = addrs.next().ok_or("no addresses")?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
        let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
        let key = base64::engine::general_purpose::STANDARD.encode(rand_bytes(16));
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        writer
            .write_all(req.as_bytes())
            .map_err(|e| e.to_string())?;
        let mut reader = std::io::BufReader::new(stream);
        // Read status line + headers (until blank line).
        let mut status = String::new();
        read_line_http(&mut reader, &mut status)?;
        if !status.contains("101") {
            return Err(format!("ws handshake failed: {}", status.trim()));
        }
        let mut accept_ok = false;
        loop {
            let mut line = String::new();
            read_line_http(&mut reader, &mut line)?;
            if line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.trim().split_once(':')
                && k.trim().eq_ignore_ascii_case("sec-websocket-accept")
            {
                accept_ok = v.trim() == ws_accept(&key);
            }
        }
        if !accept_ok {
            return Err("ws handshake: bad Sec-WebSocket-Accept".to_string());
        }
        Ok(Ws { reader, writer })
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame: Vec<u8> = vec![0x80 | opcode];
        let mask_bit = 0x80u8;
        if payload.len() < 126 {
            frame.push(mask_bit | payload.len() as u8);
        } else if payload.len() <= 0xFFFF {
            frame.push(mask_bit | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(mask_bit | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        let mask = rand_bytes(4);
        frame.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }
        self.writer.write_all(&frame).map_err(|e| e.to_string())
    }

    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send_frame(1, text.as_bytes())
    }

    /// Receive one complete message payload (reassembling fragments,
    /// answering pings). Returns Err on timeout/EOF/close.
    fn recv_message(&mut self) -> Result<Vec<u8>, String> {
        let mut assembled: Vec<u8> = Vec::new();
        loop {
            let mut head = [0u8; 2];
            self.reader
                .read_exact(&mut head)
                .map_err(|e| e.to_string())?;
            let fin = (head[0] & 0x80) != 0;
            let opcode = head[0] & 0x0F;
            let masked = (head[1] & 0x80) != 0;
            let mut len = (head[1] & 0x7F) as u64;
            if len == 126 {
                let mut b = [0u8; 2];
                self.reader.read_exact(&mut b).map_err(|e| e.to_string())?;
                len = u16::from_be_bytes(b) as u64;
            } else if len == 127 {
                let mut b = [0u8; 8];
                self.reader.read_exact(&mut b).map_err(|e| e.to_string())?;
                len = u64::from_be_bytes(b);
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                self.reader.read_exact(&mut m).map_err(|e| e.to_string())?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            self.reader
                .read_exact(&mut payload)
                .map_err(|e| e.to_string())?;
            if let Some(mask) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= mask[i % 4];
                }
            }
            match opcode {
                9 => {
                    self.send_frame(10, &payload)?;
                    continue;
                }
                8 => return Err("ws closed by peer".to_string()),
                0..=2 => {
                    assembled.extend_from_slice(&payload);
                    if fin {
                        return Ok(assembled);
                    }
                }
                _ => continue,
            }
        }
    }

    fn close(&mut self) {
        let _ = self.send_frame(8, &[]);
    }
}

fn ws_accept(key: &str) -> String {
    use base64::Engine;
    use sha1::Digest;
    let mut h = sha1::Sha1::new();
    h.update(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes());
    base64::engine::general_purpose::STANDARD
        .encode(h.finalize().iter().copied().collect::<Vec<u8>>())
}

fn parse_authority(authority: &str) -> Option<(String, u16)> {
    if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = &stripped[..end];
        let port = stripped[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(80);
        Some((host.to_string(), port))
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        Some((h.to_string(), p.parse().ok()?))
    } else {
        Some((authority.to_string(), 80))
    }
}

fn read_line_http(
    reader: &mut std::io::BufReader<TcpStream>,
    out: &mut String,
) -> Result<(), String> {
    use std::io::BufRead;
    out.clear();
    reader.read_line(out).map_err(|e| e.to_string())?;
    Ok(())
}

/// CDP driver: navigate, poll window.__result, optional screenshot.
/// Exit codes: 0 ok, 1 business failure, 2 no page target, 3 timeout.
fn cdp_drive(url: &str, shot: &Path, timeout_sec: u64) -> i32 {
    use base64::Engine;
    let targets_text =
        match common::http_get_text("http://127.0.0.1:9222/json/list", Duration::from_secs(10)) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("cdp targets: {e:?}");
                return 2;
            }
        };
    let targets: serde_json::Value = match serde_json::from_str(&targets_text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cdp targets parse: {e}");
            return 2;
        }
    };
    let ws_url = targets
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|t| t.get("type").and_then(|v| v.as_str()) == Some("page"))
        })
        .and_then(|t| t.get("webSocketDebuggerUrl"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if ws_url.is_empty() {
        eprintln!("no page target");
        return 2;
    }
    let mut ws = match Ws::connect(&ws_url) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("ws connect: {e}");
            return 2;
        }
    };
    let mut next_id: i64 = 0;
    let call = |ws: &mut Ws,
                next_id: &mut i64,
                method: &str,
                params: serde_json::Value|
     -> Result<serde_json::Value, String> {
        *next_id += 1;
        let id = *next_id;
        let msg = serde_json::json!({"id": id, "method": method, "params": params});
        ws.send_text(&msg.to_string())?;
        loop {
            let payload = ws.recv_message()?;
            let text = String::from_utf8_lossy(&payload).into_owned();
            let v: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v.get("id").and_then(|x| x.as_i64()) == Some(id) {
                return Ok(v);
            }
        }
    };
    if call(&mut ws, &mut next_id, "Page.enable", serde_json::json!({})).is_err() {
        return 2;
    }
    if call(
        &mut ws,
        &mut next_id,
        "Runtime.enable",
        serde_json::json!({}),
    )
    .is_err()
    {
        return 2;
    }
    if call(
        &mut ws,
        &mut next_id,
        "Page.navigate",
        serde_json::json!({"url": url}),
    )
    .is_err()
    {
        return 2;
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_sec);
    let mut last_status = "?".to_string();
    let expr = "window.__result ? JSON.stringify(window.__result) : JSON.stringify({pending: window.__status || \"?\"})";
    while std::time::Instant::now() < deadline {
        let r = call(
            &mut ws,
            &mut next_id,
            "Runtime.evaluate",
            serde_json::json!({"expression": expr, "returnByValue": true}),
        );
        if let Ok(r) = r {
            let val = r
                .get("result")
                .and_then(|x| x.get("result"))
                .and_then(|x| x.get("value"))
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string();
            if !val.is_empty()
                && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&val)
            {
                if let Some(pending) = parsed.get("pending") {
                    last_status = match pending {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                } else {
                    println!("RESULT {val}");
                    if !shot.as_os_str().is_empty()
                        && let Ok(s) = call(
                            &mut ws,
                            &mut next_id,
                            "Page.captureScreenshot",
                            serde_json::json!({"format": "png"}),
                        )
                        && let Some(data) = s
                            .get("result")
                            .and_then(|x| x.get("data"))
                            .and_then(|x| x.as_str())
                        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data)
                    {
                        let _ = std::fs::write(shot, bytes);
                        println!("SCREENSHOT {}", shot.display());
                    }
                    ws.close();
                    return if parsed.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        0
                    } else {
                        1
                    };
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    println!("TIMEOUT last={last_status}");
    ws.close();
    3
}
