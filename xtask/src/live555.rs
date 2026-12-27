use crate::common::{self, Procs};
use crate::dialog;
use std::io::{Read as _, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

// RTSP completeness/correctness check of rtflow against live555 (official
// test programs); `cargo xtask test live555`. Port of the former
// scripts/rtsp-live555-check/run.py (+ dialog.py/assert_dialog.py/
// auth_probe.py, now crate::dialog). Output lines (PASS/FAIL/XFAIL/SUMMARY)
// intentionally match the Python harness exactly.
//
// Phases:
//   A  live555 self-check (its server + openRTSP client)
//   B  rtflow proxy pull  <- live555MediaServer (containers/codecs/transports)
//   C  openRTSP pull      <- rtflow (ffmpeg publishers, TCP/UDP)
//   D  raw dialogue probes (RTSP methods/transports/errors, both servers)
//   E  rtflow Digest auth dialogue (live555MediaServer has no auth mode)
//
// Environment overrides: LIVE555_DIR, LIVE555_TARBALL_URL, FFMPEG_BIN,
// FFPROBE_BIN, SERVER_BIN, KEEP_WORK=1. Fixed loopback ports:
// live555MediaServer always binds 8554; rtflow phases reuse 8554 sequentially
// (phase B uses 8557 to coexist with live555).

struct Ctx {
    root: PathBuf,
    work: PathBuf,
    live555_dir: PathBuf,
    server_bin: String,
    ffmpeg: String,
    ffprobe: String,
    procs: Procs,
    passes: i32,
    failures: i32,
    xfails: i32,
    l5_host: String,
    l5_urlhost: String,
}

fn temp_unique(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{tag}-{}-{}", common::now_ms(), std::process::id()))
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
        println!("FAIL {name} {detail}");
    }
    fn xfail(&mut self, name: &str, detail: &str) {
        self.xfails += 1;
        println!("XFAIL {name} {detail}");
    }
    fn spawn(&mut self, argv: &[String], log_path: &Path, cwd: Option<&Path>) -> u32 {
        self.procs.spawn(argv, log_path, cwd)
    }
    fn kill_all(&mut self) {
        self.procs.kill_all();
    }
    fn l5_exe(&self, rel: &str) -> PathBuf {
        common::exe_path(&self.live555_dir.join(rel))
    }

    fn ensure_live555(&mut self) -> bool {
        // Default locations are temp-dir based (cross-platform); the legacy
        // /tmp/live555-src/live is still accepted so existing checkouts on
        // this host keep working unchanged.
        let has_binaries = |dir: &Path| {
            common::exe_path(&dir.join("mediaServer/live555MediaServer")).exists()
                && common::exe_path(&dir.join("testProgs/openRTSP")).exists()
        };
        let dir = std::env::var_os("LIVE555_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let primary = std::env::temp_dir().join("live555-src/live");
                let legacy = PathBuf::from("/tmp/live555-src/live");
                if has_binaries(&primary) {
                    primary
                } else if has_binaries(&legacy) {
                    legacy
                } else {
                    primary
                }
            });
        self.live555_dir = dir.clone();
        if has_binaries(&dir) {
            return true;
        }
        if cfg!(windows) {
            eprintln!("live555 auto-build is POSIX-only; set LIVE555_DIR to a prebuilt tree");
            return false;
        }
        let url = std::env::var("LIVE555_TARBALL_URL")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "https://download.live555.com/live.2026.12.26.tar.gz".to_string());
        let build = std::env::temp_dir().join("live555-build-official");
        self.note(&format!("building live555 from {url}"));
        let _ = std::fs::remove_dir_all(&build);
        if std::fs::create_dir_all(&build).is_err() {
            eprintln!("live555 build failed: cannot create {}", build.display());
            return false;
        }
        let tarball = build.join("live.tar.gz");
        if !download_file(&url, &tarball)
            || run_status(
                &["tar".into(), "xzf".into(), "live.tar.gz".into()],
                &build,
                Some(&build.join("extract.log")),
            )
            .is_none()
        {
            eprintln!("live555 build failed: download/extract from {url}");
            return false;
        }
        let live = build.join("live");
        let gmake_platform = if cfg!(target_os = "macos") {
            "macosx"
        } else {
            "linux"
        };
        let ok = run_status(
            &["./genMakefiles".into(), gmake_platform.into()],
            &live,
            None,
        )
        .is_some();
        let jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let ok = ok
            && run_status(
                &["make".into(), format!("-j{jobs}")],
                &live,
                Some(&build.join("make.log")),
            )
            .is_some();
        if !ok {
            eprintln!("live555 build failed");
            return false;
        }
        self.live555_dir = live;
        true
    }

    fn ensure_server(&self) -> bool {
        if Path::new(&self.server_bin).exists() {
            return true;
        }
        Command::new("cargo")
            .args(["build", "--release", "-p", "rtflow-server"])
            .current_dir(&self.root)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn gen_media(&self) -> bool {
        let m = self.work.join("media");
        if std::fs::create_dir_all(&m).is_err() {
            return false;
        }
        let f = "testsrc2=size=640x360:rate=25:duration=6";
        let a = "sine=frequency=440:sample_rate=48000:duration=6";
        let cmds: Vec<Vec<String>> = vec![
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                f.into(),
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "ultrafast".into(),
                "-g".into(),
                "50".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-f".into(),
                "h264".into(),
                "vid_h264.264".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                f.into(),
                "-c:v".into(),
                "libx265".into(),
                "-preset".into(),
                "ultrafast".into(),
                "-g".into(),
                "50".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-f".into(),
                "hevc".into(),
                "vid_h265.265".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                a.into(),
                "-c:a".into(),
                "aac".into(),
                "-f".into(),
                "adts".into(),
                "tone.aac".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                f.into(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                a.into(),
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
                "-shortest".into(),
                "av.mkv".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                f.into(),
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                a.into(),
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
                "-f".into(),
                "mpegts".into(),
                "sample.ts".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                a.into(),
                "-c:a".into(),
                "libmp3lame".into(),
                "-f".into(),
                "mp3".into(),
                "tone.mp3".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                a.into(),
                "-c:a".into(),
                "libopus".into(),
                "-f".into(),
                "ogg".into(),
                "opus.ogg".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                f.into(),
                "-c:v".into(),
                "libvpx".into(),
                "-b:v".into(),
                "400k".into(),
                "-deadline".into(),
                "realtime".into(),
                "-cpu-used".into(),
                "8".into(),
                "-g".into(),
                "50".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "vp8.webm".into(),
            ],
            vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                f.into(),
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-b:v".into(),
                "400k".into(),
                "-deadline".into(),
                "realtime".into(),
                "-cpu-used".into(),
                "8".into(),
                "-g".into(),
                "50".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "sample-vp9.webm".into(),
            ],
        ];
        for args in cmds {
            let mut argv = vec![
                self.ffmpeg.clone(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "error".into(),
                "-y".into(),
            ];
            argv.extend(args);
            let ok = Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(&m)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                return false;
            }
        }
        true
    }

    fn start_live555(&mut self) {
        // live555MediaServer binds 8554 on IPv4+IPv6 normally, but a bind racing
        // TIME_WAIT sockets can leave it on IPv6 only; retry until reachable and
        // record which family answered (l5_host bare, l5_urlhost for URLs).
        self.l5_host = "127.0.0.1".to_string();
        self.l5_urlhost = "127.0.0.1".to_string();
        let server = self.l5_exe("mediaServer/live555MediaServer");
        let media = self.work.join("media");
        for _ in 0..4 {
            common::wait_free(8554);
            self.spawn(
                &[server.to_string_lossy().into_owned()],
                &self.work.join("live555.log"),
                Some(&media),
            );
            // Prefer IPv4: rtflow's proxy client does not reliably pull IPv6
            // literal upstreams, and a v6-only bind is usually a transient
            // TIME_WAIT race — poll v4 a while before accepting v6.
            for _ in 0..8 {
                if l5_probe("127.0.0.1") {
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            for _ in 0..4 {
                if l5_probe("::1") {
                    self.l5_host = "::1".to_string();
                    self.l5_urlhost = "[::1]".to_string();
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            self.kill_all();
            common::wait_free(8554);
        }
        eprintln!("live555MediaServer did not become reachable");
    }

    fn count_dump_frames(&self, dump: &Path) -> usize {
        let cap = common::run_capture_timeout(
            &[
                self.ffprobe.clone(),
                "-v".into(),
                "error".into(),
                "-count_frames".into(),
                "-show_entries".into(),
                "stream=nb_read_frames".into(),
                "-of".into(),
                "csv=p=0".into(),
                dump.to_string_lossy().into_owned(),
            ],
            Duration::from_secs(10),
            None,
        );
        cap.stdout
            .lines()
            .next()
            .and_then(|l| l.trim().parse::<usize>().ok())
            .unwrap_or(0)
    }

    fn phase_a(&mut self) {
        self.note("A: live555 self-check (openRTSP <- live555MediaServer)");
        self.start_live555();
        let d = self.work.join("selfcheck");
        let _ = std::fs::create_dir_all(&d);
        let ortsp = self.l5_exe("testProgs/openRTSP");
        let url = format!("rtsp://{}:8554/vid_h264.264", self.l5_urlhost);
        let rc = common::run_to_log_timeout(
            &[
                ortsp.to_string_lossy().into_owned(),
                "-t".into(),
                "-d".into(),
                "5".into(),
                url,
            ],
            &self.work.join("selfcheck.log"),
            Duration::from_secs(15),
            Some(&d),
        );
        let dump = d.join("video-H264-1");
        let frames = if dump.exists() {
            self.count_dump_frames(&dump)
        } else {
            0
        };
        if rc == 0 && frames > 50 {
            self.pass(
                "live555-selfcheck",
                &format!("openRTSP rc=0 frames={frames}"),
            );
        } else {
            self.fail(
                "live555-selfcheck",
                &format!(
                    "rc={rc} frames={frames} (reference sanity broken; later phases meaningless)"
                ),
            );
        }
        self.kill_all();
        common::wait_free(8554);
    }

    fn phase_b(&mut self) {
        self.note("B: rtflow proxy pull <- live555MediaServer");
        self.start_live555();
        let cfg = self.work.join("rtflow-proxy.toml");
        let state_dir_b = self.work.join("state-b");
        let posix = |p: &Path| p.to_string_lossy().replace('\\', "/");
        let mut text = format!(
            "[server]\nname = \"l5-pull\"\nstate_dir = \"{}\"\n\n[rtsp]\nlisten = \"127.0.0.1:8557\"\n\n[http]\nlisten = \"127.0.0.1:3001\"\nadmin = false\n\n",
            posix(&state_dir_b)
        );
        for (name, file, trans, _expect) in PROXY_ENTRIES {
            text.push_str(&format!("[[proxy.mounts]]\npath = \"/live/{name}\"\nenabled = true\nmode = \"always\"\n[[proxy.mounts.upstreams]]\nurl = \"rtsp://{}:8554/{file}\"\ntransport = \"{trans}\"\n\n", self.l5_urlhost));
        }
        let _ = std::fs::write(&cfg, text);
        let _ = std::fs::remove_dir_all(&state_dir_b);
        self.spawn(
            &[
                self.server_bin.clone(),
                "--config".into(),
                cfg.to_string_lossy().into_owned(),
            ],
            &self.work.join("rtflow-b.log"),
            None,
        );
        std::thread::sleep(Duration::from_secs(3));
        for (name, _file, _trans, expect) in PROXY_ENTRIES {
            let url = format!("rtsp://127.0.0.1:8557/live/{name}");
            let codecs = common::probe_codecs(&self.ffprobe, &url);
            let decode_log = self.work.join("decode-tmp.log");
            let (mut frames, mut secs) = common::decodable_count(
                &self.ffmpeg,
                &url,
                &decode_log,
                "4",
                Duration::from_secs(15),
            );
            // Finite files loop in the mount; a pull may land on the file tail, so
            // retry a couple of times and keep the best decode extent.
            let mut attempt = 1;
            while attempt < 3 && !expect.is_empty() {
                if frames > 20 || secs >= 3.0 {
                    break;
                }
                let r = common::decodable_count(
                    &self.ffmpeg,
                    &url,
                    &decode_log,
                    "4",
                    Duration::from_secs(15),
                );
                frames = r.0;
                secs = r.1;
                attempt += 1;
            }
            let ok = !expect.is_empty()
                && !format!(",{expect},").is_empty()
                && format!(",{codecs},").contains(&format!(",{expect},"))
                && (frames > 20 || secs >= 3.0);
            if ok {
                self.pass(
                    &format!("rtflow-pull-{name}"),
                    &format!("codecs={codecs} frames={frames} secs={}", fmt_secs(secs)),
                );
            } else if name == "vp9" {
                self.xfail("rtflow-pull-vp9", &format!("codecs={codecs} frames={frames} (live555 VP9/WebM RTP payloads fail B/M checks in ffmpeg too; openRTSP stack tolerates)"));
            } else if name == "ts" {
                self.xfail("rtflow-pull-ts", &format!("codecs={codecs} (single MP2T subsession / payload 33: no TS-over-RTP ingest)"));
            } else {
                self.fail(
                    &format!("rtflow-pull-{name}"),
                    &format!("codecs={codecs} frames={frames} secs={}", fmt_secs(secs)),
                );
            }
        }
        self.kill_all();
        common::wait_free(8554);
        common::wait_free(8557);
    }

    fn openrtsp_case(
        &mut self,
        name: &str,
        kind: &str,
        mode: &str,
        path: &str,
        publisher_argv: &[String],
    ) {
        let pub_log = self.work.join(format!("pub-{name}-{mode}.log"));
        let pub_pid = self.spawn(publisher_argv, &pub_log, None);
        let url = format!("rtsp://127.0.0.1:8554{path}");
        if !common::wait_publish(&self.ffprobe, &url) {
            let head: Vec<String> = std::fs::read_to_string(&pub_log)
                .map(|t| t.lines().take(2).map(str::to_string).collect())
                .unwrap_or_default();
            self.fail(
                &format!("openrtsp-{name}-{mode}"),
                &format!("publisher never became describable: {}", head.join(" ")),
            );
            self.procs.kill_pid(pub_pid);
            return;
        }
        let d = self.work.join(format!("ortsp-{name}-{mode}"));
        let _ = std::fs::create_dir_all(&d);
        let ortsp = self.l5_exe("testProgs/openRTSP");
        let mut argv: Vec<String> = vec![ortsp.to_string_lossy().into_owned()];
        if mode == "tcp" {
            argv.push("-t".into());
        }
        argv.push("-d".into());
        argv.push("3".into());
        argv.push(url);
        let log_path = self.work.join(format!("ortsp-{name}-{mode}.log"));
        let rc = common::run_to_log_timeout(&argv, &log_path, Duration::from_secs(15), Some(&d));
        self.procs.kill_pid(pub_pid);
        let (mut vf, mut sz) = (0usize, 0usize);
        if let Ok(mut entries) = std::fs::read_dir(&d) {
            let mut files: Vec<PathBuf> = entries
                .by_ref()
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .map(|n| n.to_string_lossy().starts_with("video-"))
                            .unwrap_or(false)
                })
                .collect();
            files.sort();
            if let Some(f) = files.first() {
                sz = std::fs::metadata(f).map(|m| m.len() as usize).unwrap_or(0);
                vf = self.count_dump_frames(f);
            }
        }
        let log_text = std::fs::read_to_string(&log_path).unwrap_or_default();
        let log_tail = log_text.lines().last().unwrap_or_default().to_string();
        match kind {
            "vframes" => {
                if rc == 0 && vf > 20 {
                    self.pass(
                        &format!("openrtsp-{name}-{mode}"),
                        &format!("rc=0 frames={vf}"),
                    );
                } else {
                    self.fail(
                        &format!("openrtsp-{name}-{mode}"),
                        &format!("rc={rc} frames={vf} log_tail={log_tail}"),
                    );
                }
            }
            "vbytes" => {
                if rc == 0 && sz > 20000 {
                    self.pass(
                        &format!("openrtsp-{name}-{mode}"),
                        &format!("rc=0 dump_bytes={sz} (raw VP9 dump is not ffprobe-countable)"),
                    );
                } else {
                    self.fail(
                        &format!("openrtsp-{name}-{mode}"),
                        &format!("rc={rc} dump_bytes={sz}"),
                    );
                }
            }
            "xvp9" => {
                if rc == 0 && sz > 20000 {
                    self.pass(&format!("openrtsp-{name}-{mode}"), &format!("rc=0 dump_bytes={sz} (live555 gained the standard VP9 layout; update expectation)"));
                } else {
                    self.xfail(&format!("openrtsp-{name}-{mode}"), &format!("dump_bytes={sz} (live555 VP9 descriptor B=0x10/E=0x08 is off by one bit vs draft-ietf-payload-vp9 B=0x08/E=0x04; ffmpeg agrees with rtflow)"));
                }
            }
            _ => {
                // xav1
                if log_text.contains("payload format unknown") {
                    self.xfail(
                        &format!("openrtsp-{name}-{mode}"),
                        "live555 has no AV1 RTP depacketizer (payload format unknown)",
                    );
                } else if vf > 20 {
                    self.pass(
                        &format!("openrtsp-{name}-{mode}"),
                        &format!("frames={vf} (live555 gained AV1 support; update expectation)"),
                    );
                } else {
                    self.fail(
                        &format!("openrtsp-{name}-{mode}"),
                        &format!("rc={rc} frames={vf}"),
                    );
                }
            }
        }
    }

    fn phase_c(&mut self) {
        self.note("C: openRTSP pull <- rtflow (ffmpeg publishers)");
        let state_c = self.work.join("state-c");
        let _ = std::fs::remove_dir_all(&state_c);
        let cfg = self.work.join("rtflow-c.toml");
        let posix = state_c.to_string_lossy().replace('\\', "/");
        let text = format!(
            "[server]\nname = \"l5-ortsp\"\nstate_dir = \"{posix}\"\n\n[rtsp]\nlisten = \"127.0.0.1:8554\"\n\n[http]\nlisten = \"127.0.0.1:3000\"\nadmin = false\n\n[hls]\nenabled = true\nlow_latency = false\n"
        );
        let _ = std::fs::write(&cfg, text);
        common::spawn_server_checked(
            &mut self.procs,
            &[
                self.server_bin.clone(),
                "--config".into(),
                cfg.to_string_lossy().into_owned(),
            ],
            &self.work.join("rtflow-c.log"),
            8554,
        );
        std::thread::sleep(Duration::from_secs(3));
        let f = "testsrc2=size=640x360:rate=25";
        let a = "sine=frequency=440:sample_rate=48000";
        let ff = self.ffmpeg.clone();
        let mk = |extra: &[&str]| -> Vec<String> {
            let mut v: Vec<String> = vec![
                ff.clone(),
                "-hide_banner".into(),
                "-loglevel".into(),
                "warning".into(),
                "-nostdin".into(),
                "-re".into(),
            ];
            v.extend(extra.iter().map(|s| s.to_string()));
            v
        };
        let av: Vec<String> = vec![
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            f.into(),
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            a.into(),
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
            "rtsp://127.0.0.1:8554/live/bench".into(),
        ];
        self.openrtsp_case(
            "h264",
            "vframes",
            "tcp",
            "/live/bench",
            &mk(&av.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
        );
        self.openrtsp_case(
            "h264",
            "vframes",
            "udp",
            "/live/bench",
            &mk(&av.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
        );
        let v265: Vec<String> = vec![
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            f.into(),
            "-c:v".into(),
            "libx265".into(),
            "-preset".into(),
            "ultrafast".into(),
            "-g".into(),
            "50".into(),
            "-pix_fmt".into(),
            "yuv420p".into(),
            "-rtsp_transport".into(),
            "tcp".into(),
            "-f".into(),
            "rtsp".into(),
            "rtsp://127.0.0.1:8554/live/bench265".into(),
        ];
        self.openrtsp_case(
            "h265",
            "vframes",
            "tcp",
            "/live/bench265",
            &mk(&v265.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
        );
        let vp9: Vec<String> = vec![
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            f.into(),
            "-c:v".into(),
            "libvpx-vp9".into(),
            "-b:v".into(),
            "400k".into(),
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
            "rtsp://127.0.0.1:8554/live/benchvp9".into(),
        ];
        self.openrtsp_case(
            "vp9",
            "xvp9",
            "tcp",
            "/live/benchvp9",
            &mk(&vp9.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
        );
        let av1: Vec<String> = vec![
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            f.into(),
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
            "rtsp://127.0.0.1:8554/live/benchav1".into(),
        ];
        self.openrtsp_case(
            "av1",
            "xav1",
            "tcp",
            "/live/benchav1",
            &mk(&av1.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
        );
        self.kill_all();
        common::wait_free(8554);
    }

    fn phase_d(&mut self) {
        self.note("D: raw RTSP dialogue probes (live555 vs rtflow)");
        self.start_live555();
        dialog::suite(
            "live555-mkv",
            &self.l5_host.clone(),
            8554,
            "/av.mkv",
            &self.work.join("dlg-l5mkv.jsonl"),
        );
        dialog::suite(
            "live555-264",
            &self.l5_host.clone(),
            8554,
            "/vid_h264.264",
            &self.work.join("dlg-l5264.jsonl"),
        );
        self.kill_all();
        common::wait_free(8554);
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("rtflow-cross-check-state"));
        let cfg_d = self.root.join("scripts/cross-check/rtflow.toml");
        common::spawn_server_checked(
            &mut self.procs,
            &[
                self.server_bin.clone(),
                "--config".into(),
                cfg_d.to_string_lossy().into_owned(),
            ],
            &self.work.join("rtflow-d.log"),
            8554,
        );
        std::thread::sleep(Duration::from_secs(3));
        let pub_argv: Vec<String> = vec![
            self.ffmpeg.clone(),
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
            "sine=frequency=440:sample_rate=48000".into(),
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
            "rtsp://127.0.0.1:8554/live/bench".into(),
        ];
        self.spawn(&pub_argv, &self.work.join("pub-d.log"), None);
        if common::wait_publish(&self.ffprobe, "rtsp://127.0.0.1:8554/live/bench") {
            dialog::suite(
                "rtflow",
                "127.0.0.1",
                8554,
                "/live/bench",
                &self.work.join("dlg-rtflow.jsonl"),
            );
            let assert_log = self.work.join("assert-dialog.log");
            let (rc, text) = dialog::assert_dialogs(
                &self.work.join("dlg-l5mkv.jsonl"),
                &self.work.join("dlg-l5264.jsonl"),
                &self.work.join("dlg-rtflow.jsonl"),
                &assert_log,
            );
            for line in text.lines() {
                if line.starts_with("FAIL") {
                    println!("{line}");
                }
            }
            let tail = text.trim().lines().last().unwrap_or_default().to_string();
            if rc == 0 {
                self.pass("dialogue-assertions", &tail);
            } else {
                self.fail("dialogue-assertions", &tail);
            }
        } else {
            self.fail(
                "dialogue-assertions",
                "rtflow publisher never became describable",
            );
        }
        self.kill_all();
        common::wait_free(8554);
    }

    fn phase_e(&mut self) {
        self.note("E: rtflow Digest auth dialogue");
        let state_e = self.work.join("state-e");
        let _ = std::fs::remove_dir_all(&state_e);
        let cfg = self.work.join("rtflow-e.toml");
        let posix = state_e.to_string_lossy().replace('\\', "/");
        let text = format!(
            "[server]\nname = \"l5-auth\"\nstate_dir = \"{posix}\"\n\n[rtsp]\nlisten = \"127.0.0.1:8554\"\n\n[http]\nlisten = \"127.0.0.1:3000\"\nadmin = false\n\n[auth]\nmode = \"digest\"\nrealm = \"rtflow\"\n\n[[auth.users]]\nusername = \"alice\"\npassword = \"secret\"\nroles = [\"read\", \"publish\"]\n"
        );
        let _ = std::fs::write(&cfg, text);
        common::spawn_server_checked(
            &mut self.procs,
            &[
                self.server_bin.clone(),
                "--config".into(),
                cfg.to_string_lossy().into_owned(),
            ],
            &self.work.join("rtflow-e.log"),
            8554,
        );
        std::thread::sleep(Duration::from_secs(3));
        let probe_log = self.work.join("auth-probe.log");
        let text = dialog::auth_probe();
        let _ = std::fs::write(&probe_log, &text);
        let markers = [
            "CHALLENGE: RTSP/1.0 401",
            "WWW-Authenticate: Digest realm=",
            "AUTHENTICATED: RTSP/1.0 404",
            "WRONG-PASSWORD: RTSP/1.0 401",
        ];
        if markers.iter().all(|m| text.contains(m)) {
            self.pass(
                "rtflow-digest-auth",
                "401 Digest challenge accepted correct response, rejected wrong password",
            );
        } else {
            let joined: String = text.lines().collect::<Vec<_>>().join(" | ");
            self.fail(
                "rtflow-digest-auth",
                &format!(
                    "see {}: {}",
                    probe_log.display(),
                    joined.chars().take(200).collect::<String>()
                ),
            );
        }
        self.kill_all();
        common::wait_free(8554);
    }

    fn cleanup(&mut self) {
        self.kill_all();
        if std::env::var("KEEP_WORK").ok().as_deref() == Some("1") || self.failures != 0 {
            println!("logs kept under {}", self.work.display());
        } else {
            let _ = std::fs::remove_dir_all(&self.work);
        }
    }
}

const PROXY_ENTRIES: [(&str, &str, &str, &str); 10] = [
    ("h264", "vid_h264.264", "tcp", "h264"),
    ("h264udp", "vid_h264.264", "udp", "h264"),
    ("h265", "vid_h265.265", "tcp", "hevc"),
    ("mkv", "av.mkv", "tcp", "h264"),
    ("aac", "tone.aac", "tcp", "aac"),
    ("mp3", "tone.mp3", "tcp", "mp3"),
    ("opus", "opus.ogg", "tcp", "opus"),
    ("vp8", "vp8.webm", "tcp", "vp8"),
    ("vp9", "sample-vp9.webm", "tcp", "vp9"),
    ("ts", "sample.ts", "tcp", ""),
];

fn fmt_secs(secs: f64) -> String {
    // Match Python's str(float): 4.0 stays "4.0", 3.28 stays "3.28".
    let s = format!("{secs}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

fn l5_probe(host: &str) -> bool {
    let Ok(mut addrs) = (host, 8554u16).to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    s.set_read_timeout(Some(Duration::from_secs(2))).ok();
    if s.write_all(b"OPTIONS rtsp://x/y RTSP/1.0\r\nCSeq: 1\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 100];
    match s.read(&mut buf) {
        Ok(n) => buf[..n].starts_with(b"RTSP"),
        Err(_) => false,
    }
}

fn download_file(url: &str, dest: &Path) -> bool {
    // HTTPS tarball fetch for the POSIX-only live555 auto-build path.
    if let Some(curl) = common::which("curl") {
        return Command::new(curl)
            .args(["-fsSL", "-o"])
            .arg(dest)
            .arg(url)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    }
    if let Some(wget) = common::which("wget") {
        return Command::new(wget)
            .args(["-q", "-O"])
            .arg(dest)
            .arg(url)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    }
    false
}

fn run_status(argv: &[String], cwd: &Path, log_path: Option<&Path>) -> Option<()> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(cwd);
    if let Some(log) = log_path {
        let f = std::fs::File::create(log).ok()?;
        let err = f.try_clone().ok()?;
        cmd.stdout(f).stderr(err);
    } else {
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
    }
    match cmd.status() {
        Ok(s) if s.success() => Some(()),
        _ => None,
    }
}

pub fn run() -> i32 {
    let root = common::root();
    let work = temp_unique("rtsp-live555-check");
    std::fs::create_dir_all(&work).expect("create workdir");
    let ffmpeg = common::ffmpeg_bin();
    let mut ctx = Ctx {
        ffprobe: common::ffprobe_bin(&ffmpeg),
        server_bin: common::server_bin("release"),
        ffmpeg,
        procs: Procs::new(),
        passes: 0,
        failures: 0,
        xfails: 0,
        l5_host: "127.0.0.1".to_string(),
        l5_urlhost: "127.0.0.1".to_string(),
        live555_dir: PathBuf::new(),
        root,
        work,
    };
    let cap = common::run_capture_timeout(
        &[ctx.ffmpeg.clone(), "-version".into()],
        Duration::from_secs(10),
        None,
    );
    let version = cap.stdout.lines().next().unwrap_or("unknown").to_string();
    let version = if version.is_empty() {
        "unknown".to_string()
    } else {
        version
    };
    ctx.note(&format!("ffmpeg: {version}"));
    ctx.kill_all();
    common::wait_free(8554);
    common::wait_free(8557);
    let mut ok = true;
    if !ctx.ensure_live555() {
        eprintln!(
            "live555 build failed, see {}",
            std::env::temp_dir()
                .join("live555-build-official/make.log")
                .display()
        );
        ok = false;
    } else if !ctx.ensure_server() {
        eprintln!("rtflow-server build failed");
        ok = false;
    } else if !ctx.gen_media() {
        eprintln!("media generation failed");
        ok = false;
    }
    if ok {
        ctx.phase_a();
        ctx.phase_b();
        ctx.phase_c();
        ctx.phase_d();
        ctx.phase_e();
    }
    println!(
        "SUMMARY pass={} fail={} xfail={}",
        ctx.passes, ctx.failures, ctx.xfails
    );
    let code = if ok && ctx.failures == 0 { 0 } else { 1 };
    ctx.cleanup();
    code
}
