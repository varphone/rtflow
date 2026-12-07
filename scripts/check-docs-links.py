#!/usr/bin/env python3
"""Check documentation structure: relative Markdown links and single H1 titles.

Scans README.md, CONTRIBUTING.md, SECURITY.md and docs/**/*.md for
`[text](target)` / `![alt](target)` links, resolves them against the
containing file and fails when the target does not exist. External URLs and
pure anchors are ignored; `#fragment` is checked against the target headings
with a GitHub-like slug.
"""

import re
import sys
import unicodedata
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FILES = [ROOT / "README.md", ROOT / "CONTRIBUTING.md", ROOT / "SECURITY.md"]
FILES += sorted((ROOT / "docs").rglob("*.md"))

LINK = re.compile(r"!?\[([^\]]*)\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
FENCE = re.compile(r"^\s*(```|~~~)")


def slug(text: str) -> str:
    """GitHub-like heading anchor (CJK kept, punctuation dropped)."""
    text = text.strip().lower()
    out = []
    for ch in text:
        if ch.isalnum() or ch in "-_ " or "\u4e00" <= ch <= "\u9fff":
            out.append(ch)
    result = "".join(out).replace(" ", "-")
    while "--" in result:
        result = result.replace("--", "-")
    return result.strip("-")


def headings(path: Path) -> set[str]:
    anchors = set()
    in_fence = False
    for line in path.read_text(encoding="utf-8").splitlines():
        if FENCE.match(line):
            in_fence = not in_fence
            continue
        if in_fence:
            continue
        match = re.match(r"^#{1,6}\s+(.*)", line)
        if match:
            anchors.add(slug(match.group(1)))
    return anchors


def main() -> int:
    cache: dict[Path, set[str]] = {}
    failures = []
    for source in FILES:
        if not source.exists():
            continue
        rel = source.relative_to(ROOT)
        in_fence = False
        for number, line in enumerate(source.read_text(encoding="utf-8").splitlines(), 1):
            if FENCE.match(line):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            for _text, target in LINK.findall(line):
                if target.startswith(("http://", "https://", "mailto:", "tel:")):
                    continue
                if target.startswith("#"):
                    continue
                path_part, _, fragment = target.partition("#")
                path_part = path_part.split("?")[0]
                if not path_part:
                    continue
                resolved = (source.parent / path_part).resolve()
                if not resolved.exists():
                    failures.append(f"{rel}:{number}: missing target {target}")
                    continue
                if fragment and resolved.is_file() and resolved.suffix == ".md":
                    anchors = cache.setdefault(resolved, headings(resolved))
                    if slug(fragment) not in anchors:
                        failures.append(
                            f"{rel}:{number}: missing anchor #{fragment} in {path_part}"
                        )
    # Every document has exactly one H1 (the title); sections use H2+.
    for source in FILES:
        if not source.exists():
            continue
        rel = source.relative_to(ROOT)
        in_fence = False
        titles = []
        for number, line in enumerate(source.read_text(encoding="utf-8").splitlines(), 1):
            if FENCE.match(line):
                in_fence = not in_fence
                continue
            if not in_fence and line.startswith("# "):
                titles.append((number, line))
        if not titles:
            failures.append(f"{rel}: no H1 title")
        elif len(titles) > 1:
            extra = ", ".join(str(number) for number, _ in titles[1:])
            failures.append(f"{rel}: multiple H1 titles (lines {extra})")

    if failures:
        print("error: broken documentation links:")
        for failure in failures:
            print("  " + failure)
        return 1
    print("docs: ok (links and H1 titles)")
    return 0


if __name__ == "__main__":
    sys.exit(main())