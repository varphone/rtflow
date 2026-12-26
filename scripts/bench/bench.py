#!/usr/bin/env python3
"""Cross-server latency bench pullers (stdlib only).

Latency model: publisher (ffmpeg -re) emits frame i at media time pts_i
after its start. Pullers record (arrival_wall_i, pts_i);
L_i = arrival_i - pts_i = publish_epoch + pipeline_latency.
Same publisher setup per run => median(L) differences across servers
are pipeline latency differences (epoch jitter is common-mode noise).
"""
import json
import socket
import statistics
import sys
import time
import urllib.parse
import urllib.request


def summarize(values):
    if not values:
        return {"n": 0}
    s = sorted(values)
    return {
        "n": len(s),
        "median_ms": round(statistics.median(s) * 1000, 1),
        "p95_ms": round(s[min(len(s) - 1, int(len(s) * 0.95))] * 1000, 1),
        "min_ms": round(s[0] * 1000, 1),
    }


def epoch0():
    # Publisher spawn wall-clock recorded by the driver (BENCH_T0 env).
    # Latency = (arrival - media_pts) - epoch0; ffmpeg first-frame
    # startup offset (~tens of ms) is common-mode across servers.
    import os
    return float(os.environ.get("BENCH_T0", "0"))


class RtspClient:
    def __init__(self, url):
        p = urllib.parse.urlparse(url)
        self.host = p.hostname
        self.port = p.port or 554
        self.base = f"rtsp://{p.netloc}{p.path or '/'}" + (f"?{p.query}" if p.query else "")
        self.sock = socket.create_connection((self.host, self.port), timeout=10)
        self.sock.settimeout(10)
        self.f = self.sock.makefile("rb")
        self.cseq = 0
        self.session = None

    def request(self, method, url, extra=""):
        self.cseq += 1
        lines = [f"{method} {url} RTSP/1.0", f"CSeq: {self.cseq}"]
        if extra:
            lines.append(extra)
        lines += ["", ""]
        self.sock.sendall("\r\n".join(lines).encode())
        status = self.f.readline().decode(errors="replace").strip()
        headers = {}
        while True:
            line = self.f.readline().decode(errors="replace").strip()
            if not line:
                break
            if ":" in line:
                k, v = line.split(":", 1)
                headers[k.strip().lower()] = v.strip()
        clen = int(headers.get("content-length", "0"))
        body = self.f.read(clen) if clen else b""
        if "session" in headers:
            self.session = headers["session"].split(";")[0].strip()
        return status, headers, body

    def describe_tracks(self):
        self.request("OPTIONS", self.base)
        _, _, sdp = self.request("DESCRIBE", self.base, "Accept: application/sdp")
        tracks, cur = [], None
        for line in sdp.decode(errors="replace").splitlines():
            if line.startswith("m="):
                parts = line[2:].split()
                cur = {"kind": parts[0], "control": None, "clock": 90000}
                tracks.append(cur)
            elif cur is not None and line.startswith("a=control:"):
                cur["control"] = line[len("a=control:"):].strip()
            elif cur is not None and line.startswith("a=rtpmap:") and "/" in line:
                try:
                    cur["clock"] = int(line.split("/")[1].split()[0])
                except (IndexError, ValueError):
                    pass
        return tracks

    def resolve(self, control):
        if control.startswith("rtsp://") or control.startswith("rtsps://"):
            return control
        if control.startswith("/"):
            p = urllib.parse.urlparse(self.base)
            return f"{p.scheme}://{p.netloc}{control}"
        sep = "" if self.base.endswith("/") else "/"
        return self.base + sep + control


def rtsp_latency(url, duration):
    cli = RtspClient(url)
    tracks = cli.describe_tracks()
    video = next((t for t in tracks if t["kind"] == "video"), None)
    if video is None:
        raise RuntimeError(f"no video track in SDP: {tracks}")
    rtp_sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    rtp_sock.bind(("0.0.0.0", 0))
    vport = rtp_sock.getsockname()[1]
    rtcp_sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        rtcp_sock.bind(("0.0.0.0", vport + 1))
        rport = vport + 1
    except OSError:
        rtcp_sock.bind(("0.0.0.0", 0))
        rport = rtcp_sock.getsockname()[1]
    setup_url = cli.resolve(video["control"] or "")
    status, _, _ = cli.request("SETUP", setup_url, f"Transport: RTP/AVP;unicast;client_port={vport}-{rport}")
    if "200" not in status:
        raise RuntimeError(f"SETUP failed: {status}")
    rtp_sock.settimeout(1.0)
    play_time = time.time()
    play_extra = f"Session: {cli.session}" if cli.session else ""
    status, _, _ = cli.request("PLAY", cli.base, play_extra)
    if "200" not in status:
        raise RuntimeError(f"PLAY failed: {status}")
    clock = video["clock"]
    frames = []  # (arrival, pts_tail_ticks)
    state = {}  # ssrc -> [last_raw, ext_ticks]
    deadline = play_time + duration
    while time.time() < deadline:
        try:
            data = rtp_sock.recvfrom(65536)[0]
        except socket.timeout:
            continue
        now = time.time()
        if len(data) < 12 or data[0] >> 6 != 2:
            continue
        marker = data[1] >> 7
        seq, ts, ssrc = int.from_bytes(data[2:4], "big"), int.from_bytes(data[4:8], "big"), data[8:12]
        st = state.get(ssrc)
        if st is None:
            state[ssrc] = [ts, 0]
            ext = 0
        else:
            delta = (ts - st[0] + 2**31) % 2**32 - 2**31
            st[0] = ts
            st[1] += delta
            ext = st[1]
        if marker:
            frames.append((now, ext / clock))
    lat = []
    first_delay = None
    if frames:
        first_delay = frames[0][0] - play_time
        t0 = epoch0()
        lat = [a - pts - t0 for a, pts in frames]
    return {"first_frame_delay_ms": round(first_delay * 1000, 1) if first_delay is not None else None, "frames": len(frames), "latency": summarize(lat)}


def flv_latency(url, duration):
    p = urllib.parse.urlparse(url)
    port = p.port or 80
    path = p.path + (("?" + p.query) if p.query else "")
    sock = socket.create_connection((p.hostname, port), timeout=10)
    sock.settimeout(10)
    sock.sendall(f"GET {path} HTTP/1.1\r\nHost: {p.netloc}\r\nConnection: close\r\n\r\n".encode())
    raw = bytearray()
    decoded = bytearray()
    chunked = None
    chunk_left = 0
    done = False
    frames = []
    flv_seen = False
    last_recv = time.time()
    deadline = time.time() + duration
    t0 = epoch0()

    def feed(data):
        nonlocal flv_seen
        decoded.extend(data)
        if not flv_seen:
            # FLV header (9B) + PreviousTagSize of first tag (4B).
            if len(decoded) < 13:
                return
            del decoded[:13]
            flv_seen = True
        while len(decoded) >= 15:
            ttype = decoded[0]
            size = int.from_bytes(decoded[1:4], "big")
            total = 11 + size + 4
            if len(decoded) < total:
                break
            ts_ms = (decoded[7] << 24) | (decoded[4] << 16) | (decoded[5] << 8) | decoded[6]
            if ttype == 9:
                frames.append((last_recv, ts_ms / 1000.0))
            del decoded[:total]

    while time.time() < deadline and not done:
        try:
            data = sock.recv(65536)
        except socket.timeout:
            continue
        if not data:
            break
        last_recv = time.time()
        raw += data
        if chunked is None:
            idx = raw.find(b"\r\n\r\n")
            if idx < 0:
                continue
            headers = raw[:idx].decode(errors="replace")
            status = headers.splitlines()[0] if headers else ""
            if " 200 " not in status:
                raise RuntimeError(f"FLV HTTP {status}")
            chunked = "transfer-encoding: chunked" in headers.lower()
            del raw[:idx + 4]
        if not chunked:
            feed(raw)
            raw.clear()
            continue
        while raw and not done:
            if chunk_left == 0:
                idx = raw.find(b"\r\n")
                if idx < 0:
                    break
                try:
                    size = int(bytes(raw[:idx]).split(b";")[0], 16)
                except ValueError:
                    raise RuntimeError("bad chunk size")
                del raw[:idx + 2]
                if size == 0:
                    done = True
                    break
                chunk_left = size
            take = min(chunk_left, len(raw))
            feed(raw[:take])
            del raw[:take]
            chunk_left -= take
            if chunk_left == 0 and raw[:1] == b"\r":
                if len(raw) < 2:
                    break
                if raw[1:2] == b"\n":
                    del raw[:2]
    lat = [a - pts - t0 for a, pts in frames]
    return {"frames": len(frames), "latency": summarize(lat)}




def glass_latency(url, duration):
    # Absolute glass-to-glass latency: publisher burns the frame index
    # N in a binary pixel strip (geq); we decode it from the pulled
    # video and compare arrival wall-clock to emission T0+C+N/fps.
    import os
    import select
    import subprocess
    ffmpeg = os.environ.get("FFMPEG_BIN") or os.path.expanduser("~/.local/opt/ffmpeg/ffmpeg")
    if not os.path.exists(ffmpeg):
        ffmpeg = "ffmpeg"
    t0 = epoch0()
    coff = float(os.environ.get("BENCH_C", "0.030"))
    fps = 25.0
    cmd = [ffmpeg, "-hide_banner", "-loglevel", "error"]
    if url.startswith("rtsp"):
        cmd += ["-rtsp_transport", "tcp"]
    cmd += ["-i", url, "-vf", "crop=384:24:0:0", "-f", "rawvideo", "-pix_fmt", "gray", "-"]
    pull_start = time.time()
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    fd = proc.stdout.fileno()
    os.set_blocking(fd, False)
    FS = 384 * 24
    buf = bytearray()
    frames = []
    deadline = pull_start + duration
    try:
        while time.time() < deadline:
            r, _, _ = select.select([fd], [], [], 0.5)
            if not r:
                if proc.poll() is not None:
                    break
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            now = time.time()
            buf += chunk
            while len(buf) >= FS:
                fr = buf[:FS]
                del buf[:FS]
                n = 0
                for k in range(16):
                    if fr[12 * 384 + 24 * k + 12] > 128:
                        n |= 1 << k
                frames.append((now, n))
    finally:
        proc.kill()
    steady = [(a - (t0 + coff + n / fps)) for a, n in frames if a > pull_start + 3]
    first_ms = round((frames[0][0] - pull_start) * 1000, 1) if frames else None
    return {"first_frame_ms": first_ms, "join_frame": frames[0][1] if frames else None, "frames": len(frames), "latency": summarize(steady)}

def hls_join(url, timeout_s):
    start = time.time()
    deadline = start + timeout_s
    playlist_ready = None
    segment_ready = None
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=3) as r:
                text = r.read().decode(errors="replace")
        except Exception:
            time.sleep(0.25)
            continue
        if playlist_ready is None:
            playlist_ready = time.time() - start
        segs = [ln.strip() for ln in text.splitlines() if ln.strip() and not ln.startswith("#") and (ln.strip().split("?")[0].endswith(".m4s") or ln.strip().split("?")[0].endswith(".ts"))]
        if segs:
            seg_url = urllib.parse.urljoin(url, segs[0])
            try:
                with urllib.request.urlopen(seg_url, timeout=5) as r:
                    body = r.read()
                if body:
                    segment_ready = time.time() - start
                    break
            except Exception:
                pass
        time.sleep(0.25)
    return {"playlist_ms": round(playlist_ready * 1000, 1) if playlist_ready is not None else None, "first_segment_ms": round(segment_ready * 1000, 1) if segment_ready is not None else None}


def cpu_time(pid):
    with open(f"/proc/{pid}/stat") as f:
        rest = f.read().rsplit(") ", 1)[1].split()
    ticks = int(rest[11]) + int(rest[12])  # utime, stime (fields 14,15 overall)
    hz = 100
    return ticks / hz


if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "rtsp":
        print(json.dumps(rtsp_latency(sys.argv[2], float(sys.argv[3]))))
    elif cmd == "flv":
        print(json.dumps(flv_latency(sys.argv[2], float(sys.argv[3]))))
    elif cmd == "glass":
        print(json.dumps(glass_latency(sys.argv[2], float(sys.argv[3]))))
    elif cmd == "hls":
        print(json.dumps(hls_join(sys.argv[2], float(sys.argv[3]))))
    elif cmd == "cputime":
        print(cpu_time(int(sys.argv[2])))
    else:
        raise SystemExit(f"unknown command {cmd}")
