#!/usr/bin/env python3
"""Print publishable workspace crates in dependency order (Kahn)."""

import json
import sys

meta = json.load(sys.stdin)
pkgs = {p["name"]: p for p in meta["packages"] if p.get("publish") != []}
internal = set(pkgs)
deps = {
    name: {d["name"] for d in pkg["dependencies"] if d["name"] in internal}
    for name, pkg in pkgs.items()
}
order = []
ready = [name for name in pkgs if not deps[name]]
while ready:
    name = ready.pop(0)
    order.append(name)
    for other in pkgs:
        if other in order or other in ready:
            continue
        deps[other].discard(name)
        if not deps[other]:
            ready.append(other)
leftover = [name for name in pkgs if name not in order]
if leftover:
    print(
        "publish-order: dependency cycle among: " + ", ".join(sorted(leftover)),
        file=sys.stderr,
    )
    sys.exit(1)
print('\n'.join(order))