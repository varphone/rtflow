#!/usr/bin/env python3
"""Build every example (feature-gated ones are skipped by Cargo) and smoke-test
the CLI of the ones that run with the default feature set.

Canonical implementation; check-examples.sh is a POSIX compatibility shim.
"""

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXAMPLES = [
    "authenticated_server",
    "file_server",
    "hls_server",
    "http_flv_server",
    "live_stream_demo",
    "local_source",
    "pipeline_server",
    "proxy_server",
    "publisher_server",
    "recording_vod_server",
    "mem_probe",
    "play_client",
    "gstreamer_live_play",
    "ffmpeg_live_publish",
    "ipc_camera",
]


def main():
    rc = subprocess.run(["cargo", "build", "--quiet", "-p", "rtflow", "--examples"], cwd=ROOT).returncode
    if rc != 0:
        return rc
    for example in EXAMPLES:
        argv = ["cargo", "run", "--quiet", "-p", "rtflow", "--example", example]
        if example == "local_source":
            argv += ["--features", "test-source"]
        argv += ["--", "--help"]
        rc = subprocess.run(argv, cwd=ROOT, stdout=subprocess.DEVNULL).returncode
        if rc != 0:
            return rc
        print(f"example {example}: CLI OK")
    print("gated examples (built only with their features): rtmp_server, srt_server, dash_server, webrtc_server, multi_protocol_gateway")
    return 0


if __name__ == "__main__":
    sys.exit(main())
