#!/usr/bin/env python3
"""Reject stale crate names and crate-root module paths in user-facing docs.

Historically the crate was called `rtspflow`/`rtsp`, so docs kept writing
`rtsp::Result`, `rtsp::media`, ... long after the rename to `rtflow`.
Bare `rtsp::` is *not* flagged: it is the legitimate `rtflow::rtsp` module
(e.g. `rtsp::Message`, `rtsp::sdp`).

Canonical implementation; check-docs-paths.sh is a POSIX compatibility shim.
"""

import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PATTERN = re.compile(r"\brtspflow\b|(^|[^:a-zA-Z_])rtsp::(Result|media|rtp|rtcp|recording|tls|server|client|mount|error)\b")


def main():
    status = 0
    targets = []
    readme = ROOT / "README.md"
    if readme.exists():
        targets.append(readme)
    docs = ROOT / "docs"
    if docs.exists():
        targets += [p for p in sorted(docs.rglob("*.md")) if "archive" not in p.relative_to(docs).parts]
    hits = []
    for path in targets:
        rel = path.relative_to(ROOT).as_posix()
        for lineno, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
            if PATTERN.search(line):
                hits.append(f"{rel}:{lineno}:{line}")
    if hits:
        print("error: stale crate/module references (use rtflow:: instead):")
        print("\n".join(hits))
        status = 1
    # Relative links must resolve (renames and new docs update the index).
    rc = subprocess.run([sys.executable, str(ROOT / "scripts" / "check-docs-links.py")], cwd=ROOT).returncode
    if rc != 0:
        status = 1
    if status == 0:
        print("docs-paths: ok")
    return status


if __name__ == "__main__":
    sys.exit(main())
