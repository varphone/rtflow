#!/usr/bin/env python3
"""Chrome headless smoke: WHEP AV1 + HLS AV1/VP9 playback in a real browser.

Canonical cross-platform implementation; run.sh is a POSIX compatibility shim.
The CDP driver itself stays `cdp.mjs` (Node built-in WebSocket/fetch; the
Python standard library has no WebSocket client).

Prerequisites (environment overridable):
  CHROME_BIN  chrome-headless-shell (Chrome for Testing) or google-chrome
  FFMPEG_BIN  ffmpeg with libsvtav1 + libvpx-vp9 (newer than 6.1 for
              AV1/VP9 RTP SDP; this repo test box uses a master build)
  SERVER_BIN  rtflow-server binary (default: target/debug/rtflow-server;
              build with: cargo build -p rtflow-server)
  node >= 20 (built-in WebSocket + fetch for the CDP driver)

Fixed loopback ports: 8554 RTSP, 3000 HTTP, 8000 pages, 9222 CDP.
"""

import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
SMOKE = ROOT / "scripts" / "chrome-smoke"
IS_WINDOWS = os.name == "nt"


def exe_path(p: Path) -> Path:
    if IS_WINDOWS and p.suffix.lower() != ".exe":
        with_exe = p.with_suffix(p.suffix + ".exe")
        return with_exe if with_exe.exists() else p
    return p


SERVER_BIN = os.environ.get("SERVER_BIN") or str(exe_path(ROOT / "target" / "debug" / "rtflow-server"))
FFMPEG_BIN = os.environ.get("FFMPEG_BIN") or shutil.which("ffmpeg") or "ffmpeg"
CHROME_BIN = os.environ.get("CHROME_BIN") or shutil.which("chrome-headless-shell") or "chrome-headless-shell"
NODE_BIN = os.environ.get("NODE_BIN") or shutil.which("node") or "node"
WORK = Path(tempfile.mkdtemp(prefix="rtflow-chrome-smoke-"))
STATE_DIR = Path(tempfile.gettempdir()) / "rtflow-chrome-smoke-state"
PROCS: list[subprocess.Popen] = []
LOG_HANDLES = []


def spawn(argv, log_path, cwd=None):
    log = open(log_path, "wb")
    LOG_HANDLES.append(log)
    kwargs = {}
    if not IS_WINDOWS:
        kwargs["start_new_session"] = True
    p = subprocess.Popen(argv, stdout=log, stderr=subprocess.STDOUT, cwd=cwd, **kwargs)
    PROCS.append(p)
    return p


def terminate(p):
    if p.poll() is not None:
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
            p.kill()
        except OSError:
            pass


def cleanup():
    for p in PROCS:
        terminate(p)
    PROCS.clear()
    for h in LOG_HANDLES:
        try:
            h.close()
        except OSError:
            pass
    LOG_HANDLES.clear()
    shutil.rmtree(WORK, ignore_errors=True)
    shutil.rmtree(STATE_DIR, ignore_errors=True)
    try:
        (SMOKE / "www" / "hls.min.js").unlink()
    except FileNotFoundError:
        pass


def main():
    fail = False
    try:
        www = SMOKE / "www"
        www.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / "crates" / "rtflow-admin" / "src" / "assets" / "hls.min.js", www / "hls.min.js")
        shutil.rmtree(STATE_DIR, ignore_errors=True)
        spawn([SERVER_BIN, "--config", str(SMOKE / "config.toml")], WORK / "server.log", cwd=ROOT)
        spawn([sys.executable, "-m", "http.server", "8000", "--bind", "127.0.0.1", "--directory", str(www)], WORK / "www.log")
        spawn([CHROME_BIN, "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--disable-web-security", "--autoplay-policy=no-user-gesture-required", "--remote-debugging-port=9222", f"--user-data-dir={WORK / 'chrome-profile'}", "about:blank"], WORK / "chrome.log")
        time.sleep(3)
        spawn([FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-c:v", "libsvtav1", "-preset", "12", "-crf", "45", "-g", "50", "-pix_fmt", "yuv420p", "-strict", "-2", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/av1"], WORK / "av1.log")
        spawn([FFMPEG_BIN, "-hide_banner", "-loglevel", "warning", "-nostdin", "-re", "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=25", "-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-g", "50", "-pix_fmt", "yuv420p", "-strict", "-2", "-rtsp_transport", "tcp", "-f", "rtsp", "rtsp://127.0.0.1:8554/live/vp9"], WORK / "vp9.log")
        time.sleep(12)

        def check(name, url, shot):
            nonlocal fail
            rc = subprocess.run([NODE_BIN, str(SMOKE / "cdp.mjs"), url, str(WORK / shot), "70"]).returncode
            if rc == 0:
                print(f"PASS {name}", flush=True)
            else:
                print(f"FAIL {name} (logs under {WORK} were removed; rerun for detail)", flush=True)
                fail = True

        check("whep-av1", "http://127.0.0.1:8000/whep.html", "whep-av1.png")
        check("hls-av1", "http://127.0.0.1:8000/hls.html?src=http://127.0.0.1:3000/hls/live/av1/index.m3u8", "hls-av1.png")
        check("hls-vp9", "http://127.0.0.1:8000/hls.html?src=http://127.0.0.1:3000/hls/live/vp9/index.m3u8", "hls-vp9.png")
    finally:
        cleanup()
    return 1 if fail else 0


if __name__ == "__main__":
    sys.exit(main())
