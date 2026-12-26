#!/usr/bin/env bash
# Chrome headless smoke: WHEP AV1 + HLS AV1/VP9 playback in a real browser.
#
# Prerequisites (env-overridable):
#   CHROME_BIN  chrome-headless-shell (Chrome for Testing) or google-chrome
#   FFMPEG_BIN  ffmpeg with libsvtav1 + libvpx-vp9 (newer than 6.1 for
#               AV1/VP9 RTP SDP; this repo test box uses a master build)
#   SERVER_BIN  rtflow-server binary (default: target/debug/rtflow-server;
#               build with: cargo build -p rtflow-server)
#   node >= 20 (built-in WebSocket + fetch for the CDP driver)
#
# Fixed loopback ports: 8554 RTSP, 3000 HTTP, 8000 pages, 9222 CDP.
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
SMOKE="$ROOT/scripts/chrome-smoke"
SERVER_BIN=${SERVER_BIN:-"$ROOT/target/debug/rtflow-server"}
FFMPEG_BIN=${FFMPEG_BIN:-ffmpeg}
CHROME_BIN=${CHROME_BIN:-chrome-headless-shell}
NODE_BIN=${NODE_BIN:-node}
WORK=$(mktemp -d)
PIDS=()
cleanup() {
    for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null; done
    pkill -f "ffmpeg.*live/(av1|vp9)" 2>/dev/null
    rm -rf "$WORK" /tmp/rtflow-chrome-smoke-state
    rm -f "$SMOKE/www/hls.min.js"
}
trap cleanup EXIT

cp "$ROOT/crates/rtflow-admin/src/assets/hls.min.js" "$SMOKE/www/"
rm -rf /tmp/rtflow-chrome-smoke-state

"$SERVER_BIN" --config "$SMOKE/config.toml" > "$WORK/server.log" 2>&1 &
PIDS+=($!)
python3 -m http.server 8000 --bind 127.0.0.1 --directory "$SMOKE/www" > "$WORK/www.log" 2>&1 &
PIDS+=($!)
"$CHROME_BIN" --no-sandbox --disable-gpu --disable-dev-shm-usage \
    --disable-web-security --autoplay-policy=no-user-gesture-required \
    --remote-debugging-port=9222 --user-data-dir="$WORK/chrome-profile" \
    about:blank > "$WORK/chrome.log" 2>&1 &
PIDS+=($!)
sleep 3

"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re \
    -f lavfi -i testsrc2=size=640x360:rate=25 \
    -c:v libsvtav1 -preset 12 -crf 45 -g 50 -pix_fmt yuv420p -strict -2 \
    -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/av1 > "$WORK/av1.log" 2>&1 &
PIDS+=($!)
"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re \
    -f lavfi -i testsrc2=size=640x360:rate=25 \
    -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -g 50 -pix_fmt yuv420p -strict -2 \
    -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/vp9 > "$WORK/vp9.log" 2>&1 &
PIDS+=($!)
sleep 12

fail=0
check() {
    name=$1; url=$2; shot=$3
    if "$NODE_BIN" "$SMOKE/cdp.mjs" "$url" "$WORK/$shot" 70; then
        echo "PASS $name"
    else
        echo "FAIL $name (logs under $WORK were removed; rerun with bash -x for detail)"
        fail=1
    fi
}
check whep-av1 "http://127.0.0.1:8000/whep.html" whep-av1.png
check hls-av1 "http://127.0.0.1:8000/hls.html?src=http://127.0.0.1:3000/hls/live/av1/index.m3u8" hls-av1.png
check hls-vp9 "http://127.0.0.1:8000/hls.html?src=http://127.0.0.1:3000/hls/live/vp9/index.m3u8" hls-vp9.png
exit $fail
