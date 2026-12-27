#!/usr/bin/env python3
"""RTSP completeness/correctness check of rtflow against live555 (official test programs).

Phases:
  A  live555 self-check (its server + openRTSP client)
  B  rtflow proxy pull  <- live555MediaServer (containers/codecs/transports)
  C  openRTSP pull      <- rtflow (ffmpeg publishers, TCP/UDP)
  D  raw dialogue probes (RTSP methods/transports/errors, both servers)
  E  rtflow Digest auth dialogue (live555MediaServer has no auth mode)

This is the canonical cross-platform implementation; run.sh is a POSIX
compatibility shim. Environment overrides: LIVE555_DIR, LIVE555_TARBALL_URL,
FFMPEG_BIN, FFPROBE_BIN, SERVER_BIN, KEEP_WORK=1. Fixed loopback ports:
live555MediaServer always binds 8554; rtflow phases reuse 8554 sequentially
(phase B uses 8557 to coexist with live555).
"""

import os
import re
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
IS_WINDOWS = os.name == "nt"

def exe_path(p: Path) -> Path:
    if IS_WINDOWS and p.suffix.lower() != ".exe":
        with_exe = p.with_suffix(p.suffix + ".exe")
        return with_exe if with_exe.exists() else p
    return p

def _default_ffmpeg():
    env = os.environ.get("FFMPEG_BIN")
    if env:
        return env
    bundled = Path.home() / ".local" / "opt" / "ffmpeg" / "ffmpeg"
    if bundled.exists():
        return str(bundled)
    return shutil.which("ffmpeg") or "ffmpeg"

FFMPEG_BIN = _default_ffmpeg()
FFPROBE_BIN = os.environ.get("FFPROBE_BIN") or (str(Path(FFMPEG_BIN).parent / "ffprobe") if (Path(FFMPEG_BIN).parent / "ffprobe").exists() else (shutil.which("ffprobe") or "ffprobe"))
SERVER_BIN = os.environ.get("SERVER_BIN") or str(exe_path(ROOT / "target" / "release" / "rtflow-server"))
WORK = Path(tempfile.mkdtemp(prefix="rtsp-live555-check-"))
PASSES = 0
FAILURES = 0
XFAILS = 0
PROCS: list[subprocess.Popen] = []
LOG_HANDLES = []
L5_HOST = "127.0.0.1"
L5_URLHOST = "127.0.0.1"

def note(msg):
    print(f"== {msg}", flush=True)

def pass_(name, detail):
    global PASSES
    PASSES += 1
    print(f"PASS {name} {detail}", flush=True)

def fail(name, detail):
    global FAILURES
    FAILURES += 1
    print(f"FAIL {name} {detail}", flush=True)

def xfail(name, detail):
    global XFAILS
    XFAILS += 1
    print(f"XFAIL {name} {detail}", flush=True)

def _kill_proc(p):
    if p.poll() is not None:
        return
    try:
        if IS_WINDOWS:
            p.kill()
        else:
            os.killpg(os.getpgid(p.pid), 9)
    except (ProcessLookupError, PermissionError, OSError):
        try:
            p.kill()
        except OSError:
            pass

def kill_by_name(names):
    # Best-effort leftover sweep (previous aborted runs). Tracked PIDs are
    # the primary mechanism; this only cleans strays started by hand.
    if IS_WINDOWS:
        for name in names:
            subprocess.run(["taskkill", "/F", "/IM", name + ".exe"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    elif shutil.which("pkill"):
        for name in names:
            subprocess.run(["pkill", "-9", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

def kill_all():
    for p in PROCS:
        _kill_proc(p)
    PROCS.clear()
    kill_by_name(["live555MediaServer", "rtflow-server", "ffmpeg"])
    for h in LOG_HANDLES:
        try:
            h.close()
        except OSError:
            pass
    LOG_HANDLES.clear()

def spawn(argv, log_path, cwd=None):
    log = open(log_path, "wb")
    LOG_HANDLES.append(log)
    kwargs = {}
    if not IS_WINDOWS:
        kwargs["start_new_session"] = True
    p = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT, cwd=cwd, **kwargs)
    PROCS.append(p)
    return p

def port_connectable(port):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(0.5)
    try:
        return s.connect_ex(("127.0.0.1", port)) == 0
    finally:
        s.close()


def wait_free(port):
    # Free means: nothing accepts connections AND a probe bind succeeds
    # (a just-killed listener can leave the port briefly unbindable).
    for _ in range(60):
        if not port_connectable(port):
            probe = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            try:
                probe.bind(("127.0.0.1", port))
                return True
            except OSError:
                pass
            finally:
                probe.close()
        time.sleep(0.5)
    print(f"port {port} still in use", file=sys.stderr)
    return False


def spawn_server_checked(argv, log_path, port):
    # Spawn a server that must bind `port`; retry up to 3 times when the
    # process exits immediately (bind race with a just-killed predecessor).
    for attempt in range(3):
        proc = spawn(argv, log_path)
        deadline = time.time() + 10
        while time.time() < deadline:
            if proc.poll() is not None:
                break
            if port_connectable(port):
                return proc
            time.sleep(0.25)
        if proc.poll() is None and port_connectable(port):
            return proc
        kill_all()
        wait_free(port)
    return spawn(argv, log_path)

def cleanup():
    kill_all()
    if os.environ.get("KEEP_WORK") == "1" or FAILURES != 0:
        print(f"logs kept under {WORK}")
    else:
        shutil.rmtree(WORK, ignore_errors=True)

def ensure_live555():
    global LIVE555_DIR
    LIVE555_DIR = Path(os.environ.get("LIVE555_DIR", "/tmp/live555-src/live"))
    if exe_path(LIVE555_DIR / "mediaServer" / "live555MediaServer").exists() and exe_path(LIVE555_DIR / "testProgs" / "openRTSP").exists():
        return True
    if IS_WINDOWS:
        print("live555 auto-build is POSIX-only; set LIVE555_DIR to a prebuilt tree", file=sys.stderr)
        return False
    url = os.environ.get("LIVE555_TARBALL_URL", "https://download.live555.com/live.2026.12.26.tar.gz")
    build = Path("/tmp/live555-build-official")
    note(f"building live555 from {url}")
    shutil.rmtree(build, ignore_errors=True)
    build.mkdir(parents=True, exist_ok=True)
    try:
        with urllib.request.urlopen(url, timeout=180) as resp, open(build / "live.tar.gz", "wb") as out:
            shutil.copyfileobj(resp, out)
        with tarfile.open(build / "live.tar.gz") as tf:
            tf.extractall(build)
        with open(build / "make.log", "wb") as log:
            subprocess.run(["./genMakefiles", "linux"], cwd=build / "live", stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
            subprocess.run(["make", f"-j{os.cpu_count() or 4}"], cwd=build / "live", stdout=log, stderr=subprocess.STDOUT, check=True)
    except Exception as error:
        print(f"live555 build failed: {error}", file=sys.stderr)
        return False
    LIVE555_DIR = build / "live"
    return True

def ensure_server():
    if Path(SERVER_BIN).exists():
        return True
    return subprocess.run(["cargo", "build", "--release", "-p", "rtflow-server"], cwd=ROOT).returncode == 0

def run_quiet(argv, cwd=None):
    return subprocess.run(argv, cwd=cwd).returncode == 0

def gen_media():
    m = WORK / "media"
    m.mkdir(parents=True, exist_ok=True)
    f = "testsrc2=size=640x360:rate=25:duration=6"
    a = "sine=frequency=440:sample_rate=48000:duration=6"
    cmds = [
        ["-f", "lavfi", "-i", f, "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-f", "h264", "vid_h264.264"],
        ["-f", "lavfi", "-i", f, "-c:v", "libx265", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-f", "hevc", "vid_h265.265"],
        ["-f", "lavfi", "-i", a, "-c:a", "aac", "-f", "adts", "tone.aac"],
        ["-f", "lavfi", "-i", f, "-f", "lavfi", "-i", a, "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest", "av.mkv"],
        ["-f", "lavfi", "-i", f, "-f", "lavfi", "-i", a, "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-f", "mpegts", "sample.ts"],
        ["-f", "lavfi", "-i", a, "-c:a", "libmp3lame", "-f", "mp3", "tone.mp3"],
        ["-f", "lavfi", "-i", a, "-c:a", "libopus", "-f", "ogg", "opus.ogg"],
        ["-f", "lavfi", "-i", f, "-c:v", "libvpx", "-b:v", "400k", "-deadline", "realtime", "-cpu-used", "8", "-g", "50", "-pix_fmt", "yuv420p", "vp8.webm"],
        ["-f", "lavfi", "-i", f, "-c:v", "libvpx-vp9", "-b:v", "400k", "-deadline", "realtime", "-cpu-used", "8", "-g", "50", "-pix_fmt", "yuv420p", "sample-vp9.webm"],
    ]
    for args in cmds:
        if not run_quiet([FFMPEG_BIN, "-hide_banner", "-loglevel", "error", "-y", *args], cwd=m):
            return False
    return True

def l5_probe(host):
    try:
        with socket.create_connection((host, 8554), timeout=2) as s:
            s.sendall(b"OPTIONS rtsp://x/y RTSP/1.0\r\nCSeq: 1\r\n\r\n")
            return s.recv(100).startswith(b"RTSP")
    except OSError:
        return False

def start_live555():
    global L5_HOST, L5_URLHOST
    # live555MediaServer binds 8554 on IPv4+IPv6 normally, but a bind racing
    # TIME_WAIT sockets can leave it on IPv6 only; retry until reachable and
    # record which family answered (L5_HOST bare, L5_URLHOST for URLs).
    L5_HOST = "127.0.0.1"
    L5_URLHOST = "127.0.0.1"
    for _ in range(4):
        spawn([str(exe_path(LIVE555_DIR / "mediaServer" / "live555MediaServer"))], WORK / "live555.log", cwd=WORK / "media")
        time.sleep(2)
        if l5_probe("127.0.0.1"):
            return True
        if l5_probe("::1"):
            L5_HOST = "::1"
            L5_URLHOST = "[::1]"
            return True
        kill_all()
        time.sleep(2)
    print("live555MediaServer did not become reachable", file=sys.stderr)
    return False

def decodable_count(url):
    log = WORK / "decode-tmp.log"
    with open(log, "wb") as lf:
        try:
            subprocess.run([FFMPEG_BIN, "-hide_banner", "-loglevel", "info", "-rtsp_transport", "tcp", "-i", url, "-t", "4", "-f", "null", "-"], stdout=lf, stderr=subprocess.STDOUT, timeout=15)
        except subprocess.TimeoutExpired:
            pass
    text = log.read_text(errors="replace") if log.exists() else ""
    frames = 0
    for m in re.finditer(r"frame=\s*(\d+)", text):
        frames = int(m.group(1))
    secs = 0.0
    times = re.findall(r"time=(\d+):(\d+):([\d.]+)", text)
    if times:
        h, mnt, s = times[-1]
        secs = int(h) * 3600 + int(mnt) * 60 + float(s)
    return frames, secs

def wait_publish(url):
    for _ in range(20):
        try:
            out = subprocess.run([FFPROBE_BIN, "-v", "error", "-read_intervals", "%+#30", "-rtsp_transport", "tcp", "-show_entries", "stream=codec_name", "-of", "csv=p=0", url], capture_output=True, text=True, timeout=6).stdout
        except subprocess.TimeoutExpired:
            out = ""
        if out.strip():
            return True
        time.sleep(1)
    return False

def probe_codecs(url):
    try:
        out = subprocess.run([FFPROBE_BIN, "-v", "error", "-read_intervals", "%+#30", "-rtsp_transport", "tcp", "-show_entries", "stream=codec_name", "-of", "csv=p=0", url], capture_output=True, text=True, timeout=12).stdout
    except subprocess.TimeoutExpired:
        return ""
    return ",".join(line.strip() for line in out.splitlines() if line.strip())

def phase_a():
    note("A: live555 self-check (openRTSP <- live555MediaServer)")
    start_live555()
    d = WORK / "selfcheck"
    d.mkdir(parents=True, exist_ok=True)
    with open(WORK / "selfcheck.log", "wb") as lf:
        try:
            rc = subprocess.run([str(exe_path(LIVE555_DIR / "testProgs" / "openRTSP")), "-t", "-d", "5", f"rtsp://{L5_URLHOST}:8554/vid_h264.264"], cwd=d, stdout=lf, stderr=subprocess.STDOUT, timeout=15).returncode
        except subprocess.TimeoutExpired:
            rc = 124
    frames = 0
    dump = d / "video-H264-1"
    if dump.exists():
        try:
            out = subprocess.run([FFPROBE_BIN, "-v", "error", "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0", str(dump)], capture_output=True, text=True, timeout=10).stdout.strip().splitlines()
            frames = int(out[0]) if out and out[0].strip().isdigit() else 0
        except (subprocess.TimeoutExpired, ValueError, IndexError):
            frames = 0
    if rc == 0 and frames > 50:
        pass_("live555-selfcheck", f"openRTSP rc=0 frames={frames}")
    else:
        fail("live555-selfcheck", f"rc={rc} frames={frames} (reference sanity broken; later phases meaningless)")
    kill_all()
    wait_free(8554)

PROXY_ENTRIES = [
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
]

def phase_b():
    note("B: rtflow proxy pull <- live555MediaServer")
    start_live555()
    cfg = WORK / "rtflow-proxy.toml"
    state_dir_b = WORK / "state-b"
    lines = [
        "[server]",
        'name = "l5-pull"',
        f'state_dir = "{state_dir_b}"',
        "",
        "[rtsp]",
        'listen = "127.0.0.1:8557"',
        "",
        "[http]",
        'listen = "127.0.0.1:3001"',
        "admin = false",
        "",
    ]
    for name, file, trans, _expect in PROXY_ENTRIES:
        lines += ["[[proxy.mounts]]", f'path = "/live/{name}"', "enabled = true", 'mode = "always"', "[[proxy.mounts.upstreams]]", f'url = "rtsp://{L5_URLHOST}:8554/{file}"', f'transport = "{trans}"', ""]
    cfg.write_text("\n".join(lines) + "\n")
    shutil.rmtree(WORK / "state-b", ignore_errors=True)
    spawn([SERVER_BIN, "--config", str(cfg)], WORK / "rtflow-b.log")
    time.sleep(3)
    for name, _file, _trans, expect in PROXY_ENTRIES:
        url = f"rtsp://127.0.0.1:8557/live/{name}"
        codecs = probe_codecs(url)
        frames, secs = decodable_count(url)
        # Finite files loop in the mount; a pull may land on the file tail, so
        # retry a couple of times and keep the best decode extent.
        attempt = 1
        while attempt < 3 and expect:
            if frames > 20 or secs >= 3.0:
                break
            frames, secs = decodable_count(url)
            attempt += 1
        ok = bool(expect) and (f",{expect}," in f",{codecs},") and (frames > 20 or secs >= 3.0)
        if ok:
            pass_(f"rtflow-pull-{name}", f"codecs={codecs} frames={frames} secs={secs}")
        elif name == "vp9":
            xfail("rtflow-pull-vp9", f"codecs={codecs} frames={frames} (live555 VP9/WebM RTP payloads fail B/M checks in ffmpeg too; openRTSP stack tolerates)")
        elif name == "ts":
            xfail("rtflow-pull-ts", f"codecs={codecs} (single MP2T subsession / payload 33: no TS-over-RTP ingest)")
        else:
            fail(f"rtflow-pull-{name}", f"codecs={codecs} frames={frames} secs={secs}")
    kill_all()
    wait_free(8554)
    wait_free(8557)

def openrtsp_case(name, kind, mode, path, publisher_argv):
    pub_log = WORK / f"pub-{name}-{mode}.log"
    pub = spawn(publisher_argv, pub_log)
    url = f"rtsp://127.0.0.1:8554{path}"
    if not wait_publish(url):
        head = pub_log.read_text(errors="replace").splitlines()[:2] if pub_log.exists() else []
        fail(f"openrtsp-{name}-{mode}", f"publisher never became describable: {' '.join(head)}")
        _kill_proc(pub)
        return
    d = WORK / f"ortsp-{name}-{mode}"
    d.mkdir(parents=True, exist_ok=True)
    argv = [str(exe_path(LIVE555_DIR / "testProgs" / "openRTSP"))]
    if mode == "tcp":
        argv.append("-t")
    argv += ["-d", "3", url]
    with open(WORK / f"ortsp-{name}-{mode}.log", "wb") as lf:
        try:
            rc = subprocess.run(argv, cwd=d, stdout=lf, stderr=subprocess.STDOUT, timeout=15).returncode
        except subprocess.TimeoutExpired:
            rc = 124
    _kill_proc(pub)
    vf = 0
    sz = 0
    for f in sorted(d.glob("video-*")):
        if f.is_file():
            sz = f.stat().st_size
            try:
                out = subprocess.run([FFPROBE_BIN, "-v", "error", "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0", str(f)], capture_output=True, text=True, timeout=10).stdout.strip().splitlines()
                vf = int(out[0]) if out and out[0].strip().isdigit() else 0
            except (subprocess.TimeoutExpired, ValueError, IndexError):
                vf = 0
            break
    log_tail = ""
    log_path = WORK / f"ortsp-{name}-{mode}.log"
    if log_path.exists():
        lines = log_path.read_text(errors="replace").splitlines()
        log_tail = lines[-1] if lines else ""
    if kind == "vframes":
        if rc == 0 and vf > 20:
            pass_(f"openrtsp-{name}-{mode}", f"rc=0 frames={vf}")
        else:
            fail(f"openrtsp-{name}-{mode}", f"rc={rc} frames={vf} log_tail={log_tail}")
    elif kind == "vbytes":
        if rc == 0 and sz > 20000:
            pass_(f"openrtsp-{name}-{mode}", f"rc=0 dump_bytes={sz} (raw VP9 dump is not ffprobe-countable)")
        else:
            fail(f"openrtsp-{name}-{mode}", f"rc={rc} dump_bytes={sz}")
    elif kind == "xvp9":
        if rc == 0 and sz > 20000:
            pass_(f"openrtsp-{name}-{mode}", f"rc=0 dump_bytes={sz} (live555 gained the standard VP9 layout; update expectation)")
        else:
            xfail(f"openrtsp-{name}-{mode}", f"dump_bytes={sz} (live555 VP9 descriptor B=0x10/E=0x08 is off by one bit vs draft-ietf-payload-vp9 B=0x08/E=0x04; ffmpeg agrees with rtflow)")
    elif kind == "xav1":
        if log_path.exists() and "payload format unknown" in log_path.read_text(errors="replace"):
            xfail(f"openrtsp-{name}-{mode}", "live555 has no AV1 RTP depacketizer (payload format unknown)")
        elif vf > 20:
            pass_(f"openrtsp-{name}-{mode}", f"frames={vf} (live555 gained AV1 support; update expectation)")
        else:
            fail(f"openrtsp-{name}-{mode}", f"rc={rc} frames={vf}")

def phase_c():
    note("C: openRTSP pull <- rtflow (ffmpeg publishers)")
    shutil.rmtree(WORK / "state-c", ignore_errors=True)
    cfg = WORK / "rtflow-c.toml"
    cfg.write_text(f'''[server]\nname = "l5-ortsp"\nstate_dir = "{WORK / "state-c"}"\n\n[rtsp]\nlisten = "127.0.0.1:8554"\n\n[http]\nlisten = "127.0.0.1:3000"\nadmin = false\n\n[hls]\nenabled = true\nlow_latency = false\n''')
    spawn_server_checked([SERVER_BIN, "--config", str(cfg)], WORK / "rtflow-c.log", 8554)
    time.sleep(3)
    f = "testsrc2=size=640x360:rate=25"
    a = "sine=frequency=440:sample_rate=48000"
    base = [FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re"]
    openrtsp_case("h264", "vframes", "tcp", "/live/bench", base + ["-f", "lavfi", "-i", f, "-f", "lavfi", "-i", a, "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/bench"])
    openrtsp_case("h264", "vframes", "udp", "/live/bench", base + ["-f", "lavfi", "-i", f, "-f", "lavfi", "-i", a, "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/bench"])
    openrtsp_case("h265", "vframes", "tcp", "/live/bench265", base + ["-f", "lavfi", "-i", f, "-c:v", "libx265", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/bench265"])
    openrtsp_case("vp9", "xvp9", "tcp", "/live/benchvp9", base + ["-f", "lavfi", "-i", f, "-c:v", "libvpx-vp9", "-b:v", "400k", "-deadline", "realtime", "-cpu-used", "8", "-g", "50", "-pix_fmt", "yuv420p", "-strict", "-2", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/benchvp9"])
    openrtsp_case("av1", "xav1", "tcp", "/live/benchav1", base + ["-f", "lavfi", "-i", f, "-c:v", "libsvtav1", "-preset", "12", "-crf", "45", "-g", "50", "-pix_fmt", "yuv420p", "-strict", "-2", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/benchav1"])
    kill_all()
    wait_free(8554)

def phase_d():
    note("D: raw RTSP dialogue probes (live555 vs rtflow)")
    start_live555()
    script = ROOT / "scripts" / "rtsp-live555-check"
    def run_dialog(label, host, path, out_name):
        with open(WORK / out_name, "wb") as out_f, open(WORK / out_name.replace(".jsonl", ".err"), "wb") as err_f:
            subprocess.run([sys.executable, str(script / "dialog.py"), label, host, "8554", path], stdout=out_f, stderr=err_f)
    run_dialog("live555-mkv", L5_HOST, "/av.mkv", "dlg-l5mkv.jsonl")
    run_dialog("live555-264", L5_HOST, "/vid_h264.264", "dlg-l5264.jsonl")
    kill_all()
    wait_free(8554)
    shutil.rmtree("/tmp/rtflow-cross-check-state", ignore_errors=True)
    spawn_server_checked([SERVER_BIN, "--config", str(ROOT / "scripts" / "cross-check" / "rtflow.toml")], WORK / "rtflow-d.log", 8554)
    time.sleep(3)
    spawn([FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000", "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/bench"], WORK / "pub-d.log")
    if wait_publish("rtsp://127.0.0.1:8554/live/bench"):
        run_dialog("rtflow", "127.0.0.1", "/live/bench", "dlg-rtflow.jsonl")
        assert_log = WORK / "assert-dialog.log"
        with open(assert_log, "wb") as out_f:
            rc = subprocess.run([sys.executable, str(script / "assert_dialog.py"), str(WORK / "dlg-l5mkv.jsonl"), str(WORK / "dlg-l5264.jsonl"), str(WORK / "dlg-rtflow.jsonl")], stdout=out_f, stderr=subprocess.STDOUT).returncode
        text = assert_log.read_text(errors="replace") if assert_log.exists() else ""
        for line in text.splitlines():
            if line.startswith("FAIL"):
                print(line)
        tail = text.strip().splitlines()[-1] if text.strip() else ""
        if rc == 0:
            pass_("dialogue-assertions", tail)
        else:
            fail("dialogue-assertions", tail)
    else:
        fail("dialogue-assertions", "rtflow publisher never became describable")
    kill_all()
    wait_free(8554)

def phase_e():
    note("E: rtflow Digest auth dialogue")
    shutil.rmtree(WORK / "state-e", ignore_errors=True)
    cfg = WORK / "rtflow-e.toml"
    cfg.write_text(f'''[server]\nname = "l5-auth"\nstate_dir = "{WORK / "state-e"}"\n\n[rtsp]\nlisten = "127.0.0.1:8554"\n\n[http]\nlisten = "127.0.0.1:3000"\nadmin = false\n\n[auth]\nmode = "digest"\nrealm = "rtflow"\n\n[[auth.users]]\nusername = "alice"\npassword = "secret"\nroles = ["read", "publish"]\n''')
    spawn_server_checked([SERVER_BIN, "--config", str(cfg)], WORK / "rtflow-e.log", 8554)
    time.sleep(3)
    probe_log = WORK / "auth-probe.log"
    with open(probe_log, "wb") as out_f:
        subprocess.run([sys.executable, str(ROOT / "scripts" / "rtsp-live555-check" / "auth_probe.py")], stdout=out_f, stderr=subprocess.STDOUT)
    text = probe_log.read_text(errors="replace") if probe_log.exists() else ""
    markers = ["CHALLENGE: RTSP/1.0 401", "WWW-Authenticate: Digest realm=", "AUTHENTICATED: RTSP/1.0 404", "WRONG-PASSWORD: RTSP/1.0 401"]
    if all(m in text for m in markers):
        pass_("rtflow-digest-auth", "401 Digest challenge accepted correct response, rejected wrong password")
    else:
        fail("rtflow-digest-auth", f"see {probe_log}: {' | '.join(text.splitlines())[:200]}")
    kill_all()
    wait_free(8554)

def main():
    try:
        version = subprocess.run([FFMPEG_BIN, "-version"], capture_output=True, text=True, timeout=10).stdout.splitlines()[0] if True else ""
    except Exception:
        version = "unknown"
    note(f"ffmpeg: {version}")
    kill_all()
    wait_free(8554)
    wait_free(8557)
    ok = True
    if not ensure_live555():
        print("live555 build failed, see /tmp/live555-build-official/make.log", file=sys.stderr)
        ok = False
    elif not ensure_server():
        print("rtflow-server build failed", file=sys.stderr)
        ok = False
    elif not gen_media():
        print("media generation failed", file=sys.stderr)
        ok = False
    if ok:
        phase_a()
        phase_b()
        phase_c()
        phase_d()
        phase_e()
    print(f"SUMMARY pass={PASSES} fail={FAILURES} xfail={XFAILS}")
    return 0 if (ok and FAILURES == 0) else 1

if __name__ == "__main__":
    try:
        code = main()
    finally:
        cleanup()
    sys.exit(code)
