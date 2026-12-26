#!/usr/bin/env bash
# RTSP protocol completeness/correctness check of rtflow against the
# live555 reference implementation (official test programs from
# https://download.live555.com/live.2026.12.26.tar.gz).
#
# Phases:
#   A  live555 self-check (its server + openRTSP client)
#   B  rtflow proxy pull  <- live555MediaServer (containers/codecs/transports)
#   C  openRTSP pull      <- rtflow (ffmpeg publishers, TCP/UDP)
#   D  raw dialogue probes (RTSP methods/transports/errors, both servers)
#   E  rtflow Digest auth dialogue (live555MediaServer has no auth mode)
#
# Environment overrides: LIVE555_DIR, LIVE555_TARBALL_URL, FFMPEG_BIN,
# FFPROBE_BIN, SERVER_BIN, KEEP_WORK=1. Fixed loopback ports:
# live555MediaServer always binds 8554; rtflow phases reuse 8554
# sequentially (phase B uses 8557 to coexist with live555).
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
if [ -x "$HOME/.local/opt/ffmpeg/ffmpeg" ]; then FFMPEG_BIN=${FFMPEG_BIN:-$HOME/.local/opt/ffmpeg/ffmpeg}; FFPROBE_BIN=${FFPROBE_BIN:-$HOME/.local/opt/ffmpeg/ffprobe}; else FFMPEG_BIN=${FFMPEG_BIN:-ffmpeg}; FFPROBE_BIN=${FFPROBE_BIN:-ffprobe}; fi
SERVER_BIN=${SERVER_BIN:-$ROOT/target/release/rtflow-server}
WORK=$(mktemp -d /tmp/rtsp-live555-check-XXXXXX)
PASSES=0; FAILURES=0; XFAILS=0; PIDS=()
note() { echo "== $*"; }
pass() { PASSES=$((PASSES+1)); echo "PASS $1 $2"; }
fail() { FAILURES=$((FAILURES+1)); echo "FAIL $1 $2"; }
xfail() { XFAILS=$((XFAILS+1)); echo "XFAIL $1 $2"; }
kill_all() {
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill -9 "$p" 2>/dev/null; done
  pkill -9 -f live555MediaServer 2>/dev/null
  pkill -9 -x rtflow-server 2>/dev/null
  pkill -9 ffmpeg 2>/dev/null
  true
}
wait_free() {
  local port=$1 i
  for i in $(seq 1 40); do ss -ltn 2>/dev/null | grep -q ":$port " || return 0; sleep 0.5; done
  echo "port $port still in use" >&2; return 1
}
cleanup() { kill_all; if [ "${KEEP_WORK:-0}" = 1 ] || [ "$FAILURES" != 0 ]; then echo "logs kept under $WORK"; else rm -rf "$WORK"; fi; }
trap cleanup EXIT

ensure_live555() {
  LIVE555_DIR=${LIVE555_DIR:-/tmp/live555-src/live}
  if [ -x "$LIVE555_DIR/mediaServer/live555MediaServer" ] && [ -x "$LIVE555_DIR/testProgs/openRTSP" ]; then return 0; fi
  local url=${LIVE555_TARBALL_URL:-https://download.live555.com/live.2026.12.26.tar.gz}
  local build=/tmp/live555-build-official
  note "building live555 from $url"
  rm -rf "$build"; mkdir -p "$build"
  curl -sL --max-time 180 "$url" -o "$build/live.tar.gz" || return 1
  tar xzf "$build/live.tar.gz" -C "$build" || return 1
  (cd "$build/live" && ./genMakefiles linux >/dev/null 2>&1 && make -j"$(nproc)" >"$build/make.log" 2>&1) || return 1
  LIVE555_DIR="$build/live"
}

ensure_server() {
  if [ ! -x "$SERVER_BIN" ]; then cargo build --release -p rtflow-server || return 1; fi
}

gen_media() {
  local m=$WORK/media; mkdir -p "$m"; cd "$m"
  local F="testsrc2=size=640x360:rate=25:duration=6"
  local A="sine=frequency=440:sample_rate=48000:duration=6"
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$F" -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -f h264 vid_h264.264 || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$F" -c:v libx265 -preset ultrafast -g 50 -pix_fmt yuv420p -f hevc vid_h265.265 || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$A" -c:a aac -f adts tone.aac || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$F" -f lavfi -i "$A" -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -shortest av.mkv || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$F" -f lavfi -i "$A" -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -f mpegts sample.ts || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$A" -c:a libmp3lame -f mp3 tone.mp3 || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$A" -c:a libopus -f ogg opus.ogg || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$F" -c:v libvpx -b:v 400k -deadline realtime -cpu-used 8 -g 50 -pix_fmt yuv420p vp8.webm || return 1
  $FFMPEG_BIN -hide_banner -loglevel error -y -f lavfi -i "$F" -c:v libvpx-vp9 -b:v 400k -deadline realtime -cpu-used 8 -g 50 -pix_fmt yuv420p sample-vp9.webm || return 1
  cd "$ROOT"
}

l5_probe() {
  python3 -c "import socket,sys; s=socket.create_connection((sys.argv[1],8554),timeout=2); s.sendall(b'OPTIONS rtsp://x/y RTSP/1.0\r\nCSeq: 1\r\n\r\n'); d=s.recv(100); sys.exit(0 if d.startswith(b'RTSP') else 1)" "$1" 2>/dev/null
}

start_live555() {
  # live555MediaServer binds 8554 on IPv4+IPv6 normally, but a bind racing
  # TIME_WAIT sockets can leave it on IPv6 only; retry until reachable and
  # record which family answered (L5_HOST bare, L5_URLHOST for URLs).
  local try=0
  L5_HOST=127.0.0.1; L5_URLHOST=127.0.0.1
  while [ $try -lt 4 ]; do
    (cd "$WORK/media" && nohup "$LIVE555_DIR/mediaServer/live555MediaServer" >"$WORK/live555.log" 2>&1) &
    sleep 2
    if l5_probe 127.0.0.1; then L5_HOST=127.0.0.1; L5_URLHOST=127.0.0.1; return 0; fi
    if l5_probe ::1; then L5_HOST=::1; L5_URLHOST='[::1]'; return 0; fi
    pkill -9 -f live555MediaServer 2>/dev/null; sleep 2; try=$((try+1))
  done
  echo "live555MediaServer did not become reachable" >&2; return 1
}

# decodable_count <url> : prints "<frames> <decode_seconds>" (ffmpeg decode, 4s)
decodable_count() {
  local url=$1 log=$WORK/decode-tmp.log
  timeout -k 2 15 $FFMPEG_BIN -hide_banner -loglevel info -rtsp_transport tcp -i "$url" -t 4 -f null - >"$log" 2>&1
  local frames=$(grep -oE 'frame=[ ]*[0-9]+' "$log" | tail -1 | grep -oE '[0-9]+$');
  local t=$(grep -oE 'time=[0-9:.]+' "$log" | tail -1 | cut -d= -f2);
  local secs=$(echo "$t" | awk -F: '{print $1*3600+$2*60+$3}');
  echo "${frames:-0} ${secs:-0}"
}

wait_publish() { # <url> : 0 when ffprobe sees a codec
  local url=$1 i
  for i in $(seq 1 20); do
    timeout -k 2 6 $FFPROBE_BIN -v error -rtsp_transport tcp -show_entries stream=codec_name -of csv=p=0 "$url" 2>/dev/null | grep -q . && return 0
    sleep 1
  done
  return 1
}

phase_a() {
  note "A: live555 self-check (openRTSP <- live555MediaServer)"
  start_live555
  local dir=$WORK/selfcheck; mkdir -p "$dir"
  (cd "$dir" && timeout -k 2 15 "$LIVE555_DIR/testProgs/openRTSP" -t -d 5 rtsp://$L5_URLHOST:8554/vid_h264.264 >"$WORK/selfcheck.log" 2>&1); local rc=$?
  local frames=0; [ -f "$dir/video-H264-1" ] && frames=$(timeout -k 2 10 $FFPROBE_BIN -v error -count_frames -show_entries stream=nb_read_frames -of csv=p=0 "$dir/video-H264-1" 2>/dev/null | head -1)
  if [ "$rc" = 0 ] && [ "${frames:-0}" -gt 50 ] 2>/dev/null; then pass live555-selfcheck "openRTSP rc=0 frames=$frames"; else fail live555-selfcheck "rc=$rc frames=$frames (reference sanity broken; later phases meaningless)"; fi
  kill_all; wait_free 8554
}

phase_b() {
  note "B: rtflow proxy pull <- live555MediaServer"
  start_live555
  local cfg=$WORK/rtflow-proxy.toml
  {
    echo "[server]"; echo "name = \"l5-pull\""; echo "state_dir = \"$WORK/state-b\""; echo
    echo "[rtsp]"; echo "listen = \"127.0.0.1:8557\""; echo
    echo "[http]"; echo "listen = \"127.0.0.1:3001\""; echo "admin = false"; echo
    local entry name file trans expect
    for entry in "h264|vid_h264.264|tcp|h264" "h264udp|vid_h264.264|udp|h264" "h265|vid_h265.265|tcp|hevc" "mkv|av.mkv|tcp|h264" "aac|tone.aac|tcp|aac" "mp3|tone.mp3|tcp|mp3" "opus|opus.ogg|tcp|opus" "vp8|vp8.webm|tcp|vp8" "vp9|sample-vp9.webm|tcp|vp9" "ts|sample.ts|tcp|"; do
      name=${entry%%|*}; local rest=${entry#*|}; file=${rest%%|*}; rest=${rest#*|}; trans=${rest%%|*}; expect=${rest#*|}
      echo "[[proxy.mounts]]"; echo "path = \"/live/$name\""; echo "enabled = true"; echo "mode = \"always\""; echo "[[proxy.mounts.upstreams]]"; echo "url = \"rtsp://$L5_URLHOST:8554/$file\""; echo "transport = \"$trans\""; echo
    done
  } > "$cfg"
  rm -rf "$WORK/state-b"
  "$SERVER_BIN" --config "$cfg" >"$WORK/rtflow-b.log" 2>&1 & PIDS+=($!)
  sleep 3
  local entry name file trans expect url codecs res frames secs
  for entry in "h264|vid_h264.264|tcp|h264" "h264udp|vid_h264.264|udp|h264" "h265|vid_h265.265|tcp|hevc" "mkv|av.mkv|tcp|h264" "aac|tone.aac|tcp|aac" "mp3|tone.mp3|tcp|mp3" "opus|opus.ogg|tcp|opus" "vp8|vp8.webm|tcp|vp8" "vp9|sample-vp9.webm|tcp|vp9" "ts|sample.ts|tcp|"; do
    name=${entry%%|*}; local rest=${entry#*|}; file=${rest%%|*}; rest=${rest#*|}; trans=${rest%%|*}; expect=${rest#*|}
    url="rtsp://127.0.0.1:8557/live/$name"
    codecs=$(timeout -k 2 12 $FFPROBE_BIN -v error -rtsp_transport tcp -show_entries stream=codec_name -of csv=p=0 "$url" 2>/dev/null | paste -sd, -)
    res=$(decodable_count "$url"); frames=${res%% *}; secs=${res#* }
    # Finite files loop in the mount; a pull may land on the file tail, so
    # retry a couple of times and keep the best decode extent.
    local attempt=1
    while [ $attempt -lt 3 ] && [ -n "$expect" ]; do
      if awk "BEGIN{exit !($frames > 20 || $secs >= 3.0)}"; then break; fi
      res=$(decodable_count "$url"); frames=${res%% *}; secs=${res#* }
      attempt=$((attempt+1))
    done
    local ok=0
    if [ -n "$expect" ] && echo ",$codecs," | grep -q ",$expect,"; then
      awk "BEGIN{exit !($frames > 20 || $secs >= 3.0)}" && ok=1
    fi
    if [ "$ok" = 1 ]; then pass "rtflow-pull-$name" "codecs=$codecs frames=$frames secs=$secs";
    elif [ "$name" = vp9 ]; then xfail rtflow-pull-vp9 "codecs=$codecs frames=$frames (live555 VP9/WebM RTP payloads fail B/M checks in ffmpeg too; openRTSP stack tolerates)";
    elif [ "$name" = ts ]; then xfail rtflow-pull-ts "codecs=$codecs (single MP2T subsession / payload 33: no TS-over-RTP ingest)";
    else fail "rtflow-pull-$name" "codecs=$codecs frames=$frames secs=$secs"; fi
  done
  kill_all; wait_free 8554; wait_free 8557
}

openrtsp_case() { # name kind(vframes|vbytes|xav1) mode path -- publisher...
  local name=$1 kind=$2 mode=$3 path=$4; shift 4; [ "$1" = "--" ] && shift
  "$@" >"$WORK/pub-$name-$mode.log" 2>&1 & local pub=$!
  local url="rtsp://127.0.0.1:8554$path"
  if ! wait_publish "$url"; then fail "openrtsp-$name-$mode" "publisher never became describable: $(head -2 "$WORK/pub-$name-$mode.log")"; kill -9 $pub 2>/dev/null; return; fi
  local dir=$WORK/ortsp-$name-$mode; mkdir -p "$dir"
  local flag=""; [ "$mode" = tcp ] && flag="-t"
  (cd "$dir" && timeout -k 2 15 "$LIVE555_DIR/testProgs/openRTSP" $flag -d 3 "$url" >"$WORK/ortsp-$name-$mode.log" 2>&1); local rc=$?
  kill -9 $pub 2>/dev/null; wait $pub 2>/dev/null
  local vf=0 sz=0
  for f in "$dir"/video-*; do [ -f "$f" ] || continue; sz=$(stat -c%s "$f"); vf=$(timeout -k 2 10 $FFPROBE_BIN -v error -count_frames -show_entries stream=nb_read_frames -of csv=p=0 "$f" 2>/dev/null | head -1); break; done
  case "$kind" in
    vframes) if [ "$rc" = 0 ] && [ "${vf:-0}" -gt 20 ] 2>/dev/null; then pass "openrtsp-$name-$mode" "rc=0 frames=$vf"; else fail "openrtsp-$name-$mode" "rc=$rc frames=$vf log_tail=$(tail -1 "$WORK/ortsp-$name-$mode.log")"; fi;;
    vbytes) if [ "$rc" = 0 ] && [ "$sz" -gt 20000 ]; then pass "openrtsp-$name-$mode" "rc=0 dump_bytes=$sz (raw VP9 dump is not ffprobe-countable)"; else fail "openrtsp-$name-$mode" "rc=$rc dump_bytes=$sz"; fi;;
    xvp9) if [ "$rc" = 0 ] && [ "$sz" -gt 20000 ]; then pass "openrtsp-$name-$mode" "rc=0 dump_bytes=$sz (live555 gained the standard VP9 layout; update expectation)"; else xfail "openrtsp-$name-$mode" "dump_bytes=$sz (live555 VP9 descriptor B=0x10/E=0x08 is off by one bit vs draft-ietf-payload-vp9 B=0x08/E=0x04; ffmpeg agrees with rtflow)"; fi;;
    xav1)
      if grep -q "payload format unknown" "$WORK/ortsp-$name-$mode.log"; then xfail "openrtsp-$name-$mode" "live555 has no AV1 RTP depacketizer (payload format unknown)";
      elif [ "${vf:-0}" -gt 20 ] 2>/dev/null; then pass "openrtsp-$name-$mode" "frames=$vf (live555 gained AV1 support; update expectation)";
      else fail "openrtsp-$name-$mode" "rc=$rc frames=$vf"; fi;;
  esac
}

phase_c() {
  note "C: openRTSP pull <- rtflow (ffmpeg publishers)"
  rm -rf "$WORK/state-c"
  cat > "$WORK/rtflow-c.toml" <<EOF
[server]
name = "l5-ortsp"
state_dir = "$WORK/state-c"

[rtsp]
listen = "127.0.0.1:8554"

[http]
listen = "127.0.0.1:3000"
admin = false

[hls]
enabled = true
low_latency = false
EOF
  "$SERVER_BIN" --config "$WORK/rtflow-c.toml" >"$WORK/rtflow-c.log" 2>&1 & PIDS+=($!)
  sleep 3
  local F="testsrc2=size=640x360:rate=25" A="sine=frequency=440:sample_rate=48000"
  openrtsp_case h264 vframes tcp /live/bench -- $FFMPEG_BIN -hide_banner -loglevel warning -nostdin -re -f lavfi -i "$F" -f lavfi -i "$A" -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/bench
  openrtsp_case h264 vframes udp /live/bench -- $FFMPEG_BIN -hide_banner -loglevel warning -nostdin -re -f lavfi -i "$F" -f lavfi -i "$A" -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/bench
  openrtsp_case h265 vframes tcp /live/bench265 -- $FFMPEG_BIN -hide_banner -loglevel warning -nostdin -re -f lavfi -i "$F" -c:v libx265 -preset ultrafast -g 50 -pix_fmt yuv420p -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/bench265
  openrtsp_case vp9 xvp9 tcp /live/benchvp9 -- $FFMPEG_BIN -hide_banner -loglevel warning -nostdin -re -f lavfi -i "$F" -c:v libvpx-vp9 -b:v 400k -deadline realtime -cpu-used 8 -g 50 -pix_fmt yuv420p -strict -2 -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/benchvp9
  openrtsp_case av1 xav1 tcp /live/benchav1 -- $FFMPEG_BIN -hide_banner -loglevel warning -nostdin -re -f lavfi -i "$F" -c:v libsvtav1 -preset 12 -crf 45 -g 50 -pix_fmt yuv420p -strict -2 -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/benchav1
  kill_all; wait_free 8554
}

phase_d() {
  note "D: raw RTSP dialogue probes (live555 vs rtflow)"
  start_live555
  python3 "$ROOT/scripts/rtsp-live555-check/dialog.py" live555-mkv $L5_HOST 8554 /av.mkv >"$WORK/dlg-l5mkv.jsonl" 2>"$WORK/dlg-l5mkv.err"
  python3 "$ROOT/scripts/rtsp-live555-check/dialog.py" live555-264 $L5_HOST 8554 /vid_h264.264 >"$WORK/dlg-l5264.jsonl" 2>"$WORK/dlg-l5264.err"
  kill_all; wait_free 8554
  rm -rf /tmp/rtflow-cross-check-state
  "$SERVER_BIN" --config scripts/cross-check/rtflow.toml >"$WORK/rtflow-d.log" 2>&1 & PIDS+=($!)
  sleep 3
  $FFMPEG_BIN -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/bench >"$WORK/pub-d.log" 2>&1 & PIDS+=($!)
  if wait_publish rtsp://127.0.0.1:8554/live/bench; then
    python3 "$ROOT/scripts/rtsp-live555-check/dialog.py" rtflow 127.0.0.1 8554 /live/bench >"$WORK/dlg-rtflow.jsonl" 2>"$WORK/dlg-rtflow.err"
    python3 "$ROOT/scripts/rtsp-live555-check/assert_dialog.py" "$WORK/dlg-l5mkv.jsonl" "$WORK/dlg-l5264.jsonl" "$WORK/dlg-rtflow.jsonl" >"$WORK/assert-dialog.log" 2>&1; local rc=$?
    grep '^FAIL' "$WORK/assert-dialog.log" || true
    if [ "$rc" = 0 ]; then pass dialogue-assertions "$(tail -1 "$WORK/assert-dialog.log")"; else fail dialogue-assertions "$(tail -1 "$WORK/assert-dialog.log")"; fi
  else
    fail dialogue-assertions "rtflow publisher never became describable"
  fi
  kill_all; wait_free 8554
}

phase_e() {
  note "E: rtflow Digest auth dialogue"
  rm -rf "$WORK/state-e"
  cat > "$WORK/rtflow-e.toml" <<EOF
[server]
name = "l5-auth"
state_dir = "$WORK/state-e"

[rtsp]
listen = "127.0.0.1:8554"

[http]
listen = "127.0.0.1:3000"
admin = false

[auth]
mode = "digest"
realm = "rtflow"

[[auth.users]]
username = "alice"
password = "secret"
roles = ["read", "publish"]
EOF
  "$SERVER_BIN" --config "$WORK/rtflow-e.toml" >"$WORK/rtflow-e.log" 2>&1 & PIDS+=($!)
  sleep 3
  python3 "$ROOT/scripts/rtsp-live555-check/auth_probe.py" >"$WORK/auth-probe.log" 2>&1
  if grep -q "CHALLENGE: RTSP/1.0 401" "$WORK/auth-probe.log" && grep -q 'WWW-Authenticate: Digest realm=' "$WORK/auth-probe.log" && grep -q "AUTHENTICATED: RTSP/1.0 404" "$WORK/auth-probe.log" && grep -q "WRONG-PASSWORD: RTSP/1.0 401" "$WORK/auth-probe.log"; then
    pass rtflow-digest-auth "401 Digest challenge accepted correct response, rejected wrong password"
  else
    fail rtflow-digest-auth "see $WORK/auth-probe.log: $(paste -sd' | ' "$WORK/auth-probe.log" | head -c 200)"
  fi
  kill_all; wait_free 8554
}

note "ffmpeg: $($FFMPEG_BIN -version 2>/dev/null | head -1)"
kill_all; wait_free 8554; wait_free 8557
ensure_live555 || { echo "live555 build failed, see /tmp/live555-build-official/make.log" >&2; exit 2; }
ensure_server || { echo "rtflow-server build failed" >&2; exit 2; }
gen_media || { echo "media generation failed" >&2; exit 2; }
phase_a
phase_b
phase_c
phase_d
phase_e
echo "SUMMARY pass=$PASSES fail=$FAILURES xfail=$XFAILS"
[ "$FAILURES" = 0 ]
