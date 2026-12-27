#!/usr/bin/env bash
# Compatibility shim: canonical implementation is perf_baseline.py (cross-platform).
exec python3 "$(dirname "$0")/perf_baseline.py" "$@"
