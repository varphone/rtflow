#!/usr/bin/env bash
# Compatibility shim: canonical implementation is check_docs_paths.py (cross-platform).
exec python3 "$(dirname "$0")/check_docs_paths.py" "$@"
