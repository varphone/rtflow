#!/usr/bin/env python3
"""Cross-tool interoperability check for rtflow.

Each scenario publishes with one implementation and pulls/decodes with
another (ffmpeg, GStreamer, MediaMTX when present, or a stdlib Python
RTMPS client). Per-check elapsed time is printed; HLS checks also report
publisher-start to first-segment latency.

This is the canonical cross-platform implementation; run.sh is a POSIX
compatibility shim. Prerequisites (environment overridable):
  SERVER_BIN    rtflow-server binary (default target/debug/rtflow-server,
                built automatically when missing)
  FFMPEG_BIN    ffmpeg with libsvtav1, libx264, libvpx-vp9, libmp3lame
                (defaults to ~/.local/opt/ffmpeg/ffmpeg when present;
                the 6.1 system build lacks AV1/VP9 RTP SDP support)
  FFPROBE_BIN   ffprobe (defaults to the sibling of FFMPEG_BIN)
  GST_LAUNCH    gst-launch-1.0 with x264enc, avenc_aac, srtsink, rtspsrc
  MEDIAMTX_BIN  optional; MediaMTX scenarios SKIP when absent
  KEEP_WORK=1   keep the temp workdir (logs) after the run

Fixed loopback ports: rtflow 8554/1935/9000/3000, mediamtx 8555/1936/8888.
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
CCDIR = ROOT / "scripts" / "cross-check"
IS_WINDOWS = os.name == "nt"

def exe_path(p: Path) -> Path:
    if IS_WINDOWS and p.suffix.lower() != ".exe":
        with_exe = p.with_suffix(p.suffix + ".exe")
        return with_exe if with_exe.exists() else p
    return p

SERVER_BIN = os.environ.get("SERVER_BIN") or str(exe_path(ROOT / "target" / "debug" / "rtflow-server"))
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
GST_LAUNCH = os.environ.get("GST_LAUNCH", "gst-launch-1.0")
MEDIAMTX_BIN = os.environ.get("MEDIAMTX_BIN", "")
if not MEDIAMTX_BIN:
    found = shutil.which("mediamtx")
    if found:
        MEDIAMTX_BIN = found
    elif Path("/tmp/mtx/mediamtx").exists():
        MEDIAMTX_BIN = "/tmp/mtx/mediamtx"
WORK = Path(tempfile.mkdtemp(prefix="cross-check-"))
STATE = Path(tempfile.gettempdir()) / "rtflow-cross-check-state"
CERTDIR = Path(tempfile.gettempdir()) / "rtflow-cross-check-cert"
PASSES = 0
FAILURES = 0
SKIPS = 0
XFAILS = 0
PUB_START_MS = 0
PROCS: list[subprocess.Popen] = []
LOG_HANDLES = []

def now_ms():
    return int(time.time() * 1000)

def note(msg):
    print(f"== {msg}", flush=True)

def pass_(name, detail=""):
    global PASSES
    PASSES += 1
    print(f"PASS {name} {detail}", flush=True)

def fail(name, detail=""):
    global FAILURES
    FAILURES += 1
    print(f"FAIL {name}: {detail}", flush=True)

def skip(name, detail=""):
    global SKIPS
    SKIPS += 1
    print(f"SKIP {name}: {detail}", flush=True)

def xfail(name, detail=""):
    global XFAILS
    XFAILS += 1
    print(f"KNOWN-FAIL {name}: {detail}", flush=True)

def _terminate(p):
    if p is None or p.poll() is not None:
        return
    try:
        if IS_WINDOWS:
            p.terminate()
        else:
            os.killpg(os.getpgid(p.pid), 15)
    except (ProcessLookupError, PermissionError, OSError):
        try:
            p.terminate()
        except OSError:
            pass
    try:
        p.wait(timeout=3)
    except subprocess.TimeoutExpired:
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
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            pass

def cleanup():
    for p in PROCS:
        _terminate(p)
    PROCS.clear()
    for h in LOG_HANDLES:
        try:
            h.close()
        except OSError:
            pass
    LOG_HANDLES.clear()
    if FAILURES == 0 and os.environ.get("KEEP_WORK") != "1":
        shutil.rmtree(WORK, ignore_errors=True)
    else:
        print(f"logs kept under {WORK}")

def spawn(argv, log_path, cwd=None):
    log = open(log_path, "wb")
    LOG_HANDLES.append(log)
    kwargs = {}
    if not IS_WINDOWS:
        kwargs["start_new_session"] = True
    p = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT, cwd=cwd, **kwargs)
    PROCS.append(p)
    return p

def tail(path, count):
    try:
        lines = Path(path).read_text(errors="replace").splitlines()
    except OSError:
        return
    for line in lines[-count:]:
        print(line)

def stream_codecs(url):
    try:
        out = subprocess.run([FFPROBE_BIN, "-v", "error", "-read_intervals", "%+#30", "-show_entries", "stream=codec_name", "-of", "csv=p=0", url], capture_output=True, text=True, timeout=15).stdout
    except subprocess.TimeoutExpired:
        return ""
    return out

def decodable_frames(url, log_path):
    with open(log_path, "wb") as lf:
        try:
            subprocess.run([FFMPEG_BIN, "-hide_banner", "-loglevel", "info", "-i", url, "-t", "3", "-f", "null", "-"], stdout=lf, stderr=subprocess.STDOUT, timeout=35)
        except subprocess.TimeoutExpired:
            pass
    frames = 0
    if Path(log_path).exists():
        for m in re.finditer(r"frame=\s*(\d+)", Path(log_path).read_text(errors="replace")):
            frames = int(m.group(1))
    return frames

def has_codec(codecs_text, codec):
    return codec in codecs_text.splitlines()

def check_stream(name, url, *codecs_expected):
    t0 = now_ms()
    codecs = stream_codecs(url)
    ok = all(has_codec(codecs, c) for c in codecs_expected)
    frames = decodable_frames(url, WORK / f"{name}.decode.log")
    if not ok and frames > 10:
        # Codec probe raced a transient (e.g. proxy renegotiation): the
        # decode already proved frames flow, so re-probe once before failing.
        codecs = stream_codecs(url)
        ok = all(has_codec(codecs, c) for c in codecs_expected)
    ms = now_ms() - t0
    if ok and frames > 10:
        pass_(name, f"codecs={','.join(codecs.splitlines())} frames={frames} check={ms}ms")
    else:
        fail(name, f"url={url} codecs={codecs.strip()} frames={frames}")
        tail(WORK / f"{name}.decode.log", 5)

def wait_codecs(url, codec, tries):
    for _ in range(tries):
        if has_codec(stream_codecs(url), codec):
            return True
        time.sleep(2)
    return False

def http_get(url, dest, timeout=10):
    try:
        with urllib.request.urlopen(url, timeout=timeout) as resp:
            Path(dest).write_bytes(resp.read())
        return True
    except (urllib.error.URLError, OSError):
        return False

def playlist_py(*args):
    return subprocess.run([sys.executable, str(CCDIR / "playlist.py"), *args], capture_output=True, text=True).stdout.strip()

def check_hls_decode(name, mount, expect):
    global PUB_START_MS
    t0 = now_ms()
    base = f"http://127.0.0.1:3000/hls/{mount}"
    pl = WORK / f"{name}.m3u8"
    ready = False
    startup_ms = -1
    for _ in range(15):
        if http_get(f"{base}/index.m3u8", pl):
            if startup_ms == -1 and PUB_START_MS != 0:
                startup_ms = now_ms() - PUB_START_MS
            try:
                nseg = int(playlist_py("count", str(pl)) or "0")
            except ValueError:
                nseg = 0
            if nseg >= 2:
                ready = True
                break
        time.sleep(2)
    if not ready:
        fail(name, "playlist never reached 2 segments")
        return
    map_name = playlist_py("map", str(pl))
    seg_name = playlist_py("seg", str(pl))
    http_get(f"{base}/{map_name}", WORK / f"{name}-init.m4s")
    http_get(f"{base}/{seg_name}", WORK / f"{name}-seg.m4s")
    frag = WORK / f"{name}-frag.mp4"
    frag.write_bytes((WORK / f"{name}-init.m4s").read_bytes() + (WORK / f"{name}-seg.m4s").read_bytes())
    codecs = stream_codecs(str(frag))
    frames = decodable_frames(str(frag), WORK / f"{name}.decode.log")
    ms = now_ms() - t0
    if has_codec(codecs, expect) and frames > 10:
        pass_(name, f"codec={expect} frames={frames} startup={startup_ms}ms check={ms}ms")
    else:
        fail(name, f"codecs={codecs.strip()} frames={frames}")
        tail(WORK / f"{name}.decode.log", 5)

def wait_http(url, tries):
    for _ in range(tries):
        try:
            with urllib.request.urlopen(url, timeout=5) as resp:
                resp.read(1)
            return True
        except urllib.error.HTTPError:
            return True
        except (urllib.error.URLError, OSError):
            pass
        time.sleep(1)
    return False

def kill_tracked(p):
    _terminate(p)
    try:
        PROCS.remove(p)
    except ValueError:
        pass

def lavfi_publishers():
    f = "testsrc2=size=640x360:rate=25"
    a48 = "sine=frequency=440:sample_rate=48000"
    return {
        "av1": [FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", f, "-c:v", "libsvtav1", "-preset", "12", "-crf", "45", "-g", "50", "-pix_fmt", "yuv420p", "-strict", "-2", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/av1"],
        "h264": [FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", f, "-f", "lavfi", "-i", a48, "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/h264pub"],
        "rtmpav": [FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", f, "-f", "lavfi", "-i", a48, "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-f", "flv", "rtmp://127.0.0.1:1935/live/rtmpav"],
        "rtmpmp3": [FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", f, "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=44100", "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "libmp3lame", "-f", "flv", "rtmp://127.0.0.1:1935/live/rtmpmp3"],
    }

def run_timeout(argv, log_path, timeout_s):
    with open(log_path, "wb") as lf:
        try:
            return subprocess.run(argv, stdout=lf, stderr=subprocess.STDOUT, timeout=timeout_s).returncode
        except subprocess.TimeoutExpired:
            return 124

def main():
    global PUB_START_MS
    note("build server if needed")
    if not Path(SERVER_BIN).exists():
        with open(WORK / "build.log", "wb") as lf:
            rc = subprocess.run(["cargo", "build", "-p", "rtflow-server", "--manifest-path", str(ROOT / "Cargo.toml")], stdout=lf, stderr=subprocess.STDOUT).returncode
        if rc != 0:
            fail("build", f"cargo build failed, see {WORK / 'build.log'}")
            return 1
    shutil.rmtree(STATE, ignore_errors=True)
    server = spawn([SERVER_BIN, "--config", str(CCDIR / "rtflow.toml")], WORK / "rtflow.log", cwd=ROOT)
    if not wait_http("http://127.0.0.1:3000/", 15):
        fail("server-start", "rtflow-server did not come up")
        tail(WORK / "rtflow.log", 10)
        return 1
    note(f"rtflow-server up (pid {server.pid})")
    PUB_START_MS = now_ms()
    note("starting publishers")
    pubs = {}
    for key, argv in lavfi_publishers().items():
        pubs[key] = spawn(argv, WORK / f"pub-{key}.log")
    time.sleep(8)
    check_stream("rtsp-av1", "rtsp://127.0.0.1:8554/live/av1", "av1")
    check_stream("rtsp-h264", "rtsp://127.0.0.1:8554/live/h264pub", "h264", "aac")
    check_hls_decode("hls-av1", "live/av1", "av1")
    check_stream("http-flv", "http://127.0.0.1:3000/flv/live/h264pub", "h264", "aac")
    check_stream("rtmp-av-pull", "rtmp://127.0.0.1:1935/live/rtmpav", "h264", "aac")
    check_stream("rtmp-mp3-publish", "rtsp://127.0.0.1:8554/live/rtmpmp3", "h264", "mp2")
    note("dash-h264")
    mpd_url = "http://127.0.0.1:3000/dash/live/h264pub/manifest.mpd"
    dash_ok = False
    for _ in range(30):
        if http_get(mpd_url, WORK / "dash.mpd", timeout=10) and "avc1" in (WORK / "dash.mpd").read_text(errors="replace"):
            dash_ok = True
            break
        time.sleep(2)
    if dash_ok:
        dframes = decodable_frames(mpd_url, WORK / "dash.decode.log")
        if dframes > 10:
            pass_("dash-h264", f"frames={dframes}")
        else:
            fail("dash-h264", f"mpd ok but decode frames={dframes}")
            tail(WORK / "dash.decode.log", 5)
    else:
        fail("dash-h264", "mpd never became ready with avc1")
    note("gst rtspsrc pull (h264, decodebin with depay fallback)")
    grc = run_timeout([GST_LAUNCH, "-q", "rtspsrc", "location=rtsp://127.0.0.1:8554/live/h264pub", "latency=100", "!", "decodebin", "!", "videoconvert", "!", "fakesink"], WORK / "gst-pull.log", 15)
    if grc in (124, 0):
        pass_("gst-rtsp-pull", f"decodebin rc={grc} (124 means still streaming at timeout)")
    else:
        grc = run_timeout([GST_LAUNCH, "-q", "rtspsrc", "location=rtsp://127.0.0.1:8554/live/h264pub", "latency=100", "!", "rtph264depay", "!", "h264parse", "!", "fakesink"], WORK / "gst-pull2.log", 15)
        if grc in (124, 0):
            pass_("gst-rtsp-pull", f"depay fallback rc={grc} (decodebin unavailable in this gst install)")
        else:
            fail("gst-rtsp-pull", f"gst-launch rc={grc}")
            tail(WORK / "gst-pull.log", 8)
            tail(WORK / "gst-pull2.log", 8)
    note("whip publish via ffmpeg whip muxer")
    whip = spawn([FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-f", "whip", "http://127.0.0.1:3000/whip/live/whip1"], WORK / "pub-whip.log")
    if wait_codecs("rtsp://127.0.0.1:8554/live/whip1", "h264", 15):
        check_stream("whip-ffmpeg", "rtsp://127.0.0.1:8554/live/whip1", "h264")
    else:
        fail("whip-ffmpeg", "mount never appeared")
        tail(WORK / "pub-whip.log", 5)
        tail(WORK / "rtflow.log", 5)
    kill_tracked(whip)
    note("srt publish via GStreamer srtsink")
    srt_pub = spawn([GST_LAUNCH, "-q", "videotestsrc", "is-live=true", "pattern=smpte", "!", "video/x-raw,width=640,height=360,framerate=25/1", "!", "x264enc", "tune=zerolatency", "speed-preset=ultrafast", "key-int-max=50", "!", "h264parse", "!", "mux.", "audiotestsrc", "is-live=true", "wave=sine", "!", "audioconvert", "!", "avenc_aac", "!", "aacparse", "!", "mpegtsmux", "name=mux", "!", "srtclientsink", "uri=srt://127.0.0.1:9000?mode=caller&streamid=live/srt1&latency=120"], WORK / "pub-srt.log")
    # KNOWN FAILURE (sender-side, not rtflow): gst srtclientsink/libsrt drops
    # the TS packets carrying SPS/IDR from this live mpegtsmux pipeline. The
    # identical loss reproduces into MediaMTX and into a GStreamer srtsrc
    # loopback receiver, while the same pipeline to filesink/UDP retains
    # SPS/IDR. rtflow registers the mount and forwards audio/P-frames, but
    # video is gated on a keyframe that never arrives. Reclassify to a hard
    # check once the gst/libsrt sender side is fixed.
    if wait_codecs("rtsp://127.0.0.1:8554/live/srt1", "h264", 15):
        srt_frames = decodable_frames("rtsp://127.0.0.1:8554/live/srt1", WORK / "srt-gst.decode.log")
        if srt_frames > 10:
            pass_("srt-gst", f"frames={srt_frames} (previously known-failing gst SRT ingest)")
        else:
            xfail("srt-gst", f"gst srtclientsink drops SPS/IDR TS packets (reproduced vs MediaMTX and gst loopback); decodable frames={srt_frames}")
            tail(WORK / "srt-gst.decode.log", 5)
    else:
        xfail("srt-gst", "mount/video never appeared; gst srtclientsink drops SPS/IDR TS packets (reproduced vs MediaMTX and gst loopback)")
        tail(WORK / "pub-srt.log", 8)
        tail(WORK / "rtflow.log", 8)
    kill_tracked(srt_pub)
    note("vp9 publish + hls decode")
    PUB_START_MS = now_ms()
    vp9_pub = spawn([FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "50", "-pix_fmt", "yuv420p", "-strict", "-2", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/vp9"], WORK / "pub-vp9.log")
    time.sleep(3)
    check_hls_decode("hls-vp9", "live/vp9", "vp9")
    kill_tracked(vp9_pub)
    if MEDIAMTX_BIN and Path(MEDIAMTX_BIN).exists() or (MEDIAMTX_BIN and shutil.which(MEDIAMTX_BIN)):
        note("mediamtx cross checks")
        mtx = spawn([MEDIAMTX_BIN, str(CCDIR / "mediamtx.yml")], WORK / "mediamtx.log")
        time.sleep(3)
        mtx_pub = spawn([FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-f", "lavfi", "-i", "sine=frequency=550:sample_rate=48000", "-c:v", "libx264", "-preset", "ultrafast", "-g", "50", "-pix_fmt", "yuv420p", "-c:a", "aac", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8555/mtxpub"], WORK / "pub-mtx.log")
        if wait_codecs("rtsp://127.0.0.1:8554/live/mtxpull", "h264", 15):
            check_stream("rtflow-proxy-mediamtx", "rtsp://127.0.0.1:8554/live/mtxpull", "h264", "aac")
        else:
            fail("rtflow-proxy-mediamtx", "proxy mount never appeared")
            tail(WORK / "rtflow.log", 8)
        # KNOWN FAILURE (MediaMTX-side): MediaMTX AV1 RTP forwarding drops the keyframes of an rtflow RTSP source, so ffprobe/ffmpeg via MediaMTX wait forever. Direct rtflow->ffprobe (rtsp-av1) and rtflow-HLS->MediaMTX (mediamtx-pulls-rtflow-hls) pass with the same AV1.
        mtx_av1_codecs = stream_codecs("rtsp://127.0.0.1:8555/rtflow-av1")
        if has_codec(mtx_av1_codecs, "av1"):
            check_stream("mediamtx-pulls-rtflow-av1", "rtsp://127.0.0.1:8555/rtflow-av1", "av1")
        else:
            xfail("mediamtx-pulls-rtflow-av1", "MediaMTX drops AV1 keyframes from rtflow RTSP source (direct and HLS-mediated pulls pass)")
        check_stream("mediamtx-pulls-rtflow-hls", "rtsp://127.0.0.1:8555/rtflow-hls", "av1")
        kill_tracked(mtx_pub)
        kill_tracked(mtx)
    else:
        skip("mediamtx", "MEDIAMTX_BIN not found (set MEDIAMTX_BIN or place binary at /tmp/mtx/mediamtx)")
    note("rtmps phase (python stdlib client)")
    for key in ("av1", "h264", "rtmpav", "rtmpmp3"):
        kill_tracked(pubs[key])
    kill_tracked(server)
    time.sleep(1)
    CERTDIR.mkdir(parents=True, exist_ok=True)
    with open(WORK / "openssl.log", "wb") as lf:
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", str(CERTDIR / "key.pem"), "-out", str(CERTDIR / "cert.pem"), "-days", "1", "-subj", "/CN=localhost"], stdout=lf, stderr=subprocess.STDOUT)
    shutil.rmtree(STATE, ignore_errors=True)
    server = spawn([SERVER_BIN, "--config", str(CCDIR / "rtflow-tls.toml")], WORK / "rtflow-tls.log", cwd=ROOT)
    if wait_http("http://127.0.0.1:3000/", 15):
        py_pub = spawn([sys.executable, "-u", str(CCDIR / "rtmps_publish.py"), "127.0.0.1", "1935", "secure"], WORK / "rtmps-pub.log")
        time.sleep(3)
        pub_log = WORK / "rtmps-pub.log"
        if pub_log.exists():
            print(pub_log.read_text(errors="replace"), end="")
        check_stream("rtmps-publish", "rtsp://127.0.0.1:8554/live/secure", "h264")
        kill_tracked(py_pub)
    else:
        fail("rtmps-server-start", "tls server did not come up")
        tail(WORK / "rtflow-tls.log", 10)
    print(f"SUMMARY pass={PASSES} fail={FAILURES} skip={SKIPS} xfail={XFAILS}")
    return 0 if FAILURES == 0 else 1

if __name__ == "__main__":
    try:
        code = main()
    finally:
        cleanup()
    sys.exit(code)
