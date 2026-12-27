use crate::BenchCmd;
use crate::common;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Cross-server latency bench pullers (`cargo xtask bench <mode> ...`).
// Port of scripts/bench/bench.py with identical JSON output shape.
//
// Latency model: publisher (ffmpeg -re) emits frame i at media time pts_i
// after its start. Pullers record (arrival_wall_i, pts_i);
// L_i = arrival_i - pts_i = publish_epoch + pipeline_latency.
// Same publisher setup per run => median(L) differences across servers
// are pipeline latency differences (epoch jitter is common-mode noise).

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

fn summarize(values: &[f64]) -> serde_json::Value {
    if values.is_empty() {
        return serde_json::json!({"n": 0});
    }
    let mut s: Vec<f64> = values.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = if s.len() % 2 == 1 {
        s[s.len() / 2]
    } else {
        (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0
    };
    let p95_idx = ((s.len() as f64 * 0.95) as usize).min(s.len() - 1);
    serde_json::json!({
        "n": s.len(),
        "median_ms": round1(median * 1000.0),
        "p95_ms": round1(s[p95_idx] * 1000.0),
        "min_ms": round1(s[0] * 1000.0),
    })
}

fn epoch0() -> f64 {
    std::env::var("BENCH_T0")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

struct ParsedUrl {
    host: String,
    port: Option<u16>,
    netloc: String,
    path: String,
    query: String,
    scheme: String,
}

fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Err(format!("bad url: {url}"));
    };
    let (authority, pathq) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (path, query) = match pathq.find('?') {
        Some(i) => (&pathq[..i], &pathq[i + 1..]),
        None => (pathq, ""),
    };
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let Some(end) = stripped.find(']') else {
            return Err(format!("bad url: {url}"));
        };
        let host = &stripped[..end];
        let port = stripped[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse().ok());
        (host.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        match p.parse::<u16>() {
            Ok(port) => (h.to_string(), Some(port)),
            Err(_) => (authority.to_string(), None),
        }
    } else {
        (authority.to_string(), None)
    };
    Ok(ParsedUrl {
        host,
        port,
        netloc: authority.to_string(),
        path: path.to_string(),
        query: query.to_string(),
        scheme: scheme.to_string(),
    })
}

struct RtspClient {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    base: String,
    scheme: String,
    netloc: String,
    cseq: u32,
    session: Option<String>,
}

#[derive(Clone)]
struct Track {
    kind: String,
    control: Option<String>,
    clock: u32,
}

impl RtspClient {
    fn connect(url: &str) -> Result<RtspClient, String> {
        let p = parse_url(url)?;
        let port = p.port.unwrap_or(554);
        let mut addrs = (p.host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?;
        let addr = addrs.next().ok_or("no addresses")?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
        let writer = stream.try_clone().map_err(|e| e.to_string())?;
        let query_part = if p.query.is_empty() {
            String::new()
        } else {
            format!("?{}", p.query)
        };
        let base = format!(
            "{}://{}{}{}",
            p.scheme,
            p.netloc,
            if p.path.is_empty() { "/" } else { &p.path },
            query_part
        );
        Ok(RtspClient {
            reader: BufReader::new(stream),
            writer,
            base,
            scheme: p.scheme,
            netloc: p.netloc,
            cseq: 0,
            session: None,
        })
    }

    #[allow(clippy::type_complexity)]
    fn request(
        &mut self,
        method: &str,
        url: &str,
        extra: &str,
    ) -> Result<(String, HashMap<String, String>, Vec<u8>), String> {
        self.cseq += 1;
        let mut lines: Vec<String> = vec![
            format!("{method} {url} RTSP/1.0"),
            format!("CSeq: {}", self.cseq),
        ];
        if !extra.is_empty() {
            lines.push(extra.to_string());
        }
        lines.push(String::new());
        lines.push(String::new());
        let wire = lines.join("\r\n");
        self.writer
            .write_all(wire.as_bytes())
            .map_err(|e| e.to_string())?;
        let mut status = String::new();
        self.reader
            .read_line(&mut status)
            .map_err(|e| e.to_string())?;
        let status = status.trim().to_string();
        let mut headers: HashMap<String, String> = HashMap::new();
        loop {
            let mut line = String::new();
            let n = self
                .reader
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            if n == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.trim().split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let clen: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; clen];
        if clen > 0 {
            self.reader
                .read_exact(&mut body)
                .map_err(|e| e.to_string())?;
        }
        if let Some(sess) = headers.get("session") {
            self.session = Some(
                sess.split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
            );
        }
        Ok((status, headers, body))
    }

    fn describe_tracks(&mut self) -> Result<Vec<Track>, String> {
        self.request("OPTIONS", &self.base.clone(), "")?;
        let (_, _, sdp) =
            self.request("DESCRIBE", &self.base.clone(), "Accept: application/sdp")?;
        let text = String::from_utf8_lossy(&sdp).into_owned();
        let mut tracks: Vec<Track> = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("m=") {
                let kind = rest
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                tracks.push(Track {
                    kind,
                    control: None,
                    clock: 90000,
                });
            } else if let Some(cur) = tracks.last_mut() {
                if let Some(c) = line.strip_prefix("a=control:") {
                    cur.control = Some(c.trim().to_string());
                } else if line.starts_with("a=rtpmap:")
                    && line.contains('/')
                    && let Ok(clock) = line
                        .split('/')
                        .nth(1)
                        .unwrap_or("")
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .parse::<u32>()
                {
                    cur.clock = clock;
                }
            }
        }
        Ok(tracks)
    }

    fn resolve(&self, control: &str) -> String {
        if control.starts_with("rtsp://") || control.starts_with("rtsps://") {
            return control.to_string();
        }
        if let Some(rest) = control.strip_prefix('/') {
            return format!("{}://{}/{}", self.scheme, self.netloc, rest);
        }
        let sep = if self.base.ends_with('/') { "" } else { "/" };
        format!("{}{}{}", self.base, sep, control)
    }
}

fn rtsp_latency(url: &str, duration: f64) -> Result<serde_json::Value, String> {
    let mut cli = RtspClient::connect(url)?;
    let tracks = cli.describe_tracks()?;
    let video = tracks
        .iter()
        .find(|t| t.kind == "video")
        .cloned()
        .ok_or_else(|| {
            format!(
                "no video track in SDP: {:?}",
                tracks.iter().map(|t| &t.kind).collect::<Vec<_>>()
            )
        })?;
    let rtp_sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    let vport = rtp_sock.local_addr().map_err(|e| e.to_string())?.port();
    let (rtcp_sock, rport) = match UdpSocket::bind(("0.0.0.0", vport + 1)) {
        Ok(s) => {
            let p = s.local_addr().map(|a| a.port()).unwrap_or(vport + 1);
            (s, p)
        }
        Err(_) => {
            let s = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
            let p = s.local_addr().map(|a| a.port()).unwrap_or(0);
            (s, p)
        }
    };
    let _ = &rtcp_sock;
    let setup_url = cli.resolve(video.control.as_deref().unwrap_or(""));
    let (status, _, _) = cli.request(
        "SETUP",
        &setup_url,
        &format!("Transport: RTP/AVP;unicast;client_port={vport}-{rport}"),
    )?;
    if !status.contains("200") {
        return Err(format!("SETUP failed: {status}"));
    }
    rtp_sock
        .set_read_timeout(Some(Duration::from_millis(1000)))
        .ok();
    let play_time = now_f64();
    let play_extra = cli
        .session
        .as_ref()
        .map(|s| format!("Session: {s}"))
        .unwrap_or_default();
    let base = cli.base.clone();
    let (status, _, _) = cli.request("PLAY", &base, &play_extra)?;
    if !status.contains("200") {
        return Err(format!("PLAY failed: {status}"));
    }
    let clock = video.clock as f64;
    let mut frames: Vec<(f64, f64)> = Vec::new();
    let mut state: HashMap<[u8; 4], (u32, i64)> = HashMap::new();
    let deadline = play_time + duration;
    let mut buf = [0u8; 65536];
    while now_f64() < deadline {
        let (n, _) = match rtp_sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let now = now_f64();
        let data = &buf[..n];
        if data.len() < 12 || (data[0] >> 6) != 2 {
            continue;
        }
        let marker = (data[1] >> 7) != 0;
        let ts = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let ssrc: [u8; 4] = [data[8], data[9], data[10], data[11]];
        let ext = match state.get_mut(&ssrc) {
            None => {
                state.insert(ssrc, (ts, 0));
                0
            }
            Some(st) => {
                let delta = ts.wrapping_sub(st.0) as i32 as i64;
                st.0 = ts;
                st.1 += delta;
                st.1
            }
        };
        if marker {
            frames.push((now, ext as f64 / clock));
        }
    }
    let (first_delay, lat) = if frames.is_empty() {
        (None, Vec::new())
    } else {
        let t0 = epoch0();
        (
            Some(frames[0].0 - play_time),
            frames
                .iter()
                .map(|(a, pts)| a - pts - t0)
                .collect::<Vec<_>>(),
        )
    };
    Ok(serde_json::json!({
        "first_frame_delay_ms": first_delay.map(|d| round1(d * 1000.0)),
        "frames": frames.len(),
        "latency": summarize(&lat),
    }))
}

struct FlvState {
    decoded: Vec<u8>,
    frames: Vec<(f64, f64)>,
    flv_seen: bool,
}

impl FlvState {
    fn feed(&mut self, data: &[u8], last_recv: f64) {
        self.decoded.extend_from_slice(data);
        if !self.flv_seen {
            if self.decoded.len() < 13 {
                return;
            }
            self.decoded.drain(..13);
            self.flv_seen = true;
        }
        while self.decoded.len() >= 15 {
            let ttype = self.decoded[0];
            let size = ((self.decoded[1] as usize) << 16)
                | ((self.decoded[2] as usize) << 8)
                | self.decoded[3] as usize;
            let total = 11 + size + 4;
            if self.decoded.len() < total {
                break;
            }
            let ts_ms = ((self.decoded[7] as u32) << 24)
                | ((self.decoded[4] as u32) << 16)
                | ((self.decoded[5] as u32) << 8)
                | self.decoded[6] as u32;
            if ttype == 9 {
                self.frames.push((last_recv, ts_ms as f64 / 1000.0));
            }
            self.decoded.drain(..total);
        }
    }
}

#[allow(unused_assignments)] // last_recv is set inside the loop before each feed()
fn flv_latency(url: &str, duration: f64) -> Result<serde_json::Value, String> {
    let p = parse_url(url)?;
    let port = p.port.unwrap_or(80);
    let mut addrs = (p.host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?;
    let addr = addrs.next().ok_or("no addresses")?;
    let mut sock =
        TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let path = if p.query.is_empty() {
        p.path.clone()
    } else {
        format!("{}?{}", p.path, p.query)
    };
    sock.write_all(
        format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            p.netloc
        )
        .as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    let mut raw: Vec<u8> = Vec::new();
    let mut st = FlvState {
        decoded: Vec::new(),
        frames: Vec::new(),
        flv_seen: false,
    };
    let mut chunked: Option<bool> = None;
    let mut chunk_left: usize = 0;
    let mut done = false;
    let mut last_recv = now_f64();
    let deadline = now_f64() + duration;
    let t0 = epoch0();
    let mut chunk = [0u8; 65536];
    while now_f64() < deadline && !done {
        let n = match sock.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => continue,
        };
        last_recv = now_f64();
        raw.extend_from_slice(&chunk[..n]);
        if chunked.is_none() {
            let Some(idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let headers = String::from_utf8_lossy(&raw[..idx]).into_owned();
            let status = headers.lines().next().unwrap_or_default().to_string();
            if !status.contains(" 200 ") {
                return Err(format!("FLV HTTP {status}"));
            }
            chunked = Some(
                headers
                    .to_ascii_lowercase()
                    .contains("transfer-encoding: chunked"),
            );
            raw.drain(..idx + 4);
        }
        if chunked != Some(true) {
            let data = std::mem::take(&mut raw);
            st.feed(&data, last_recv);
            continue;
        }
        while !raw.is_empty() && !done {
            if chunk_left == 0 {
                let Some(idx) = raw.windows(2).position(|w| w == b"\r\n") else {
                    break;
                };
                let size_str = String::from_utf8_lossy(&raw[..idx]).into_owned();
                let size =
                    usize::from_str_radix(size_str.split(';').next().unwrap_or("").trim(), 16)
                        .map_err(|_| "bad chunk size".to_string())?;
                raw.drain(..idx + 2);
                if size == 0 {
                    done = true;
                    break;
                }
                chunk_left = size;
            }
            let take = chunk_left.min(raw.len());
            let data: Vec<u8> = raw.drain(..take).collect();
            st.feed(&data, last_recv);
            chunk_left -= take;
            if chunk_left == 0 && raw.first() == Some(&b'\r') {
                if raw.len() < 2 {
                    break;
                }
                if raw[1] == b'\n' {
                    raw.drain(..2);
                }
            }
        }
    }
    let lat: Vec<f64> = st.frames.iter().map(|(a, pts)| a - pts - t0).collect();
    Ok(serde_json::json!({"frames": st.frames.len(), "latency": summarize(&lat)}))
}

fn glass_latency(url: &str, duration: f64) -> Result<serde_json::Value, String> {
    let ffmpeg = common::ffmpeg_bin();
    let t0 = epoch0();
    let coff: f64 = std::env::var("BENCH_C")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.030);
    let fps = 25.0f64;
    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if url.starts_with("rtsp") {
        cmd.args(["-rtsp_transport", "tcp"]);
    }
    cmd.args([
        "-i",
        url,
        "-vf",
        "crop=384:24:0:0",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "gray",
        "-",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut proc = cmd.spawn().map_err(|e| e.to_string())?;
    let mut out = proc.stdout.take().ok_or("no stdout")?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 65536];
        loop {
            match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let pull_start = now_f64();
    let deadline = pull_start + duration;
    let fs = 384 * 24usize;
    let mut buf: Vec<u8> = Vec::new();
    let mut frames: Vec<(f64, u64)> = Vec::new();
    while now_f64() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(chunk) => {
                let now = now_f64();
                buf.extend_from_slice(&chunk);
                while buf.len() >= fs {
                    let mut n: u64 = 0;
                    for k in 0..16 {
                        if buf[12 * 384 + 24 * k + 12] > 128 {
                            n |= 1 << k;
                        }
                    }
                    frames.push((now, n));
                    buf.drain(..fs);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if matches!(proc.try_wait(), Ok(Some(_))) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = proc.kill();
    let _ = proc.wait();
    let steady: Vec<f64> = frames
        .iter()
        .filter(|(a, _)| *a > pull_start + 3.0)
        .map(|(a, n)| a - (t0 + coff + *n as f64 / fps))
        .collect();
    let first_ms = frames
        .first()
        .map(|(a, _)| round1((a - pull_start) * 1000.0));
    Ok(serde_json::json!({
        "first_frame_ms": first_ms,
        "join_frame": frames.first().map(|f| f.1),
        "frames": frames.len(),
        "latency": summarize(&steady),
    }))
}

fn resolve_relative(base: &str, seg: &str) -> String {
    if seg.starts_with("http://") || seg.starts_with("https://") {
        return seg.to_string();
    }
    if let Ok(p) = parse_url(base) {
        if let Some(rest) = seg.strip_prefix('/') {
            return format!("{}://{}/{}", p.scheme, p.netloc, rest);
        }
        let dir = match base.rfind('/') {
            Some(i) => &base[..=i],
            None => base,
        };
        return format!("{dir}{seg}");
    }
    seg.to_string()
}

fn hls_join(url: &str, timeout_s: f64) -> serde_json::Value {
    let start = now_f64();
    let deadline = start + timeout_s;
    let mut playlist_ready: Option<f64> = None;
    let mut segment_ready: Option<f64> = None;
    while now_f64() < deadline {
        let text = match common::http_get_text(url, Duration::from_secs(3)) {
            Ok(t) => t,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
        };
        if playlist_ready.is_none() {
            playlist_ready = Some(now_f64() - start);
        }
        let segs: Vec<String> = text
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| {
                !l.is_empty()
                    && !l.starts_with('#')
                    && (l.split('?').next().unwrap_or("").ends_with(".m4s")
                        || l.split('?').next().unwrap_or("").ends_with(".ts"))
            })
            .collect();
        if let Some(seg) = segs.first() {
            let seg_url = resolve_relative(url, seg);
            if let Ok(resp) = common::http_get(&seg_url, Duration::from_secs(5))
                && !resp.body.is_empty()
            {
                segment_ready = Some(now_f64() - start);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    serde_json::json!({
        "playlist_ms": playlist_ready.map(|v| round1(v * 1000.0)),
        "first_segment_ms": segment_ready.map(|v| round1(v * 1000.0)),
    })
}

fn cpu_time(pid: u32) -> Result<f64, String> {
    #[cfg(target_os = "linux")]
    {
        let text =
            std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|e| e.to_string())?;
        let rest: Vec<&str> = text
            .rsplit_once(") ")
            .map(|x| x.0)
            .unwrap_or("")
            .split(' ')
            .collect();
        let utime: i64 = rest.get(11).and_then(|s| s.parse().ok()).unwrap_or(0);
        let stime: i64 = rest.get(12).and_then(|s| s.parse().ok()).unwrap_or(0);
        Ok((utime + stime) as f64 / 100.0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Err("bench cputime requires /proc (Linux only)".to_string())
    }
}

fn fmt_f64(v: f64) -> String {
    let s = format!("{v}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

pub fn run(mode: &BenchCmd) -> i32 {
    let result: Result<String, String> = match mode {
        BenchCmd::Rtsp { url, duration } => rtsp_latency(url, *duration).map(|v| v.to_string()),
        BenchCmd::Flv { url, duration } => flv_latency(url, *duration).map(|v| v.to_string()),
        BenchCmd::Glass { url, duration } => glass_latency(url, *duration).map(|v| v.to_string()),
        BenchCmd::Hls { url, duration } => Ok(hls_join(url, *duration).to_string()),
        BenchCmd::Cputime { pid } => cpu_time(*pid).map(fmt_f64),
    };
    match result {
        Ok(out) => {
            println!("{out}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}
