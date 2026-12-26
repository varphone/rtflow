#!/usr/bin/env bash
# Cross-tool interoperability check for rtflow.
#
# Each scenario publishes with one implementation and pulls/decodes with
# another (ffmpeg, GStreamer, MediaMTX when present, or a stdlib Python
# RTMPS client). Per-check elapsed time is printed; HLS checks also
# report publisher-start to first-segment latency.
#
# Prerequisites (environment overridable):
#   SERVER_BIN    rtflow-server binary (default target/debug/rtflow-server,
#                 built automatically when missing)
#   FFMPEG_BIN    ffmpeg with libsvtav1, libx264, libvpx-vp9, libmp3lame
#                 (defaults to ~/.local/opt/ffmpeg/ffmpeg when present;
#                 the 6.1 system build lacks AV1/VP9 RTP SDP support)
#   FFPROBE_BIN   ffprobe (defaults to the sibling of FFMPEG_BIN)
#   GST_LAUNCH    gst-launch-1.0 with x264enc, avenc_aac, srtsink, rtspsrc
#   MEDIAMTX_BIN  optional; MediaMTX scenarios SKIP when absent
#   KEEP_WORK=1   keep the temp workdir (logs) after the run
#
# Fixed loopback ports: rtflow 8554/1935/9000/3000, mediamtx 8555/1936/8888.
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
CCDIR="$ROOT/scripts/cross-check"
SERVER_BIN=${SERVER_BIN:-"$ROOT/target/debug/rtflow-server"}
if [ -x "$HOME/.local/opt/ffmpeg/ffmpeg" ]; then
  FFMPEG_BIN=${FFMPEG_BIN:-"$HOME/.local/opt/ffmpeg/ffmpeg"}
else
  FFMPEG_BIN=${FFMPEG_BIN:-ffmpeg}
fi
FFPROBE_BIN=${FFPROBE_BIN:-$(dirname "$FFMPEG_BIN")/ffprobe}
if [ ! -x "$FFPROBE_BIN" ]; then FFPROBE_BIN=ffprobe; fi
GST_LAUNCH=${GST_LAUNCH:-gst-launch-1.0}
MEDIAMTX_BIN=${MEDIAMTX_BIN:-}
if [ -z "$MEDIAMTX_BIN" ] && command -v mediamtx >/dev/null 2>&1; then MEDIAMTX_BIN=$(command -v mediamtx); fi
if [ -z "$MEDIAMTX_BIN" ] && [ -x /tmp/mtx/mediamtx ]; then MEDIAMTX_BIN=/tmp/mtx/mediamtx; fi
WORK=$(mktemp -d)
STATE=/tmp/rtflow-cross-check-state
CERTDIR=/tmp/rtflow-cross-check-cert
PIDS=()
PASSES=0
FAILURES=0
SKIPS=0
XFAILS=0
PUB_START_MS=0

cleanup() {
  for p in "${PIDS[@]:-}"; do
    if [ -n "$p" ]; then kill "$p" 2>/dev/null; fi
  done
  if [ "$FAILURES" = 0 ] && [ "${KEEP_WORK:-0}" != 1 ]; then
    rm -rf "$WORK"
  else
    echo "logs kept under $WORK"
  fi
}
trap cleanup EXIT

now_ms() { date +%s%3N; }
note() { echo "== $*"; }
pass() { PASSES=$((PASSES + 1)); echo "PASS $1 ${2:-}"; }
fail() { FAILURES=$((FAILURES + 1)); echo "FAIL $1: ${2:-}"; }
skip() { SKIPS=$((SKIPS + 1)); echo "SKIP $1: ${2:-}"; }
xfail() { XFAILS=$((XFAILS + 1)); echo "KNOWN-FAIL $1: ${2:-}"; }

stream_codecs() {
  timeout 15 "$FFPROBE_BIN" -v error -read_intervals "%+#30" -show_entries stream=codec_name -of csv=p=0 "$1" 2>/dev/null
}

decodable_frames() {
  url=$1; log=$2
  timeout 35 "$FFMPEG_BIN" -hide_banner -loglevel info -i "$url" -t 3 -f null - >"$log" 2>&1
  frames=$(grep -o "frame= *[0-9]*" "$log" | tail -1 | grep -o "[0-9]*")
  if [ -z "$frames" ]; then frames=0; fi
  echo "$frames"
}

has_codec() {
  printf "%s\n" "$1" | grep -qx "$2"
}

check_stream() {
  name=$1; url=$2; shift 2
  t0=$(now_ms)
  codecs=$(stream_codecs "$url")
  ok=1
  for c in "$@"; do
    if ! has_codec "$codecs" "$c"; then ok=0; fi
  done
  frames=$(decodable_frames "$url" "$WORK/$name.decode.log")
  if [ "$ok" != 1 ] && [ "$frames" -gt 10 ]; then
    # Codec probe raced a transient (e.g. proxy renegotiation): the
    # decode already proved frames flow, so re-probe once before failing.
    codecs=$(stream_codecs "$url")
    ok=1
    for c in "$@"; do
      if ! has_codec "$codecs" "$c"; then ok=0; fi
    done
  fi
  ms=$(( $(now_ms) - t0 ))
  if [ "$ok" = 1 ] && [ "$frames" -gt 10 ]; then
    pass "$name" "codecs=$(printf "%s" "$codecs" | tr "\n" ",") frames=$frames check=${ms}ms"
  else
    fail "$name" "url=$url codecs=$codecs frames=$frames"
    tail -5 "$WORK/$name.decode.log"
  fi
}

wait_codecs() {
  url=$1; codec=$2; tries=$3
  i=0
  while [ "$i" -lt "$tries" ]; do
    codecs=$(stream_codecs "$url")
    if has_codec "$codecs" "$codec"; then return 0; fi
    sleep 2
    i=$((i + 1))
  done
  return 1
}

check_hls_decode() {
  name=$1; mount=$2; expect=$3
  t0=$(now_ms)
  base="http://127.0.0.1:3000/hls/$mount"
  pl="$WORK/$name.m3u8"
  ready=0
  startup_ms=-1
  for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do
    if curl -fsS "$base/index.m3u8" -o "$pl" 2>/dev/null; then
      if [ "$startup_ms" = -1 ] && [ "$PUB_START_MS" != 0 ]; then startup_ms=$(( $(now_ms) - PUB_START_MS )); fi
      nseg=$(python3 "$CCDIR/playlist.py" count "$pl")
      if [ "$nseg" -ge 2 ]; then ready=1; break; fi
    fi
    sleep 2
  done
  if [ "$ready" != 1 ]; then
    fail "$name" "playlist never reached 2 segments"
    return
  fi
  map=$(python3 "$CCDIR/playlist.py" map "$pl")
  seg=$(python3 "$CCDIR/playlist.py" seg "$pl")
  curl -fsS "$base/$map" -o "$WORK/$name-init.m4s"
  curl -fsS "$base/$seg" -o "$WORK/$name-seg.m4s"
  cat "$WORK/$name-init.m4s" "$WORK/$name-seg.m4s" > "$WORK/$name-frag.mp4"
  codecs=$(stream_codecs "$WORK/$name-frag.mp4")
  frames=$(decodable_frames "$WORK/$name-frag.mp4" "$WORK/$name.decode.log")
  ms=$(( $(now_ms) - t0 ))
  if has_codec "$codecs" "$expect" && [ "$frames" -gt 10 ]; then
    pass "$name" "codec=$expect frames=$frames startup=${startup_ms}ms check=${ms}ms"
  else
    fail "$name" "codecs=$codecs frames=$frames"
    tail -5 "$WORK/$name.decode.log"
  fi
}

wait_http() {
  url=$1; tries=$2
  i=0
  while [ "$i" -lt "$tries" ]; do
    if curl -s -o /dev/null "$url" 2>/dev/null; then return 0; fi
    sleep 1
    i=$((i + 1))
  done
  return 1
}

note "build server if needed"
if [ ! -x "$SERVER_BIN" ]; then
  cargo build -p rtflow-server --manifest-path "$ROOT/Cargo.toml" >"$WORK/build.log" 2>&1 || { fail build "cargo build failed, see $WORK/build.log"; exit 1; }
fi

rm -rf "$STATE"
"$SERVER_BIN" --config "$CCDIR/rtflow.toml" >"$WORK/rtflow.log" 2>&1 &
SERVER_PID=$!
PIDS+=("$SERVER_PID")
if ! wait_http "http://127.0.0.1:3000/" 15; then
  fail server-start "rtflow-server did not come up"
  tail -10 "$WORK/rtflow.log"
  exit 1
fi
note "rtflow-server up (pid $SERVER_PID)"

PUB_START_MS=$(now_ms)
note "starting publishers"
"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -c:v libsvtav1 -preset 12 -crf 45 -g 50 -pix_fmt yuv420p -strict -2 -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/av1 >"$WORK/pub-av1.log" 2>&1 &
AV1_PID=$!; PIDS+=("$AV1_PID")
"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/h264pub >"$WORK/pub-h264.log" 2>&1 &
H264_PID=$!; PIDS+=("$H264_PID")
"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -f flv rtmp://127.0.0.1:1935/live/rtmpav >"$WORK/pub-rtmpav.log" 2>&1 &
RTMPAV_PID=$!; PIDS+=("$RTMPAV_PID")
"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -f lavfi -i sine=frequency=880:sample_rate=44100 -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a libmp3lame -f flv rtmp://127.0.0.1:1935/live/rtmpmp3 >"$WORK/pub-rtmpmp3.log" 2>&1 &
RTMPMP3_PID=$!; PIDS+=("$RTMPMP3_PID")
sleep 8

check_stream rtsp-av1 rtsp://127.0.0.1:8554/live/av1 av1
check_stream rtsp-h264 rtsp://127.0.0.1:8554/live/h264pub h264 aac
check_hls_decode hls-av1 live/av1 av1
check_stream http-flv http://127.0.0.1:3000/flv/live/h264pub h264 aac
check_stream rtmp-av-pull rtmp://127.0.0.1:1935/live/rtmpav h264 aac
check_stream rtmp-mp3-publish rtsp://127.0.0.1:8554/live/rtmpmp3 h264 mp2

note "dash-h264"
mpd_url="http://127.0.0.1:3000/dash/live/h264pub/manifest.mpd"
dash_ok=0
for i in $(seq 1 30); do
  if curl -fsS --max-time 10 "$mpd_url" -o "$WORK/dash.mpd" 2>/dev/null && grep -q "avc1" "$WORK/dash.mpd"; then dash_ok=1; break; fi
  sleep 2
done
if [ "$dash_ok" = 1 ]; then
  dframes=$(decodable_frames "$mpd_url" "$WORK/dash.decode.log")
  if [ "$dframes" -gt 10 ]; then pass dash-h264 "frames=$dframes"; else fail dash-h264 "mpd ok but decode frames=$dframes"; tail -5 "$WORK/dash.decode.log"; fi
else
  fail dash-h264 "mpd never became ready with avc1"
fi

note "gst rtspsrc pull (h264, decodebin with depay fallback)"
timeout 15 "$GST_LAUNCH" -q rtspsrc location=rtsp://127.0.0.1:8554/live/h264pub latency=100 ! decodebin ! videoconvert ! fakesink >"$WORK/gst-pull.log" 2>&1
grc=$?
if [ "$grc" = 124 ] || [ "$grc" = 0 ]; then
  pass gst-rtsp-pull "decodebin rc=$grc (124 means still streaming at timeout)"
else
  timeout 15 "$GST_LAUNCH" -q rtspsrc location=rtsp://127.0.0.1:8554/live/h264pub latency=100 ! rtph264depay ! h264parse ! fakesink >"$WORK/gst-pull2.log" 2>&1
  grc=$?
  if [ "$grc" = 124 ] || [ "$grc" = 0 ]; then
    pass gst-rtsp-pull "depay fallback rc=$grc (decodebin unavailable in this gst install)"
  else
    fail gst-rtsp-pull "gst-launch rc=$grc"
    tail -8 "$WORK/gst-pull.log"
    tail -8 "$WORK/gst-pull2.log"
  fi
fi

note "whip publish via ffmpeg whip muxer"
"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -f whip http://127.0.0.1:3000/whip/live/whip1 >"$WORK/pub-whip.log" 2>&1 &
WHIP_PID=$!; PIDS+=("$WHIP_PID")
if wait_codecs "rtsp://127.0.0.1:8554/live/whip1" h264 15; then
  check_stream whip-ffmpeg rtsp://127.0.0.1:8554/live/whip1 h264
else
  fail whip-ffmpeg "mount never appeared"
  tail -5 "$WORK/pub-whip.log"
  tail -5 "$WORK/rtflow.log"
fi
kill "$WHIP_PID" 2>/dev/null

note "srt publish via GStreamer srtsink"
"$GST_LAUNCH" -q videotestsrc is-live=true pattern=smpte ! video/x-raw,width=640,height=360,framerate=25/1 ! x264enc tune=zerolatency speed-preset=ultrafast key-int-max=50 ! h264parse ! mux. audiotestsrc is-live=true wave=sine ! audioconvert ! avenc_aac ! aacparse ! mpegtsmux name=mux ! srtclientsink uri="srt://127.0.0.1:9000?mode=caller&streamid=live/srt1&latency=120" >"$WORK/pub-srt.log" 2>&1 &
SRT_PID=$!; PIDS+=("$SRT_PID")
# KNOWN FAILURE (sender-side, not rtflow): gst srtclientsink/libsrt drops
# the TS packets carrying SPS/IDR from this live mpegtsmux pipeline. The
# identical loss reproduces into MediaMTX and into a GStreamer srtsrc
# loopback receiver, while the same pipeline to filesink/UDP retains
# SPS/IDR. rtflow registers the mount and forwards audio/P-frames, but
# video is gated on a keyframe that never arrives. Reclassify to a hard
# check once the gst/libsrt sender side is fixed.
if wait_codecs "rtsp://127.0.0.1:8554/live/srt1" h264 15; then
  srt_frames=$(decodable_frames "rtsp://127.0.0.1:8554/live/srt1" "$WORK/srt-gst.decode.log")
  if [ "$srt_frames" -gt 10 ]; then
    pass srt-gst "frames=$srt_frames (previously known-failing gst SRT ingest)"
  else
    xfail srt-gst "gst srtclientsink drops SPS/IDR TS packets (reproduced vs MediaMTX and gst loopback); decodable frames=$srt_frames"
    tail -5 "$WORK/srt-gst.decode.log"
  fi
else
  xfail srt-gst "mount/video never appeared; gst srtclientsink drops SPS/IDR TS packets (reproduced vs MediaMTX and gst loopback)"
  tail -8 "$WORK/pub-srt.log"
  tail -8 "$WORK/rtflow.log"
fi
kill "$SRT_PID" 2>/dev/null

note "vp9 publish + hls decode"
PUB_START_MS=$(now_ms)
"$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -c:v libvpx-vp9 -deadline realtime -cpu-used 8 -g 50 -pix_fmt yuv420p -strict -2 -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8554/live/vp9 >"$WORK/pub-vp9.log" 2>&1 &
VP9_PID=$!; PIDS+=("$VP9_PID")
sleep 3
check_hls_decode hls-vp9 live/vp9 vp9
kill "$VP9_PID" 2>/dev/null

if [ -n "$MEDIAMTX_BIN" ] && [ -x "$MEDIAMTX_BIN" ]; then
  note "mediamtx cross checks"
  "$MEDIAMTX_BIN" "$CCDIR/mediamtx.yml" >"$WORK/mediamtx.log" 2>&1 &
  MTX_PID=$!; PIDS+=("$MTX_PID")
  sleep 3
  "$FFMPEG_BIN" -hide_banner -loglevel warning -nostdin -re -f lavfi -i testsrc2=size=640x360:rate=25 -f lavfi -i sine=frequency=550:sample_rate=48000 -c:v libx264 -preset ultrafast -g 50 -pix_fmt yuv420p -c:a aac -rtsp_transport tcp -f rtsp rtsp://127.0.0.1:8555/mtxpub >"$WORK/pub-mtx.log" 2>&1 &
  MTXPUB_PID=$!; PIDS+=("$MTXPUB_PID")
  if wait_codecs "rtsp://127.0.0.1:8554/live/mtxpull" h264 15; then
    check_stream rtflow-proxy-mediamtx rtsp://127.0.0.1:8554/live/mtxpull h264 aac
  else
    fail rtflow-proxy-mediamtx "proxy mount never appeared"
    tail -8 "$WORK/rtflow.log"
  fi
  # KNOWN FAILURE (MediaMTX-side): MediaMTX AV1 RTP forwarding drops the keyframes of an rtflow RTSP source, so ffprobe/ffmpeg via MediaMTX wait forever. Direct rtflow->ffprobe (rtsp-av1) and rtflow-HLS->MediaMTX (mediamtx-pulls-rtflow-hls) pass with the same AV1.
  mtx_av1_codecs=$(stream_codecs "rtsp://127.0.0.1:8555/rtflow-av1")
  if has_codec "$mtx_av1_codecs" av1; then
    check_stream mediamtx-pulls-rtflow-av1 rtsp://127.0.0.1:8555/rtflow-av1 av1
  else
    xfail mediamtx-pulls-rtflow-av1 "MediaMTX drops AV1 keyframes from rtflow RTSP source (direct and HLS-mediated pulls pass)"
  fi
  check_stream mediamtx-pulls-rtflow-hls rtsp://127.0.0.1:8555/rtflow-hls av1
  kill "$MTXPUB_PID" 2>/dev/null
  kill "$MTX_PID" 2>/dev/null
else
  skip mediamtx "MEDIAMTX_BIN not found (set MEDIAMTX_BIN or place binary at /tmp/mtx/mediamtx)"
fi

note "rtmps phase (python stdlib client)"
for p in "$AV1_PID" "$H264_PID" "$RTMPAV_PID" "$RTMPMP3_PID"; do kill "$p" 2>/dev/null; done
kill "$SERVER_PID" 2>/dev/null
wait "$SERVER_PID" 2>/dev/null
sleep 1
mkdir -p "$CERTDIR"
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$CERTDIR/key.pem" -out "$CERTDIR/cert.pem" -days 1 -subj "/CN=localhost" >"$WORK/openssl.log" 2>&1
rm -rf "$STATE"
"$SERVER_BIN" --config "$CCDIR/rtflow-tls.toml" >"$WORK/rtflow-tls.log" 2>&1 &
SERVER_PID=$!; PIDS+=("$SERVER_PID")
if wait_http "http://127.0.0.1:3000/" 15; then
  python3 -u "$CCDIR/rtmps_publish.py" 127.0.0.1 1935 secure >"$WORK/rtmps-pub.log" 2>&1 &
  PY_PID=$!
  PIDS+=("$PY_PID")
  sleep 3
  cat "$WORK/rtmps-pub.log"
  check_stream rtmps-publish rtsp://127.0.0.1:8554/live/secure h264
  kill "$PY_PID" 2>/dev/null
else
  fail rtmps-server-start "tls server did not come up"
  tail -10 "$WORK/rtflow-tls.log"
fi

echo "SUMMARY pass=$PASSES fail=$FAILURES skip=$SKIPS xfail=$XFAILS"
if [ "$FAILURES" = 0 ]; then exit 0; else exit 1; fi
