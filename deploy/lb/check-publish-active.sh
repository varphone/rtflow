#!/bin/sh
# Exit 0 only when this node currently accepts publish registrations.
# /readyz always returns HTTP 200 (playback works on a standby too),
# so the publish_active field in the response body is the real signal.
# Usage: check-publish-active.sh [http-port]
port=$1
[ -n "$port" ] || port=13080
curl -fs -m 2 "http://127.0.0.1:$port/readyz" | grep -q '"publish_active":true'
