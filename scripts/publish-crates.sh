#!/usr/bin/env bash
# Publish every publishable crate at the workspace version.
#
# Why not `cargo publish --workspace`: crates.io rate-limits *new crate*
# creation, and this workspace has ~30 crates that are all new at once. A
# single `--workspace` run stops at the first 429. This loop:
#   - skips versions already on crates.io (safe to re-run after an abort),
#   - paces successful uploads (PUBLISH_INTERVAL, default 60s),
#   - backs off on 429 (PUBLISH_RATE_WAIT, default 120s),
#   - retries dependency ordering on later rounds, since a crate whose
#     dependency is not uploaded yet fails and succeeds next round.
#
# Usage: scripts/publish-crates.sh [expected-version]
set -euo pipefail

repo_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_dir"

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
if [[ -z "$version" ]]; then
    echo "publish-crates: cannot read the workspace version from Cargo.toml" >&2
    exit 1
fi
if [[ $# -ge 1 && -n "${1:-}" && "$1" != "$version" ]]; then
    echo "publish-crates: expected $1, workspace is $version" >&2
    exit 1
fi

registry=${CARGO_REGISTRY:-crates-io}
api=${CRATES_IO_API:-https://crates.io/api/v1/crates}
interval=${PUBLISH_INTERVAL:-60}
rate_wait=${PUBLISH_RATE_WAIT:-120}
max_rounds=${PUBLISH_ROUNDS:-30}

published() {
    curl -sf --max-time 15 "$api/$1/$version" >/dev/null 2>&1
}

# Publish in dependency order (Kahn): cargo publish fails when a crate its
# dependency is not uploaded yet, so the loop below only needs retries for
# transient errors (rate limits), not for ordering.
mapfile -t crates < <(
    cargo metadata --no-deps --format-version 1 \
        | python3 "$repo_dir/scripts/publish-order.py"
)
echo "publish-crates: $version, ${#crates[@]} crates, registry $registry"

for round in $(seq 1 "$max_rounds"); do
    pending=0
    for crate in "${crates[@]}"; do
        if published "$crate"; then
            continue
        fi
        log=$(mktemp)
        # --no-verify: release-check.sh already ran `cargo package --workspace`
        # (which builds every package); re-verifying here recompiles the graph
        # once per crate and dominates the runtime.
        if cargo publish -p "$crate" --no-verify --allow-dirty --registry "$registry" 2>&1 | tee "$log"; then
            echo "publish-crates: published $crate $version"
            rm -f "$log"
            sleep "$interval"
        elif grep -qiE "already (uploaded|exists)|is already uploaded" "$log"; then
            echo "publish-crates: skip $crate (already published)"
            rm -f "$log"
        elif grep -qiE "429|too many new crates|rate limit" "$log"; then
            echo "publish-crates: rate limited on $crate; waiting ${rate_wait}s"
            rm -f "$log"
            pending=$((pending + 1))
            sleep "$rate_wait"
        else
            echo "publish-crates: $crate not uploadable yet (dependency order); retrying next round"
            tail -3 "$log"
            rm -f "$log"
            pending=$((pending + 1))
        fi
    done
    if [[ $pending -eq 0 ]]; then
        echo "publish-crates: OK ($version)"
        exit 0
    fi
    echo "publish-crates: round $round: $pending crate(s) pending"
    sleep "$rate_wait"
done

echo "publish-crates: gave up after $max_rounds rounds; re-run to resume" >&2
exit 1
