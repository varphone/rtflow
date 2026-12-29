import { openDialog, closeDialog } from "./ui.js";

let hlsLoading;
let dashLoading;

function loadHls() {
  if (window.Hls) return Promise.resolve(window.Hls);
  if (hlsLoading) return hlsLoading;
  hlsLoading = new Promise((resolve, reject) => {
    const script = document.createElement("script");
    const timer = setTimeout(() => reject(new Error("加载 HLS 播放器超时，请重试")), 15000);
    script.src = (window.__ADMIN_BASE__ || "/admin") + "/assets/hls.min.js";
    script.onload = () => { clearTimeout(timer); resolve(window.Hls); };
    script.onerror = () => { clearTimeout(timer); reject(new Error("无法加载 HLS 播放器")); };
    document.head.appendChild(script);
  }).catch((error) => { hlsLoading = undefined; throw error; });
  return hlsLoading;
}

function loadDash() {
  if (window.dashjs) return Promise.resolve(window.dashjs);
  if (dashLoading) return dashLoading;
  dashLoading = new Promise((resolve, reject) => {
    const script = document.createElement("script");
    const timer = setTimeout(() => reject(new Error("加载 DASH 播放器超时，请重试")), 15000);
    script.src = (window.__ADMIN_BASE__ || "/admin") + "/assets/dash.all.min.js";
    script.onload = () => { clearTimeout(timer); resolve(window.dashjs); };
    script.onerror = () => { clearTimeout(timer); reject(new Error("无法加载 DASH 播放器")); };
    document.head.appendChild(script);
  }).catch((error) => { dashLoading = undefined; throw error; });
  return dashLoading;
}

export function playUrl(url, title, options = {}) {
  let hls = null;
  let dashPlayer = null;
  let whepPc = null;
  let whepSession = null;
  let video = null;
  let closed = false;
  let generation = 0;
  const isDash = options.dash === true || /\.mpd(?:$|\?)/i.test(url);
  const isWebRtc = options.webrtc === true || /\/whep\//i.test(url);
  openDialog({
    title,
    body: `<video id="admin-video" controls autoplay muted playsinline></video><div class="player-status-row"><span class="note" id="player-status">正在加载…</span><button class="btn small ghost" id="player-retry" hidden>重试</button></div>`,
    footer: `<button class="btn" data-close-dialog>关闭</button>`,
    onClose() {
      closed = true;
      hls?.destroy?.();
      dashPlayer?.reset?.();
      whepPc?.close?.();
      if (whepSession) {
        fetch(whepSession, { method: "DELETE" }).catch(() => {});
        whepSession = null;
      }
      if (window.__rtflowHls === hls) window.__rtflowHls = null;
      if (window.__rtflowDash === dashPlayer) window.__rtflowDash = null;
      if (window.__rtflowWhep === whepPc) window.__rtflowWhep = null;
      if (video) {
        video.pause();
        video.removeAttribute("src");
        video.srcObject = null;
        try { video.load(); } catch (_) {}
      }
    },
  });
  video = document.getElementById("admin-video");
  const status = document.getElementById("player-status");
  const retry = document.getElementById("player-retry");
  video?.addEventListener("playing", () => {
    if (!closed) { status.textContent = "正在播放"; retry.hidden = true; }
  });
  const start = () => {
    if (closed) return;
    const gen = ++generation;
    hls?.destroy?.();
    hls = null;
    dashPlayer?.reset?.();
    dashPlayer = null;
    whepPc?.close?.();
    whepPc = null;
    if (whepSession) {
      fetch(whepSession, { method: "DELETE" }).catch(() => {});
      whepSession = null;
    }
    status.textContent = "正在加载…";
    retry.hidden = true;
    if (isWebRtc) {
      startWebRtc(gen);
      return;
    }
    if (isDash) {
      loadDash().then((dashjs) => {
        if (closed || gen !== generation) return;
        dashPlayer = dashjs.MediaPlayer().create();
        dashPlayer.updateSettings({
          streaming: {
            delay: { liveDelay: options.vod === true ? 0 : options.ll ? 2 : 4 },
            buffer: { fastSwitchEnabled: true, bufferTimeAtTopQuality: 8 },
            liveCatchup: { enabled: options.vod !== true },
            lowLatencyEnabled: options.ll === true,
          },
        });
        dashPlayer.on(dashjs.MediaPlayer.events.ERROR, (event) => {
          if (closed || gen !== generation) return;
          status.textContent = "播放失败：" + (event?.error?.message || event?.error || "未知错误");
          retry.hidden = false;
        });
        dashPlayer.initialize(video, url, true);
        status.title = "dash.js";
        window.__rtflowDash?.reset?.();
        window.__rtflowDash = dashPlayer;
        video.play().catch(() => {});
      }).catch((error) => { if (!closed && gen === generation) { status.textContent = error.message; retry.hidden = false; } });
      return;
    }
    loadHls().then((Hls) => {
      if (closed || gen !== generation) return;
      if (Hls && Hls.isSupported()) {
        const vod = options.vod === true;
        hls = new Hls({
          liveDurationInfinity: !vod,
          lowLatencyMode: !vod,
          liveSyncDurationCount: 3,
          backBufferLength: 10,
          startPosition: vod ? 0 : -1,
        });
        hls.on(Hls.Events.ERROR, (_event, data) => {
          if (closed || gen !== generation) return;
          if (data.fatal) {
            status.textContent = "播放失败：" + (data.details || "未知错误") + (data.reason ? " (" + data.reason + ")" : "");
            retry.hidden = false;
          }
        });
        hls.loadSource(url);
        hls.attachMedia(video);
        status.title = "hls.js";
        window.__rtflowHls?.destroy?.();
        window.__rtflowHls = hls;
      } else {
        video.src = url;
        status.title = "浏览器原生 HLS";
      }
      video.play().catch(() => {});
    }).catch((error) => { if (!closed && gen === generation) { status.textContent = error.message; retry.hidden = false; } });
  };
  const startWebRtc = (gen) => {
    const pc = new RTCPeerConnection({ iceServers: options.iceServers || [] });
    whepPc = pc;
    const stream = new MediaStream();
    pc.addTransceiver("video", { direction: "recvonly" });
    pc.addTransceiver("audio", { direction: "recvonly" });
    pc.ontrack = (event) => {
      stream.addTrack(event.track);
      try { event.receiver.playoutDelayHint = 0; } catch (_) {}
      try { event.receiver.jitterBufferTarget = 0; } catch (_) {}
      video.srcObject = stream;
    };
    // 字幕：自己先建一条 subtitles 通道让 offer 带上 m=application，
    // 服务端有字幕轨时会往同名通道推 cue JSON 并在自己的通道或
    // 这条客户端通道上送达，两边都挂上（按 start_ms 去重）。
    const seenCues = new Set();
    const attachSubtitles = (dc) => {
      if (dc.label !== "subtitles") return;
      let track = null;
      dc.onmessage = (msg) => {
        try {
          const cue = JSON.parse(msg.data);
          if (!cue.text || seenCues.has(cue.start_ms)) return;
          if (seenCues.size > 1000) seenCues.clear();
          seenCues.add(cue.start_ms);
          if (!track) {
            track = video.addTextTrack("subtitles", "Subtitles", "und");
            track.mode = "showing";
          }
          const start = cue.start_ms / 1000;
          const end = Math.max(cue.end_ms / 1000, start + 0.001);
          track.addCue(new VTTCue(start, end, cue.text));
          while (track.cues && track.cues.length > 60) track.removeCue(track.cues[0]);
        } catch (_) {}
      };
    };
    pc.ondatachannel = (event) => attachSubtitles(event.channel);
    try { attachSubtitles(pc.createDataChannel("subtitles")); } catch (_) {}    pc.onconnectionstatechange = () => {
      if (pc.connectionState === "failed" || pc.connectionState === "closed") {
        if (!closed) {
          status.textContent = "WebRTC 连接已断开";
          retry.hidden = false;
        }
      }
    };
    (async () => {
      const offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      await new Promise((resolve) => {
        if (pc.iceGatheringState === "complete") return resolve();
        const timer = setTimeout(resolve, 2000);
        pc.addEventListener("icegatheringstatechange", () => {
          if (pc.iceGatheringState === "complete") {
            clearTimeout(timer);
            resolve();
          }
        });
      });
      if (closed || gen !== generation) { pc.close(); return; }
      const response = await fetch(url, {
        method: "POST",
        headers: { "Content-Type": "application/sdp" },
        body: pc.localDescription.sdp,
        signal: typeof AbortSignal.timeout === "function" ? AbortSignal.timeout(15000) : undefined,
      });
      if (closed || gen !== generation) {
        const location = response.headers.get("Location");
        if (location) fetch(location, { method: "DELETE" }).catch(() => {});
        pc.close();
        return;
      }
      if (!response.ok) throw new Error("WHEP " + response.status);
      whepSession = response.headers.get("Location");
      const answer = await response.text();
      if (closed || gen !== generation) {
        if (whepSession) { fetch(whepSession, { method: "DELETE" }).catch(() => {}); whepSession = null; }
        pc.close();
        return;
      }
      await pc.setRemoteDescription({ type: "answer", sdp: answer });
      status.title = "WebRTC";
      window.__rtflowWhep = pc;
      // Best-effort low-latency hints (Chrome ignores unknown properties).
      if ("playoutDelayHint" in video) video.playoutDelayHint = 0;
      if ("jitterBufferTarget" in video) video.jitterBufferTarget = 0;
      video.play().catch(() => {});
    })().catch((error) => {
      if (!closed && gen === generation) {
        status.textContent = "播放失败：" + error.message;
        retry.hidden = false;
      }
    });
  };
  retry.onclick = start;
  start();
}
