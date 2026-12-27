#!/usr/bin/env bash
# Compatibility shim: canonical implementation is check_examples.py (cross-platform).
exec python3 "$(dirname "$0")/check_examples.py" "$@"
