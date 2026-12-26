#!/usr/bin/env python3
"""Minimal RTMPS publish client (stdlib ssl + raw RTMP/AMF0).

Connects with TLS (verification off), runs the RTMP handshake, then
connect/createStream/publish and sends one AVC sequence header plus
one keyframe. Exits 0 when the server answers Publish.Start.
This is the independent-stack client for the RTMPS cross-check: the
ffmpeg build on the dev box cannot verify a self-signed cert for
rtmps output, so the publish leg uses OpenSSL via the stdlib.
"""
import os
import socket
import ssl
import struct
import subprocess
import sys
import time


def amf_str(s):
    b = s.encode()
    return b"\x02" + struct.pack(">H", len(b)) + b


def amf_num(x):
    return b"\x00" + struct.pack(">d", float(x))


def amf_obj(items):
    out = b"\x03"
    for k, v in items:
        kb = k.encode()
        out += struct.pack(">H", len(kb)) + kb + v
    return out + b"\x00\x00\x09"


def amf_values(vals):
    out = b""
    for v in vals:
        if isinstance(v, str):
            out += amf_str(v)
        elif isinstance(v, float):
            out += amf_num(v)
        elif v is None:
            out += b"\x05"
        else:
            out += v
    return out


def chunk(csid, mtype, stream_id, ts, payload):
    # Chunk header fmt 0: top two bits 00, low six bits chunk stream id.
    # Payloads over the 4096-byte chunk size continue with fmt 3 headers.
    out = b""
    first = True
    pos = 0
    while first or pos < len(payload):
        part = payload[pos:pos + 4096]
        pos += len(part)
        if first:
            out += bytes([csid & 0x3F])
            out += (ts & 0xFFFFFF).to_bytes(3, "big")
            out += len(payload).to_bytes(3, "big")
            out += bytes([mtype])
            out += struct.pack("<I", stream_id)
        else:
            out += bytes([0xC0 | (csid & 0x3F)])
        out += part
        first = False
    return out


def read_exact(sock, n, buf):
    while len(buf) < n:
        data = sock.recv(65536)
        if not data:
            raise ConnectionError("eof during handshake")
        buf += data
    out, buf = buf[:n], buf[n:]
    return out, buf


def wait_for(sock, buf, marker, timeout=8.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if marker in buf:
            return buf, True
        sock.settimeout(0.5)
        try:
            data = sock.recv(65536)
        except socket.timeout:
            continue
        if not data:
            break
        buf += data
    return buf, marker in buf


def avc_seq_header(sps, pps):
    out = bytes([0x17, 0x00, 0x00, 0x00, 0x00])
    out += bytes([0x01, sps[1], sps[2], sps[3], 0xFF, 0xE1])
    out += struct.pack(">H", len(sps)) + sps
    out += bytes([0x01])
    out += struct.pack(">H", len(pps)) + pps
    return out


def generate_keyframe():
    # One real IDR access unit (plus SPS/PPS) from lavfi via libx264.
    # Media generation delegates to ffmpeg; TLS/RTMP transport stays stdlib.
    ffmpeg = os.environ.get("FFMPEG_BIN") or os.path.expanduser("~/.local/opt/ffmpeg/ffmpeg")
    if not os.path.exists(ffmpeg):
        ffmpeg = "ffmpeg"
    raw = subprocess.run(
        [ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi",
         "-i", "testsrc=size=320x180:rate=25", "-frames:v", "1",
         "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
         "-f", "h264", "-"],
        capture_output=True, check=True, timeout=30).stdout
    # Split Annex-B start codes (00 00 00 01 / 00 00 01), strip them.
    nals = []
    i = 0
    while i + 3 <= len(raw):
        if raw[i:i + 4] == b"\x00\x00\x00\x01":
            start, sc = i, 4
        elif raw[i:i + 3] == b"\x00\x00\x01":
            start, sc = i, 3
        else:
            i += 1
            continue
        j = start + sc
        k = j
        while k + 3 <= len(raw) and not (
                raw[k:k + 4] == b"\x00\x00\x00\x01" or raw[k:k + 3] == b"\x00\x00\x01"):
            k += 1
        nals.append(raw[j:k])
        i = k
    sps = next(n for n in nals if n and n[0] & 0x1F == 7)
    pps = next(n for n in nals if n and n[0] & 0x1F == 8)
    idr = b"".join(struct.pack(">I", len(n)) + n for n in nals if n and n[0] & 0x1F == 5)
    frame = bytes([0x17, 0x01, 0x00, 0x00, 0x00]) + idr
    return sps, pps, frame


def main():
    host = sys.argv[1] if len(sys.argv) > 1 else "127.0.0.1"
    port = int(sys.argv[2]) if len(sys.argv) > 2 else 1935
    stream = sys.argv[3] if len(sys.argv) > 3 else "secure"
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    raw = socket.create_connection((host, port), timeout=10)
    sock = ctx.wrap_socket(raw, server_hostname="localhost")
    buf = b""
    # C0 + C1: version 3, timestamp, zero, random.
    c1 = struct.pack(">I", 0) + b"\x00\x00\x00\x00" + bytes(range(256)) * 5 + bytes(range(248))
    assert len(c1) == 1536
    sock.sendall(b"\x03" + c1)
    s01, buf = read_exact(sock, 1537, buf)
    s1 = s01[1:]
    assert len(s1) == 1536, "short S1"
    sock.sendall(s1)  # C2 echoes S1
    s2, buf = read_exact(sock, 1536, buf)
    assert len(s2) == 1536
    print("RTMPS handshake ok")
    tc_url = "rtmps://" + host + ":" + str(port) + "/live"
    connect = amf_values(["connect", 1.0, amf_obj([("app", amf_str("live")), ("tcUrl", amf_str(tc_url))])])
    sock.sendall(chunk(3, 20, 0, 0, connect))
    buf, ok = wait_for(sock, buf, b"_result")
    if not ok:
        print("FAIL no connect _result")
        return 1
    create = amf_values(["createStream", 2.0, None])
    sock.sendall(chunk(3, 20, 0, 0, create))
    buf, ok = wait_for(sock, buf, b"_result")
    if not ok:
        print("FAIL no createStream _result")
        return 1
    publish = amf_values(["publish", 3.0, None, stream, "live"])
    sock.sendall(chunk(3, 20, 0, 0, publish))
    buf, ok = wait_for(sock, buf, b"Publish.Start", timeout=8.0)
    if not ok:
        print("FAIL no Publish.Start")
        return 1
    print("RTMPS publish started")
    # Negotiate 4096-byte chunks (protocol control stream 2, type 1);
    # receivers default to 128 and would desync on our larger chunks.
    sock.sendall(chunk(2, 1, 0, 0, struct.pack(">I", 4096)))
    sps, pps, frame = generate_keyframe()
    sock.sendall(chunk(6, 9, 1, 0, avc_seq_header(sps, pps)))
    print("RTMPS sending real keyframes at 5 fps until killed")
    # Keep sending while the caller pulls the mount over RTSP; the
    # caller kills this process when its check finishes.
    ts = 0
    try:
        while True:
            sock.sendall(chunk(6, 9, 1, ts, frame))
            ts += 200
            time.sleep(0.2)
    except (BrokenPipeError, ConnectionError, ssl.SSLError, OSError) as e:
        print(f"RTMPS send loop ended: {e}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
