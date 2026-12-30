#!/usr/bin/env python3
"""Verify rtflow admin design tokens meet WCAG AA (4.5:1) contrast.

Usage: python3 scripts/check-admin-contrast.py
"""
import pathlib
import re
import sys

CSS = pathlib.Path(__file__).resolve().parent.parent / "crates/rtflow-admin/ui/src/styles/app.css"
AA = 4.5

def luminance(hex_color):
    rgb = [int(hex_color[i:i + 2], 16) / 255 for i in (1, 3, 5)]
    linear = [c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4 for c in rgb]
    return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2]

def contrast(a, b):
    hi, lo = sorted([luminance(a), luminance(b)], reverse=True)
    return (hi + 0.05) / (lo + 0.05)

def tokens(block):
    return dict(re.findall(r"(--[a-z0-9-]+):\s*(#[0-9a-fA-F]{6})", block))

def section(text, marker):
    start = text.index(marker)
    end = text.index("}", start)
    return tokens(text[start:end])

def main():
    css = CSS.read_text()
    themes = {
        "dark": section(css, ":root {"),
        "light": section(css, '[data-theme="light"] {'),
    }
    pairs = [
        # foreground token, background token, usage
        ("--text", "--surface-1", "body text"),
        ("--text", "--surface-2", "table/hover text"),
        ("--text", "--surface-3", "active surface text"),
        ("--muted", "--surface-1", "secondary text"),
        ("--muted", "--surface-2", "table header text"),
        ("--muted", "--surface-3", "active segment text"),
        ("--faint", "--surface-1", "hint text"),
        ("--faint", "--surface-2", "cell-sub text"),
        ("--faint", "--surface-3", "muted badge/active surface"),
        ("--accent", "--surface-1", "link"),
        ("--accent", "--surface-3", "link on active surface"),
        ("--ok", "--surface-2", "ok badge"),
        ("--warn", "--surface-2", "warn badge"),
        ("--warn", "--surface-3", "warn on active surface"),
        ("--bad", "--surface-2", "danger button/badge"),
        ("--bad", "--surface-3", "danger on active surface"),
    ]
    failures = []
    for name, t in themes.items():
        for fg, bg, usage in pairs:
            ratio = contrast(t[fg], t[bg])
            if ratio < AA:
                failures.append(f"{name}: {fg} ({t[fg]}) on {bg} ({t[bg]}) = {ratio:.2f}:1 < {AA} [{usage}]")
        for btn_bg in ("--accent-strong", "--accent-hover", "--bad-strong"):
            ratio = contrast("#ffffff", t[btn_bg])
            if ratio < AA:
                failures.append(f"{name}: #ffffff on {btn_bg} ({t[btn_bg]}) = {ratio:.2f}:1 < {AA} [primary button]")
    if failures:
        print("WCAG AA contrast violations:")
        for line in failures:
            print("  " + line)
        return 1
    print(f"contrast: ok ({len(themes)} themes, {len(pairs) + 3} pairs >= {AA}:1)")
    return 0

if __name__ == "__main__":
    sys.exit(main())
