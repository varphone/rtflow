#!/usr/bin/env python3
"""Hot-path performance baseline (cross-platform).

1. Criterion benches (RTP send, mount fan-out, FLV muxing) saved under a
   named baseline; compare a later run with:
     cargo bench --bench rtp_send -- --baseline <label>
2. Optional Linux `perf` profile of the same benches (`--profile-time`).

Usage:
  python3 scripts/perf_baseline.py                 # benches only
  RTFLOW_PERF_SECONDS=10 python3 scripts/perf_baseline.py   # + perf record

Allocation budgets live in `tests/alloc/main.rs` (assertions, run by
`cargo test --test alloc`), so a per-frame allocation regression fails CI
without needing a machine-readable perf baseline.

Canonical implementation; perf-baseline.sh is a POSIX compatibility shim.
"""

import os
import shutil
import subprocess
import sys
from datetime import datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCHES = ["rtp_send", "mount_fanout", "flv_mux", "depacketize"]


def main():
    label = sys.argv[1] if len(sys.argv) > 1 else datetime.now().strftime("%Y%m%d-%H%M")
    bench_args = [arg for bench in BENCHES for arg in ("--bench", bench)]
    print(f"== criterion baseline: {label}")
    rc = subprocess.run(["cargo", "bench", *bench_args, "--", "--save-baseline", label], cwd=ROOT).returncode
    if rc != 0:
        return rc
    seconds = os.environ.get("RTFLOW_PERF_SECONDS")
    if seconds:
        if not shutil.which("perf"):
            print("!! perf not found; skipping profile", file=sys.stderr)
            return 0
        (ROOT / "target" / "perf").mkdir(parents=True, exist_ok=True)
        # `rtmp_play` additionally needs `--features rtmp`; run it by hand when
        # profiling the RTMP play path.
        for bench in BENCHES:
            print(f"== perf record --bench {bench} ({seconds}s)")
            data = ROOT / "target" / "perf" / f"{bench}-{label}.data"
            rc = subprocess.run(["perf", "record", "-g", "-F", "999", "-o", str(data), "--", "cargo", "bench", "--bench", bench, "--", "--profile-time", seconds], cwd=ROOT).returncode
            if rc != 0:
                return rc
            report = ROOT / "target" / "perf" / f"{bench}-{label}.txt"
            with open(report, "wb") as out:
                subprocess.run(["perf", "report", "-i", str(data), "--stdio", "--percent-limit", "1"], cwd=ROOT, stdout=out)
            print(f"   report: target/perf/{bench}-{label}.txt")
    else:
        print("== skipping perf profile (set RTFLOW_PERF_SECONDS=<secs> to enable)")
    print("== done")
    return 0


if __name__ == "__main__":
    sys.exit(main())
