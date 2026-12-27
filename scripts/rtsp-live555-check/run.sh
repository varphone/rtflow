#!/usr/bin/env bash
# Compatibility shim: canonical implementation is run.py (cross-platform).
exec python3 "$(dirname "$0")/run.py" "$@"
