#!/usr/bin/env python3
"""Third-party compatibility matrix dispatcher (cross-platform).

Runs the shell-free harnesses that must NOT enter default `cargo test`:
  - scripts/cross-check/run.py        (FFmpeg/GStreamer/MediaMTX/Python RTMPS)
  - scripts/rtsp-live555-check/run.py (live555 reference)
Opt-in extras:
  --only rust / RUN_RUST_THIRD_PARTY=1   cargo suites gated behind the `third-party` feature
  --only bench / RUN_BENCH=1            print performance-comparison entry points
See docs/architecture/third-party-test-matrix.md for the full matrix.
run-all.sh remains a POSIX compatibility shim.
"""

import argparse
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent


def main():
    parser = argparse.ArgumentParser(description="Run third-party compatibility suites")
    parser.add_argument("--only", choices=["all", "cross-check", "live555", "rust", "bench"], default="all")
    args = parser.parse_args()
    only = args.only
    want_rust = only == "rust" or (only == "all" and os.environ.get("RUN_RUST_THIRD_PARTY") == "1")
    want_bench = only == "bench" or (only == "all" and os.environ.get("RUN_BENCH") == "1")
    failures = 0

    def run_suite(name, argv):
        nonlocal failures
        print(f"== {name}: {' '.join(argv)}", flush=True)
        rc = subprocess.run(argv, cwd=ROOT).returncode
        if rc == 0:
            print(f"PASS {name}", flush=True)
        else:
            print(f"FAIL {name}", flush=True)
            failures += 1

    py = sys.executable
    if only in ("all", "cross-check"):
        run_suite("cross-check", [py, str(ROOT / "scripts" / "cross-check" / "run.py")])
    if only in ("all", "live555"):
        run_suite("live555", [py, str(ROOT / "scripts" / "rtsp-live555-check" / "run.py")])
    if want_rust:
        run_suite("rust-interop", ["cargo", "test", "-p", "rtflow", "--features", "third-party", "--test", "interop", "--", "--ignored"])
        run_suite("rust-server-ffmpeg", ["cargo", "test", "-p", "rtflow-server", "--features", "third-party", "--test", "dash", "--test", "srt_pull", "--test", "srt_push", "--test", "srt_encryption", "--test", "streaming"])
        run_suite("rust-gst", ["cargo", "test", "-p", "rtflow-gst", "--features", "third-party", "--test", "transcoder", "--", "--ignored"])
    if want_bench:
        print("== bench (manual orchestration required)")
        print("   competitor latency/CPU: python3 scripts/bench/bench.py --help")
        print("   criterion baseline:     python3 scripts/perf_baseline.py <label>")
    print(f"THIRD_PARTY_SUMMARY failures={failures}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
