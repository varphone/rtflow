#!/usr/bin/env bash
# Hot-path performance baseline.
#
# 1. Criterion benches (RTP send, mount fan-out, FLV muxing) saved under a
#    named baseline; compare a later run with:
#      cargo bench --bench rtp_send -- --baseline <label>
# 2. Optional Linux `perf` profile of the same benches (`--profile-time`).
#
# Usage:
#   ./scripts/perf-baseline.sh                 # benches only
#   RTFLOW_PERF_SECONDS=10 ./scripts/perf-baseline.sh   # + perf record
#
# Allocation budgets live in `tests/alloc/main.rs` (assertions, run by
# `cargo test --test alloc`), so a per-frame allocation regression fails CI
# without needing a machine-readable perf baseline.
set -euo pipefail

cd "$(dirname "$0")/.."

label="${1:-$(date +%Y%m%d-%H%M)}"
benches=(--bench rtp_send --bench mount_fanout --bench flv_mux --bench depacketize)

echo "== criterion baseline: $label"
cargo bench "${benches[@]}" -- --save-baseline "$label"

if [[ -n "${RTFLOW_PERF_SECONDS:-}" ]]; then
  if ! command -v perf >/dev/null 2>&1; then
    echo "!! perf not found; skipping profile" >&2
    exit 0
  fi
  mkdir -p target/perf
  # `rtmp_play` additionally needs `--features rtmp`; run it by hand when
  # profiling the RTMP play path.
  for bench in rtp_send mount_fanout flv_mux depacketize; do
    echo "== perf record --bench $bench (${RTFLOW_PERF_SECONDS}s)"
    perf record -g -F 999 -o "target/perf/$bench-$label.data" -- \
      cargo bench --bench "$bench" -- --profile-time "$RTFLOW_PERF_SECONDS"
    perf report -i "target/perf/$bench-$label.data" --stdio --percent-limit 1 \
      > "target/perf/$bench-$label.txt" || true
    echo "   report: target/perf/$bench-$label.txt"
  done
else
  echo "== skipping perf profile (set RTFLOW_PERF_SECONDS=<secs> to enable)"
fi

echo "== done"