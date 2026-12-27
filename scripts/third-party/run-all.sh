#!/usr/bin/env bash
# Third-party compatibility matrix dispatcher.
#
# Runs the shell harnesses that must NOT enter default `cargo test`:
#   - scripts/cross-check/run.sh        (FFmpeg/GStreamer/MediaMTX/Python RTMPS)
#   - scripts/rtsp-live555-check/run.sh (live555 reference)
# Opt-in extras:
#   RUN_RUST_THIRD_PARTY=1  cargo suites gated behind the `third-party` feature
#   RUN_BENCH=1             print performance-comparison entry points
# See docs/architecture/third-party-test-matrix.md for the full matrix.
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
FAILURES=0
run_suite() {
  local name=$1; shift
  echo "== $name: $*"
  if "$@"; then echo "PASS $name"; else echo "FAIL $name"; FAILURES=$((FAILURES + 1)); fi
}
run_suite cross-check bash scripts/cross-check/run.sh
run_suite live555 bash scripts/rtsp-live555-check/run.sh
if [ "${RUN_RUST_THIRD_PARTY:-0}" = 1 ]; then
  run_suite rust-interop cargo test -p rtflow --features third-party --test interop -- --ignored
  run_suite rust-server-ffmpeg cargo test -p rtflow-server --features third-party --test dash --test srt_pull --test srt_push --test srt_encryption --test streaming
  run_suite rust-gst cargo test -p rtflow-gst --features third-party --test transcoder -- --ignored
fi
if [ "${RUN_BENCH:-0}" = 1 ]; then
  echo "== bench (manual orchestration required)"
  echo "   competitor latency/CPU: python3 scripts/bench/bench.py --help"
  echo "   criterion baseline:     bash scripts/perf-baseline.sh <label>"
fi
echo "THIRD_PARTY_SUMMARY failures=$FAILURES"
[ "$FAILURES" = 0 ]
