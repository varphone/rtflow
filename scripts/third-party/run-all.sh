#!/usr/bin/env bash
# Compatibility shim: canonical implementation is run_all.py (cross-platform).
exec python3 "$(dirname "$0")/run_all.py" "$@"
