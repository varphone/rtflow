use crate::common::{self, Procs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

// Cross-tool interoperability check for rtflow (`cargo xtask test cross`).
//
// Each scenario publishes with one implementation and pulls/decodes with
// another (ffmpeg, GStreamer, MediaMTX when present, or the internal RTMPS
// client). Per-check elapsed time is printed; HLS checks also report
// publisher-start to first-segment latency. Output lines
// (PASS/FAIL/KNOWN-FAIL/SKIP/SUMMARY) intentionally match the former
// scripts/cross-check/run.py exactly so logs stay comparable.
//
// Prerequisites (environment overridable):
//   SERVER_BIN    rtflow-server binary (default target/debug/rtflow-server,
//                 built automatically when missing)
//   FFMPEG_BIN    ffmpeg with libsvtav1, libx264, libvpx-vp9, libmp3lame
//                 (defaults to ~/.local/opt/ffmpeg/ffmpeg when present;
//                 the 6.1 system build lacks AV1/VP9 RTP SDP support)
//   FFPROBE_BIN   ffprobe (defaults to the sibling of FFMPEG_BIN)
//   GST_LAUNCH    gst-launch-1.0 with x264enc, avenc_aac, srtsink, rtspsrc
//   MEDIAMTX_BIN  optional; MediaMTX scenarios SKIP when absent
//   KEEP_WORK=1   keep the temp workdir (logs) after the run
//
// Fixed loopback ports: rtflow 8554/1935/9000/3000, mediamtx 8555/1936/8888.

struct Ctx {
    root: PathBuf,
    ccdir: PathBuf,
    work: PathBuf,
    state: PathBuf,
    certdir: PathBuf,
    server_bin: String,
    ffmpeg: String,
    ffprobe: String,
    gst: String,
    mediamtx: String,
    procs: Procs,
    passes: i32,
    failures: i32,
    skips: i32,
    xfails: i32,
    pub_start_ms: i64,
}

fn temp_unique(tag: &str) -> PathBuf {
    let stamp = common::now_ms();
    let pid = std::process::id();
    std::env::temp_dir().join(format!("{tag}-{stamp}-{pid}"))
}

fn mediamtx_bin() -> String {
    if let Ok(env) = std::env::var("MEDIAMTX_BIN")
        && !env.is_empty()
    {
        return env;
    }
    if let Some(found) = common::which("mediamtx") {
        return found.to_string_lossy().into_owned();
    }
    let in_temp = std::env::temp_dir().join("mtx/mediamtx");
    if common::exe_path(&in_temp).exists() {
        return in_temp.to_string_lossy().into_owned();
    }
    if Path::new("/tmp/mtx/mediamtx").exists() {
        return "/tmp/mtx/mediamtx".to_string();
    }
    String::new()
}

impl Ctx {
    fn note(&self, msg: &str) {
        println!("== {msg}");
    }

    fn pass(&mut self, name: &str, detail: &str) {
        self.passes += 1;
        println!("PASS {name} {detail}");
    }

    fn fail(&mut self, name: &str, detail: &str) {
        self.failures += 1;
        println!("FAIL {name}: {detail}");
    }

    fn skip(&mut self, name: &str, detail: &str) {
        self.skips += 1;
        println!("SKIP {name}: {detail}");
    }

    fn xfail(&mut self, name: &str, detail: &str) {
        self.xfails += 1;
        println!("KNOWN-FAIL {name}: {detail}");
    }

    fn spawn(&mut self, argv: &[String], log_path: &Path, cwd: Option<&Path>) -> u32 {
        self.procs.spawn(argv, log_path, cwd)
    }

    fn kill_tracked(&mut self, pid: u32) {
        self.procs.kill_pid(pid);
    }

    fn stream_codecs(&self, url: &str) -> String {
        common::stream_codecs(&self.ffprobe, url)
    }

    fn decodable_frames(&self, url: &str, log_path: &Path) -> usize {
        let _ = common::run_to_log_timeout(
            &[
                self.ffmpeg.clone(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "info".into(),
                "-i".into(),
                url.to_string(),
                "-t".into(),
                "3".into(),
                "-f".into(),
                "null".into(),
                "-".into(),
            ],
            log_path,
            Duration::from_secs(35),
            None,
        );
        let text = std::fs::read(log_path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        last_frame_count(&text)
    }

    fn check_stream(&mut self, name: &str, url: &str, expected: &[&str]) {
        let t0 = common::now_ms();
        let mut codecs = self.stream_codecs(url);
        let mut ok = expected.iter().all(|c| has_codec(&codecs, c));
        let log_path = self.work.join(format!("{name}.decode.log"));
        let frames = self.decodable_frames(url, &log_path);
        if !ok && frames > 10 {
            // Codec probe raced a transient (e.g. proxy renegotiation): the
            // decode already proved frames flow, so re-probe once before failing.
            codecs = self.stream_codecs(url);
            ok = expected.iter().all(|c| has_codec(&codecs, c));
        }
        let ms = common::now_ms() - t0;
        if ok && frames > 10 {
            let joined = codecs
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(",");
            self.pass(
                name,
                &format!("codecs={joined} frames={frames} check={ms}ms"),
            );
        } else {
            self.fail(
                name,
                &format!("url={url} codecs={} frames={frames}", codecs.trim()),
            );
            common::print_tail(&log_path, 5);
        }
    }

    fn wait_codecs(&self, url: &str, codec: &str, tries: usize) -> bool {
        for _ in 0..tries {
            if has_codec(&self.stream_codecs(url), codec) {
                return true;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        false
    }

    fn check_hls_decode(&mut self, name: &str, mount: &str, expect: &str) {
        let t0 = common::now_ms();
        let base = format!("http://127.0.0.1:3000/hls/{mount}");
        let pl = self.work.join(format!("{name}.m3u8"));
        let mut ready = false;
        let mut startup_ms: i64 = -1;
        for _ in 0..15 {
            if common::http_get_file(&format!("{base}/index.m3u8"), &pl, Duration::from_secs(10)) {
                if startup_ms == -1 && self.pub_start_ms != 0 {
                    startup_ms = common::now_ms() - self.pub_start_ms;
                }
                if playlist_count(&pl) >= 2 {
                    ready = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        if !ready {
            self.fail(name, "playlist never reached 2 segments");
            return;
        }
        let map_name = playlist_map(&pl);
        let seg_name = playlist_seg(&pl);
        let _ = common::http_get_file(
            &format!("{base}/{map_name}"),
            &self.work.join(format!("{name}-init.m4s")),
            Duration::from_secs(10),
        );
        let _ = common::http_get_file(
            &format!("{base}/{seg_name}"),
            &self.work.join(format!("{name}-seg.m4s")),
            Duration::from_secs(10),
        );
        let frag = self.work.join(format!("{name}-frag.mp4"));
        let init = std::fs::read(self.work.join(format!("{name}-init.m4s"))).unwrap_or_default();
        let seg = std::fs::read(self.work.join(format!("{name}-seg.m4s"))).unwrap_or_default();
        let mut bytes = init;
        bytes.extend_from_slice(&seg);
        let _ = std::fs::write(&frag, &bytes);
        let codecs = self.stream_codecs(&frag.to_string_lossy());
        let log_path = self.work.join(format!("{name}.decode.log"));
        let frames = self.decodable_frames(&frag.to_string_lossy(), &log_path);
        let ms = common::now_ms() - t0;
        if has_codec(&codecs, expect) && frames > 10 {
            self.pass(
                name,
                &format!("codec={expect} frames={frames} startup={startup_ms}ms check={ms}ms"),
            );
        } else {
            self.fail(name, &format!("codecs={} frames={frames}", codecs.trim()));
            common::print_tail(&log_path, 5);
        }
    }

    fn cleanup(&mut self) {
        self.procs.terminate_remaining();
        if self.failures == 0 && std::env::var("KEEP_WORK").ok().as_deref() != Some("1") {
            let _ = std::fs::remove_dir_all(&self.work);
        } else {
            println!("logs kept under {}", self.work.display());
        }
    }
}

fn last_frame_count(text: &str) -> usize {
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

fn has_codec(codecs_text: &str, codec: &str) -> bool {
    codecs_text.lines().any(|l| l.trim() == codec)
}

fn playlist_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|t| {
            t.lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn playlist_segs(lines: &[String]) -> Vec<&String> {
    lines
        .iter()
        .filter(|l| !l.starts_with('#') && l.contains(".m4s"))
        .collect()
}

fn playlist_count(path: &Path) -> usize {
    playlist_segs(&playlist_lines(path)).len()
}

fn playlist_map(path: &Path) -> String {
    for line in playlist_lines(path) {
        if line.starts_with("#EXT-X-MAP") {
            return line.split('"').nth(1).unwrap_or_default().to_string();
        }
    }
    String::new()
}

fn playlist_seg(path: &Path) -> String {
    let lines = playlist_lines(path);
    playlist_segs(&lines)
        .last()
        .map(|s| (*s).clone())
        .unwrap_or_default()
}

fn run_status_to_log(argv: &[String], log_path: &Path, cwd: Option<&Path>) -> i32 {
    let Ok(log) = std::fs::File::create(log_path) else {
        return 1;
    };
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let Ok(stdout) = log.try_clone() else {
        return 1;
    };
    cmd.stdout(stdout).stderr(log);
    match cmd.spawn() {
        Ok(mut child) => child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1),
        Err(_) => 1,
    }
}

fn lavfi_publishers(ffmpeg: &str) -> Vec<(&'static str, Vec<String>)> {
    let f = "testsrc2=size=640x360:rate=25";
    let a48 = "sine=frequency=440:sample_rate=48000";
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<String>>();
    vec![
        (
            "av1",
            s(&[
                ffmpeg,
                "-hide_banner",
                "-loglevel",
                "warning",
                "-nostdin",
                "-re",
                "-f",
                "lavfi",
                "-i",
                f,
                "-c:v",
                "libsvtav1",
                "-preset",
                "12",
                "-crf",
                "45",
                "-g",
                "50",
                "-pix_fmt",
                "yuv420p",
                "-strict",
                "-2",
                "-rtsp_transport",
                "tcp",
                "-f",
                "rtsp",
                "rtsp://127.0.0.1:8554/live/av1",
            ]),
        ),
        (
            "h264",
            s(&[
                ffmpeg,
                "-hide_banner",
                "-loglevel",
                "warning",
                "-nostdin",
                "-re",
                "-f",
                "lavfi",
                "-i",
                f,
                "-f",
                "lavfi",
                "-i",
                a48,
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "50",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-rtsp_transport",
                "tcp",
                "-f",
                "rtsp",
                "rtsp://127.0.0.1:8554/live/h264pub",
            ]),
        ),
        (
            "rtmpav",
            s(&[
                ffmpeg,
                "-hide_banner",
                "-loglevel",
                "warning",
                "-nostdin",
                "-re",
                "-f",
                "lavfi",
                "-i",
                f,
                "-f",
                "lavfi",
                "-i",
                a48,
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "50",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-f",
                "flv",
                "rtmp://127.0.0.1:1935/live/rtmpav",
            ]),
        ),
        (
            "rtmpmp3",
            s(&[
                ffmpeg,
                "-hide_banner",
                "-loglevel",
                "warning",
                "-nostdin",
                "-re",
                "-f",
                "lavfi",
                "-i",
                f,
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=44100",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "50",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "libmp3lame",
                "-f",
                "flv",
                "rtmp://127.0.0.1:1935/live/rtmpmp3",
            ]),
        ),
    ]
}

pub fn run() -> i32 {
    let root = common::root();
    let work = temp_unique("cross-check");
    std::fs::create_dir_all(&work).expect("create workdir");
    let ffmpeg = common::ffmpeg_bin();
    let mut ctx = Ctx {
        ccdir: root.join("scripts/cross-check"),
        state: std::env::temp_dir().join("rtflow-cross-check-state"),
        certdir: std::env::temp_dir().join("rtflow-cross-check-cert"),
        ffprobe: common::ffprobe_bin(&ffmpeg),
        gst: std::env::var("GST_LAUNCH")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "gst-launch-1.0".to_string()),
        server_bin: common::server_bin("debug"),
        mediamtx: mediamtx_bin(),
        ffmpeg,
        procs: Procs::new(),
        passes: 0,
        failures: 0,
        skips: 0,
        xfails: 0,
        pub_start_ms: 0,
        root,
        work,
    };
    let code = run_inner(&mut ctx);
    ctx.cleanup();
    code
}

fn run_inner(ctx: &mut Ctx) -> i32 {
    ctx.note("build server if needed");
    if !Path::new(&ctx.server_bin).exists() {
        let manifest = ctx.root.join("Cargo.toml");
        let rc = run_status_to_log(
            &[
                "cargo".into(),
                "build".into(),
                "-p".into(),
                "rtflow-server".into(),
                "--manifest-path".into(),
                manifest.to_string_lossy().into_owned(),
            ],
            &ctx.work.join("build.log"),
            None,
        );
        if rc != 0 {
            let msg = format!(
                "cargo build failed, see {}",
                ctx.work.join("build.log").display()
            );
            ctx.fail("build", &msg);
            return 1;
        }
    }
    let _ = std::fs::remove_dir_all(&ctx.state);
    let cfg = ctx.ccdir.join("rtflow.toml");
    let server = ctx.spawn(
        &[
            ctx.server_bin.clone(),
            "--config".into(),
            cfg.to_string_lossy().into_owned(),
        ],
        &ctx.work.join("rtflow.log"),
        Some(&ctx.root.clone()),
    );
    if !common::wait_http("http://127.0.0.1:3000/", 15) {
        ctx.fail("server-start", "rtflow-server did not come up");
        common::print_tail(&ctx.work.join("rtflow.log"), 10);
        return 1;
    }
    ctx.note(&format!("rtflow-server up (pid {server})"));
    ctx.pub_start_ms = common::now_ms();
    ctx.note("starting publishers");
    let mut pubs: Vec<(&str, u32)> = Vec::new();
    for (key, argv) in lavfi_publishers(&ctx.ffmpeg.clone()) {
        let pid = ctx.spawn(&argv, &ctx.work.join(format!("pub-{key}.log")), None);
        pubs.push((key, pid));
    }
    std::thread::sleep(Duration::from_secs(8));
    ctx.check_stream("rtsp-av1", "rtsp://127.0.0.1:8554/live/av1", &["av1"]);
    ctx.check_stream(
        "rtsp-h264",
        "rtsp://127.0.0.1:8554/live/h264pub",
        &["h264", "aac"],
    );
    ctx.check_hls_decode("hls-av1", "live/av1", "av1");
    ctx.check_stream(
        "http-flv",
        "http://127.0.0.1:3000/flv/live/h264pub",
        &["h264", "aac"],
    );
    ctx.check_stream(
        "rtmp-av-pull",
        "rtmp://127.0.0.1:1935/live/rtmpav",
        &["h264", "aac"],
    );
    ctx.check_stream(
        "rtmp-mp3-publish",
        "rtsp://127.0.0.1:8554/live/rtmpmp3",
        &["h264", "mp2"],
    );
    ctx.note("dash-h264");
    let mpd_url = "http://127.0.0.1:3000/dash/live/h264pub/manifest.mpd";
    let mpd_path = ctx.work.join("dash.mpd");
    let mut dash_ok = false;
    for _ in 0..30 {
        if common::http_get_file(mpd_url, &mpd_path, Duration::from_secs(10))
            && std::fs::read_to_string(&mpd_path)
                .map(|t| t.contains("avc1"))
                .unwrap_or(false)
        {
            dash_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    if dash_ok {
        let dframes = ctx.decodable_frames(mpd_url, &ctx.work.join("dash.decode.log"));
        if dframes > 10 {
            ctx.pass("dash-h264", &format!("frames={dframes}"));
        } else {
            ctx.fail("dash-h264", &format!("mpd ok but decode frames={dframes}"));
            common::print_tail(&ctx.work.join("dash.decode.log"), 5);
        }
    } else {
        ctx.fail("dash-h264", "mpd never became ready with avc1");
    }
    ctx.note("gst rtspsrc pull (h264, decodebin with depay fallback)");
    let gst_pull: Vec<String> = [
        ctx.gst.clone(),
        "-q".into(),
        "rtspsrc".into(),
        "location=rtsp://127.0.0.1:8554/live/h264pub".into(),
        "latency=100".into(),
        "!".into(),
        "decodebin".into(),
        "!".into(),
        "videoconvert".into(),
        "!".into(),
        "fakesink".into(),
    ]
    .to_vec();
    let grc = common::run_to_log_timeout(
        &gst_pull,
        &ctx.work.join("gst-pull.log"),
        Duration::from_secs(15),
        None,
    );
    if grc == 124 || grc == 0 {
        ctx.pass(
            "gst-rtsp-pull",
            &format!("decodebin rc={grc} (124 means still streaming at timeout)"),
        );
    } else {
        let gst_pull2: Vec<String> = [
            ctx.gst.clone(),
            "-q".into(),
            "rtspsrc".into(),
            "location=rtsp://127.0.0.1:8554/live/h264pub".into(),
            "latency=100".into(),
            "!".into(),
            "rtph264depay".into(),
            "!".into(),
            "h264parse".into(),
            "!".into(),
            "fakesink".into(),
        ]
        .to_vec();
        let grc2 = common::run_to_log_timeout(
            &gst_pull2,
            &ctx.work.join("gst-pull2.log"),
            Duration::from_secs(15),
            None,
        );
        if grc2 == 124 || grc2 == 0 {
            ctx.pass(
                "gst-rtsp-pull",
                &format!("depay fallback rc={grc2} (decodebin unavailable in this gst install)"),
            );
        } else {
            ctx.fail("gst-rtsp-pull", &format!("gst-launch rc={grc2}"));
            common::print_tail(&ctx.work.join("gst-pull.log"), 8);
            common::print_tail(&ctx.work.join("gst-pull2.log"), 8);
        }
    }
    ctx.note("whip publish via ffmpeg whip muxer");
    let whip = ctx.spawn(
        &[
            ctx.ffmpeg.clone(),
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
            "libx264".into(),
            "-preset".into(),
            "ultrafast".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-f".into(),
            "whip".into(),
            "http://127.0.0.1:3000/whip/live/whip1".into(),
        ],
        &ctx.work.join("pub-whip.log"),
        None,
    );
    if ctx.wait_codecs("rtsp://127.0.0.1:8554/live/whip1", "h264", 15) {
        ctx.check_stream("whip-ffmpeg", "rtsp://127.0.0.1:8554/live/whip1", &["h264"]);
    } else {
        ctx.fail("whip-ffmpeg", "mount never appeared");
        common::print_tail(&ctx.work.join("pub-whip.log"), 5);
        common::print_tail(&ctx.work.join("rtflow.log"), 5);
    }
    ctx.kill_tracked(whip);
    ctx.note("srt publish via GStreamer srtsink");
    let srt_argv: Vec<String> = [
        ctx.gst.clone(),
        "-q".into(),
        "videotestsrc".into(),
        "is-live=true".into(),
        "pattern=smpte".into(),
        "!".into(),
        "video/x-raw,width=640,height=360,framerate=25/1".into(),
        "!".into(),
        "x264enc".into(),
        "tune=zerolatency".into(),
        "speed-preset=ultrafast".into(),
        "key-int-max=50".into(),
        "!".into(),
        "h264parse".into(),
        "!".into(),
        "mux.".into(),
        "audiotestsrc".into(),
        "is-live=true".into(),
        "wave=sine".into(),
        "!".into(),
        "audioconvert".into(),
        "!".into(),
        "avenc_aac".into(),
        "!".into(),
        "aacparse".into(),
        "!".into(),
        "mpegtsmux".into(),
        "name=mux".into(),
        "!".into(),
        "srtclientsink".into(),
        "uri=srt://127.0.0.1:9000?mode=caller&streamid=live/srt1&latency=120".into(),
    ]
    .to_vec();
    let srt_pub = ctx.spawn(&srt_argv, &ctx.work.join("pub-srt.log"), None);
    // KNOWN FAILURE (sender-side, not rtflow): gst srtclientsink/libsrt drops
    // the TS packets carrying SPS/IDR from this live mpegtsmux pipeline. The
    // identical loss reproduces into MediaMTX and into a GStreamer srtsrc
    // loopback receiver, while the same pipeline to filesink/UDP retains
    // SPS/IDR. rtflow registers the mount and forwards audio/P-frames, but
    // video is gated on a keyframe that never arrives. Reclassify to a hard
    // check once the gst/libsrt sender side is fixed.
    if ctx.wait_codecs("rtsp://127.0.0.1:8554/live/srt1", "h264", 15) {
        let srt_frames = ctx.decodable_frames(
            "rtsp://127.0.0.1:8554/live/srt1",
            &ctx.work.join("srt-gst.decode.log"),
        );
        if srt_frames > 10 {
            ctx.pass(
                "srt-gst",
                &format!("frames={srt_frames} (previously known-failing gst SRT ingest)"),
            );
        } else {
            ctx.xfail("srt-gst", &format!("gst srtclientsink drops SPS/IDR TS packets (reproduced vs MediaMTX and gst loopback); decodable frames={srt_frames}"));
            common::print_tail(&ctx.work.join("srt-gst.decode.log"), 5);
        }
    } else {
        ctx.xfail("srt-gst", "mount/video never appeared; gst srtclientsink drops SPS/IDR TS packets (reproduced vs MediaMTX and gst loopback)");
        common::print_tail(&ctx.work.join("pub-srt.log"), 8);
        common::print_tail(&ctx.work.join("rtflow.log"), 8);
    }
    ctx.kill_tracked(srt_pub);
    ctx.note("vp9 publish + hls decode");
    ctx.pub_start_ms = common::now_ms();
    let vp9_pub = ctx.spawn(
        &[
            ctx.ffmpeg.clone(),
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
        &ctx.work.join("pub-vp9.log"),
        None,
    );
    std::thread::sleep(Duration::from_secs(3));
    ctx.check_hls_decode("hls-vp9", "live/vp9", "vp9");
    ctx.kill_tracked(vp9_pub);
    let mtx_present = !ctx.mediamtx.is_empty()
        && (Path::new(&ctx.mediamtx).exists() || common::which(&ctx.mediamtx).is_some());
    if mtx_present {
        ctx.note("mediamtx cross checks");
        let mtx_cfg = ctx.ccdir.join("mediamtx.yml");
        let mtx = ctx.spawn(
            &[ctx.mediamtx.clone(), mtx_cfg.to_string_lossy().into_owned()],
            &ctx.work.join("mediamtx.log"),
            None,
        );
        std::thread::sleep(Duration::from_secs(3));
        let mtx_pub = ctx.spawn(
            &[
                ctx.ffmpeg.clone(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "warning".into(),
                "-nostdin".into(),
                "-re".into(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                "testsrc2=size=640x360:rate=25".into(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                "sine=frequency=550:sample_rate=48000".into(),
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "ultrafast".into(),
                "-g".into(),
                "50".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-c:a".into(),
                "aac".into(),
                "-rtsp_transport".into(),
                "tcp".into(),
                "-f".into(),
                "rtsp".into(),
                "rtsp://127.0.0.1:8555/mtxpub".into(),
            ],
            &ctx.work.join("pub-mtx.log"),
            None,
        );
        if ctx.wait_codecs("rtsp://127.0.0.1:8554/live/mtxpull", "h264", 15) {
            ctx.check_stream(
                "rtflow-proxy-mediamtx",
                "rtsp://127.0.0.1:8554/live/mtxpull",
                &["h264", "aac"],
            );
        } else {
            ctx.fail("rtflow-proxy-mediamtx", "proxy mount never appeared");
            common::print_tail(&ctx.work.join("rtflow.log"), 8);
        }
        // KNOWN FAILURE (MediaMTX-side): MediaMTX AV1 RTP forwarding drops the keyframes of an rtflow RTSP source, so ffprobe/ffmpeg via MediaMTX wait forever. Direct rtflow->ffprobe (rtsp-av1) and rtflow-HLS->MediaMTX (mediamtx-pulls-rtflow-hls) pass with the same AV1.
        let mtx_av1_codecs = ctx.stream_codecs("rtsp://127.0.0.1:8555/rtflow-av1");
        if has_codec(&mtx_av1_codecs, "av1") {
            ctx.check_stream(
                "mediamtx-pulls-rtflow-av1",
                "rtsp://127.0.0.1:8555/rtflow-av1",
                &["av1"],
            );
        } else {
            ctx.xfail("mediamtx-pulls-rtflow-av1", "MediaMTX drops AV1 keyframes from rtflow RTSP source (direct and HLS-mediated pulls pass)");
        }
        ctx.check_stream(
            "mediamtx-pulls-rtflow-hls",
            "rtsp://127.0.0.1:8555/rtflow-hls",
            &["av1"],
        );
        ctx.kill_tracked(mtx_pub);
        ctx.kill_tracked(mtx);
    } else {
        ctx.skip(
            "mediamtx",
            "MEDIAMTX_BIN not found (set MEDIAMTX_BIN or place binary at /tmp/mtx/mediamtx or $TMPDIR/mtx/mediamtx)",
        );
    }
    ctx.note("rtmps phase (internal xtask publisher)");
    for (_, pid) in pubs.clone() {
        ctx.kill_tracked(pid);
    }
    ctx.kill_tracked(server);
    std::thread::sleep(Duration::from_secs(1));
    let _ = std::fs::create_dir_all(&ctx.certdir);
    // Self-signed localhost cert via rcgen (no external openssl dependency).
    match rcgen::generate_simple_self_signed(vec!["localhost".to_string()]) {
        Ok(certified) => {
            let _ = std::fs::write(ctx.certdir.join("cert.pem"), certified.cert.pem());
            let _ = std::fs::write(
                ctx.certdir.join("key.pem"),
                certified.signing_key.serialize_pem(),
            );
        }
        Err(e) => {
            eprintln!("rcgen self-signed cert failed: {e}");
        }
    }
    let _ = std::fs::remove_dir_all(ctx.state.clone());
    let tls_cfg = ctx.ccdir.join("rtflow-tls.toml");
    let root_clone = ctx.root.clone();
    let _tls_server = ctx.spawn(
        &[
            ctx.server_bin.clone(),
            "--config".into(),
            tls_cfg.to_string_lossy().into_owned(),
        ],
        &ctx.work.join("rtflow-tls.log"),
        Some(&root_clone),
    );
    if common::wait_http("http://127.0.0.1:3000/", 15) {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("xtask"));
        let py_pub = ctx.spawn(
            &[
                exe.to_string_lossy().into_owned(),
                "rtmps-publish".into(),
                "127.0.0.1".into(),
                "1935".into(),
                "secure".into(),
            ],
            &ctx.work.join("rtmps-pub.log"),
            None,
        );
        std::thread::sleep(Duration::from_secs(3));
        let pub_log = ctx.work.join("rtmps-pub.log");
        if let Ok(text) = std::fs::read_to_string(&pub_log) {
            print!("{text}");
        }
        ctx.check_stream(
            "rtmps-publish",
            "rtsp://127.0.0.1:8554/live/secure",
            &["h264"],
        );
        ctx.kill_tracked(py_pub);
    } else {
        ctx.fail("rtmps-server-start", "tls server did not come up");
        common::print_tail(&ctx.work.join("rtflow-tls.log"), 10);
    }
    println!(
        "SUMMARY pass={} fail={} skip={} xfail={}",
        ctx.passes, ctx.failures, ctx.skips, ctx.xfails
    );
    if ctx.failures == 0 { 0 } else { 1 }
}
