use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Unique temp directory under `temp_dir()` (honors $TMPDIR/%TEMP%).
pub fn temp_unique(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{tag}-{}-{}", now_ms(), std::process::id()))
}

/// Path as a forward-slash string for embedding in TOML config text
/// (Windows backslashes would be parsed as escapes in basic strings).
pub fn posix_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub fn exe_path(p: &Path) -> PathBuf {
    if cfg!(windows) && !p.to_string_lossy().to_ascii_lowercase().ends_with(".exe") {
        let with_exe = p.with_extension("exe");
        if with_exe.exists() {
            return with_exe;
        }
    }
    p.to_path_buf()
}

/// User home directory: `$HOME` on Unix, `$USERPROFILE` on Windows.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
}

pub fn which(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    // Windows executables may carry PATHEXT suffixes (.EXE/.CMD/.BAT/.COM);
    // try them explicitly instead of assuming `.exe`.
    #[allow(unused_mut)]
    let mut filenames: Vec<String> = vec![name.to_string()];
    #[cfg(windows)]
    {
        let has_ext = Path::new(name).extension().is_some();
        if !has_ext {
            let pathext =
                std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string());
            for ext in pathext.split(';') {
                let ext = ext.trim();
                if !ext.is_empty() {
                    filenames.push(format!("{name}{}", ext.to_ascii_lowercase()));
                }
            }
        }
    }
    for dir in std::env::split_paths(&path_var) {
        for filename in &filenames {
            let candidate = dir.join(filename);
            if candidate.is_file() {
                return Some(candidate);
            }
            let with_exe = exe_path(&candidate);
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

pub fn ffmpeg_bin() -> String {
    if let Ok(env) = std::env::var("FFMPEG_BIN")
        && !env.is_empty()
    {
        return env;
    }
    if let Some(home) = home_dir() {
        let bundled = home.join(".local/opt/ffmpeg/ffmpeg");
        if bundled.exists() {
            return bundled.to_string_lossy().into_owned();
        }
    }
    which("ffmpeg")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ffmpeg".to_string())
}

pub fn ffprobe_bin(ffmpeg: &str) -> String {
    if let Ok(env) = std::env::var("FFPROBE_BIN")
        && !env.is_empty()
    {
        return env;
    }
    let sibling = Path::new(ffmpeg).with_file_name("ffprobe");
    let sibling = exe_path(&sibling);
    if sibling.exists() {
        return sibling.to_string_lossy().into_owned();
    }
    which("ffprobe")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "ffprobe".to_string())
}

pub fn server_bin(profile: &str) -> String {
    if let Ok(env) = std::env::var("SERVER_BIN")
        && !env.is_empty()
    {
        return env;
    }
    exe_path(&root().join("target").join(profile).join("rtflow-server"))
        .to_string_lossy()
        .into_owned()
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn terminate_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            _ if Instant::now() >= deadline => break,
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Kill only the direct child pid (SIGKILL), mirroring Python subprocess.run
/// timeout semantics. Used for one-shot capture/decode commands.
///
/// NOTE: never signal a negative pid (process group) from this harness. On
/// this host every `kill -TERM -<pgid>` (even in an isolated setsid session
/// against a dummy sleep) coincided with the whole GNOME-Wayland user
/// session shutting down within the same second (5/5 reproductions), while
/// direct-pid signals are harmless. terminate_child therefore signals the
/// direct pid only as well.
fn terminate_direct_kill(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub fn kill_by_name(names: &[&str]) {
    if cfg!(windows) {
        for name in names {
            let _ = Command::new("taskkill")
                .args(["/F", "/IM", &format!("{name}.exe")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    } else if which("pkill").is_some() {
        for name in names {
            let _ = Command::new("pkill")
                .args(["-9", "-f", name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[derive(Default)]
pub struct Procs {
    children: Vec<Child>,
    logs: Vec<File>,
}

impl Procs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn spawn(&mut self, argv: &[String], log_path: &Path, cwd: Option<&Path>) -> u32 {
        self.spawn_env(argv, log_path, cwd, &[])
    }

    pub fn spawn_env(
        &mut self,
        argv: &[String],
        log_path: &Path,
        cwd: Option<&Path>,
        envs: &[(String, String)],
    ) -> u32 {
        let log = File::create(log_path).expect("create log file");
        let stdout = log.try_clone().expect("clone log handle");
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(log.try_clone().expect("clone log handle")));
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {}: {e}", argv[0]));
        let pid = child.id();
        self.logs.push(log);
        self.children.push(child);
        pid
    }

    pub fn kill_pid(&mut self, pid: u32) {
        if let Some(pos) = self.children.iter().position(|c| c.id() == pid) {
            let mut child = self.children.remove(pos);
            terminate_child(&mut child);
        }
    }

    /// Terminate only the children this process spawned (no name-based kills).
    pub fn terminate_remaining(&mut self) {
        let mut children = std::mem::take(&mut self.children);
        for child in &mut children {
            terminate_child(child);
        }
        drop(children);
        self.logs.clear();
    }

    pub fn kill_all(&mut self) {
        self.terminate_remaining();
        kill_by_name(&["live555MediaServer", "rtflow-server", "ffmpeg"]);
    }

    pub fn alive(&mut self, pid: u32) -> bool {
        self.children
            .iter_mut()
            .find(|c| c.id() == pid)
            .map(|c| matches!(c.try_wait(), Ok(None)))
            .unwrap_or(false)
    }
}

pub fn port_connectable(port: u16) -> bool {
    let addr = ("127.0.0.1", port);
    match addr.to_socket_addrs() {
        Ok(mut addrs) => match addrs.next() {
            Some(sa) => TcpStream::connect_timeout(&sa, Duration::from_millis(500)).is_ok(),
            None => false,
        },
        Err(_) => false,
    }
}

/// True while a TIME_WAIT socket still occupies the IPv4 port. A listener
/// created with SO_REUSEADDR (std TcpListener) binds fine over TIME_WAIT, so
/// the probe-bind alone is a false positive — live555MediaServer binds
/// without reuse and falls back to IPv6-only in that state.
fn port_in_time_wait(port: u16) -> bool {
    let Ok(text) = std::fs::read_to_string("/proc/net/tcp") else {
        return false;
    };
    let hex = format!("{port:04X}");
    for line in text.lines().skip(1) {
        let mut f = line.split_whitespace();
        let _sl = f.next();
        let Some(local) = f.next() else { continue };
        let _rem = f.next();
        let state = f.next();
        if local.rsplit(':').next() == Some(hex.as_str()) && state == Some("06") {
            return true;
        }
    }
    false
}

pub fn wait_free(port: u16) -> bool {
    for _ in 0..120 {
        if !port_connectable(port)
            && !port_in_time_wait(port)
            && TcpListener::bind(("127.0.0.1", port)).is_ok()
        {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    eprintln!("port {port} still in use");
    false
}

pub fn spawn_server_checked(procs: &mut Procs, argv: &[String], log_path: &Path, port: u16) -> u32 {
    for _ in 0..3 {
        let pid = procs.spawn(argv, log_path, None);
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if !procs.alive(pid) {
                break;
            }
            if port_connectable(port) {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if procs.alive(pid) && port_connectable(port) {
            return pid;
        }
        procs.kill_all();
        wait_free(port);
    }
    procs.spawn(argv, log_path, None)
}

pub struct Capture {
    pub stdout: String,
    pub timed_out: bool,
}

pub fn run_capture_timeout(argv: &[String], timeout: Duration, cwd: Option<&Path>) -> Capture {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", argv[0]));
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut out) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    }
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    terminate_direct_kill(&mut child);
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    let stdout = rx
        .recv_timeout(Duration::from_secs(2))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    Capture { stdout, timed_out }
}

pub fn run_to_log_timeout(
    argv: &[String],
    log_path: &Path,
    timeout: Duration,
    cwd: Option<&Path>,
) -> i32 {
    let log = File::create(log_path).expect("create log file");
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdout(Stdio::from(log.try_clone().expect("clone log")))
        .stderr(Stdio::from(log));
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", argv[0]));
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code().unwrap_or(-1),
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_direct_kill(&mut child);
                    return 124;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return -1,
        }
    }
}

/// Run a command to completion (no timeout), stdout+stderr merged into the
/// log file. Returns the exit code, or 1 when the command cannot start.
pub fn run_status_to_log(argv: &[String], log_path: &Path, cwd: Option<&Path>) -> i32 {
    let Ok(log) = File::create(log_path) else {
        return 1;
    };
    let Ok(stdout) = log.try_clone() else {
        return 1;
    };
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(log));
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    match cmd.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(_) => 1,
    }
}

pub fn tail_lines(path: &Path, count: usize) -> Vec<String> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            let start = lines.len().saturating_sub(count);
            lines[start..].to_vec()
        }
        Err(_) => Vec::new(),
    }
}

pub fn print_tail(path: &Path, count: usize) {
    for line in tail_lines(path, count) {
        println!("{line}");
    }
}

pub fn stream_codecs(ffprobe: &str, url: &str) -> String {
    let cap = run_capture_timeout(
        &[
            ffprobe.to_string(),
            "-v".into(),
            "error".into(),
            "-read_intervals".into(),
            "%+#30".into(),
            "-show_entries".into(),
            "stream=codec_name".into(),
            "-of".into(),
            "csv=p=0".into(),
            url.to_string(),
        ],
        Duration::from_secs(15),
        None,
    );
    if cap.timed_out {
        String::new()
    } else {
        cap.stdout
    }
}

pub fn last_frame_count(text: &str) -> usize {
    let mut result = 0usize;
    let mut rest = text;
    while let Some(pos) = rest.find("frame=") {
        let after = &rest[pos + 6..];
        let digits: String = after
            .chars()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = digits.parse::<usize>() {
            result = n;
        }
        rest = &rest[pos + 6..];
    }
    result
}

fn last_time_secs(text: &str) -> f64 {
    let Some(pos) = text.rfind("time=") else {
        return 0.0;
    };
    let after = &text[pos + 5..];
    let token: String = after.chars().take_while(|c| !c.is_whitespace()).collect();
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 3 {
        return 0.0;
    }
    let h: f64 = parts[0].parse().unwrap_or(0.0);
    let m: f64 = parts[1].parse().unwrap_or(0.0);
    let s: f64 = parts[2].parse().unwrap_or(0.0);
    h * 3600.0 + m * 60.0 + s
}

pub fn decodable_count(
    ffmpeg: &str,
    url: &str,
    log_path: &Path,
    t_arg: &str,
    timeout: Duration,
) -> (usize, f64) {
    let _ = run_to_log_timeout(
        &[
            ffmpeg.to_string(),
            "-hide_banner".into(),
            "-loglevel".into(),
            "info".into(),
            "-rtsp_transport".into(),
            "tcp".into(),
            "-i".into(),
            url.to_string(),
            "-t".into(),
            t_arg.to_string(),
            "-f".into(),
            "null".into(),
            "-".into(),
        ],
        log_path,
        timeout,
        None,
    );
    let text = std::fs::read(log_path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    (last_frame_count(&text), last_time_secs(&text))
}

pub fn wait_publish(ffprobe: &str, url: &str) -> bool {
    for _ in 0..20 {
        let cap = run_capture_timeout(
            &[
                ffprobe.to_string(),
                "-v".into(),
                "error".into(),
                "-read_intervals".into(),
                "%+#30".into(),
                "-rtsp_transport".into(),
                "tcp".into(),
                "-show_entries".into(),
                "stream=codec_name".into(),
                "-of".into(),
                "csv=p=0".into(),
                url.to_string(),
            ],
            Duration::from_secs(6),
            None,
        );
        if !cap.timed_out && !cap.stdout.trim().is_empty() {
            return true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    false
}

pub fn probe_codecs(ffprobe: &str, url: &str) -> String {
    let cap = run_capture_timeout(
        &[
            ffprobe.to_string(),
            "-v".into(),
            "error".into(),
            "-read_intervals".into(),
            "%+#30".into(),
            "-rtsp_transport".into(),
            "tcp".into(),
            "-show_entries".into(),
            "stream=codec_name".into(),
            "-of".into(),
            "csv=p=0".into(),
            url.to_string(),
        ],
        Duration::from_secs(12),
        None,
    );
    if cap.timed_out {
        return String::new();
    }
    cap.stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Debug)]
pub enum HttpError {
    Down,
    Http,
}

pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

fn parse_http_url(url: &str) -> Option<(String, u16, String, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = &stripped[..end];
        let after = &stripped[end + 1..];
        let port = after
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(80);
        (host.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        match p.parse::<u16>() {
            Ok(port) => (h.to_string(), port),
            Err(_) => (authority.to_string(), 80),
        }
    } else {
        (authority.to_string(), 80)
    };
    Some((host, port, authority.to_string(), path.to_string()))
}

pub fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

#[allow(clippy::while_let_loop)]
fn decode_chunked(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(line_end_rel) = data[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let line = String::from_utf8_lossy(&data[pos..pos + line_end_rel]);
        let size_str = line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_str, 16) else {
            break;
        };
        pos += line_end_rel + 2;
        if size == 0 {
            break;
        }
        if data.len() - pos < size {
            out.extend_from_slice(&data[pos..]);
            break;
        }
        out.extend_from_slice(&data[pos..pos + size]);
        pos += size + 2; // payload + CRLF
    }
    out
}

/// True when the response headers are complete and the body is fully present
/// (Content-Length satisfied, or terminal chunk seen), so keep-alive servers
/// that ignore `Connection: close` do not stall us until the deadline.
fn http_response_complete(raw: &[u8]) -> bool {
    let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "content-length" {
                content_length = v.parse().ok();
            } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let rest = &raw[header_end + 4..];
    if chunked {
        rest.starts_with(b"0\r\n\r\n") || rest.windows(5).any(|w| w == b"\r\n0\r\n\r\n")
    } else if let Some(len) = content_length {
        rest.len() >= len
    } else {
        false
    }
}

pub fn http_get(url: &str, timeout: Duration) -> Result<HttpResponse, HttpError> {
    let Some((host, port, authority, path)) = parse_http_url(url) else {
        return Err(HttpError::Down);
    };
    let mut addrs = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|_| HttpError::Down)?;
    let addr = addrs.next().ok_or(HttpError::Down)?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).map_err(|_| HttpError::Down)?;
    let deadline = Instant::now() + timeout;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|_| HttpError::Down)?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 65536];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(HttpError::Down);
        }
        stream
            .set_read_timeout(Some(remaining.min(Duration::from_secs(5))))
            .ok();
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if http_response_complete(&raw) {
                    break;
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if Instant::now() >= deadline {
                    return Err(HttpError::Down);
                }
            }
            Err(_) => return Err(HttpError::Down),
        }
    }
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or(HttpError::Down)?;
    let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut headers = std::collections::HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    if status >= 400 {
        return Err(HttpError::Http);
    }
    let rest = &raw[header_end + 4..];
    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(rest)
    } else if let Some(len) = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        rest[..len.min(rest.len())].to_vec()
    } else {
        rest.to_vec()
    };
    Ok(HttpResponse { status, body })
}

pub fn http_get_file(url: &str, dest: &Path, timeout: Duration) -> bool {
    match http_get(url, timeout) {
        Ok(resp) => std::fs::write(dest, resp.body).is_ok(),
        Err(_) => false,
    }
}

pub fn wait_http(url: &str, tries: usize) -> bool {
    for _ in 0..tries {
        match http_get(url, Duration::from_secs(5)) {
            Ok(_) => return true,
            Err(HttpError::Http) => return true,
            Err(HttpError::Down) => {}
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    false
}

pub fn http_get_text(url: &str, timeout: Duration) -> Result<String, HttpError> {
    http_get(url, timeout).map(|r| String::from_utf8_lossy(&r.body).into_owned())
}
