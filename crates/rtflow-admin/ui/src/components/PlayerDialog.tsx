import { useEffect, useRef, useState } from "react";
import { BASE } from "../lib/api";
import { getOverlays } from "./Overlays";
import { Button } from "./Primitives";

interface PlayerOptions { dash?: boolean; webrtc?: boolean; ll?: boolean; vod?: boolean; iceServers?: unknown[]; }

function loadScript(src: string, globalKey: "Hls" | "dashjs", label: string): Promise<unknown> {
  if (window[globalKey]) return Promise.resolve(window[globalKey]);
  return new Promise((resolve, reject) => {
    const script = document.createElement("script");
    const timer = setTimeout(() => reject(new Error(`加载 ${label} 播放器超时，请重试`)), 15000);
    script.src = src;
    script.onload = () => { clearTimeout(timer); resolve(window[globalKey]); };
    script.onerror = () => { clearTimeout(timer); reject(new Error(`无法加载 ${label} 播放器`)); };
    document.head.appendChild(script);
  });
}

export function playUrl(url: string, title: string, options: PlayerOptions = {}) {
  const { dialog, closeTop } = getOverlays();
  const isDash = options.dash === true || /\.mpd(?:$|\?)/i.test(url);
  const isWebRtc = options.webrtc === true || /\/whep\//i.test(url);
  dialog({ title, body: <PlayerBody url={url} options={options} isDash={isDash} isWebRtc={isWebRtc} />,
    footer: <Button size="medium" onClick={closeTop}>关闭</Button> });
}

function PlayerBody({ url, options, isDash, isWebRtc }: { url: string; options: PlayerOptions; isDash: boolean; isWebRtc: boolean }) {
  const [status, setStatus] = useState("正在加载…");
  const [failed, setFailed] = useState(false);
  const [title, setTitle] = useState("");
  const [generation, setGeneration] = useState(0);
  const videoRef = useRef<HTMLVideoElement>(null);
  const cleanupRef = useRef<() => void>(() => {});

  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;
    let closed = false;
    let hls: { destroy?: () => void } | null = null;
    let dash: { reset?: () => void } | null = null;
    let pc: RTCPeerConnection | null = null;
    let whepSession: string | null = null;
    const teardown = () => {
      hls?.destroy?.(); dash?.reset?.(); pc?.close?.();
      if (whepSession) fetch(whepSession, { method: "DELETE" }).catch(() => {});
      video.pause(); video.removeAttribute("src"); video.srcObject = null;
      try { video.load(); } catch { /* ignore */ }
    };
    cleanupRef.current = () => { closed = true; teardown(); };
    setStatus("正在加载…"); setFailed(false);

    const fail = (text: string) => { if (!closed) { setStatus(text); setFailed(true); } };
    if (isWebRtc) {
      const peer = new RTCPeerConnection({ iceServers: (options.iceServers || []) as RTCIceServer[] });
      pc = peer;
      const stream = new MediaStream();
      peer.addTransceiver("video", { direction: "recvonly" });
      peer.addTransceiver("audio", { direction: "recvonly" });
      peer.ontrack = (event) => { stream.addTrack(event.track); video.srcObject = stream; };
      const seen = new Set<number>();
      const attachSubtitles = (dc: RTCDataChannel) => {
        if (dc.label !== "subtitles") return;
        let track: TextTrack | null = null;
        dc.onmessage = (msg) => {
          try {
            const cue = JSON.parse(String(msg.data)) as { text?: string; start_ms: number; end_ms: number };
            if (!cue.text || seen.has(cue.start_ms)) return;
            if (seen.size > 1000) seen.clear();
            seen.add(cue.start_ms);
            if (!track) { track = video.addTextTrack("subtitles", "Subtitles", "und"); track.mode = "showing"; }
            const start = cue.start_ms / 1000;
            track.addCue(new VTTCue(start, Math.max(cue.end_ms / 1000, start + 0.001), cue.text));
            while (track.cues && track.cues.length > 60) track.removeCue(track.cues[0]);
          } catch { /* ignore */ }
        };
      };
      peer.ondatachannel = (event) => attachSubtitles(event.channel);
      try { attachSubtitles(peer.createDataChannel("subtitles")); } catch { /* ignore */ }
      peer.onconnectionstatechange = () => {
        if ((peer.connectionState === "failed" || peer.connectionState === "closed") && !closed) {
          setStatus("WebRTC 连接已断开"); setFailed(true);
        }
      };
      (async () => {
        const offer = await peer.createOffer();
        await peer.setLocalDescription(offer);
        await new Promise((resolve) => {
          if (peer.iceGatheringState === "complete") return resolve(null);
          const timer = setTimeout(resolve, 2000);
          peer.addEventListener("icegatheringstatechange", () => { if (peer.iceGatheringState === "complete") { clearTimeout(timer); resolve(null); } });
        });
        if (closed) return;
        const response = await fetch(url, { method: "POST", headers: { "Content-Type": "application/sdp" },
          body: peer.localDescription?.sdp || "",
          signal: typeof AbortSignal.timeout === "function" ? AbortSignal.timeout(15000) : undefined });
        const location = response.headers.get("Location");
        if (closed) { if (location) fetch(location, { method: "DELETE" }).catch(() => {}); return; }
        if (!response.ok) throw new Error("WHEP " + response.status);
        whepSession = location;
        await peer.setRemoteDescription({ type: "answer", sdp: await response.text() });
        if (closed) return;
        setTitle("WebRTC");
        if ("playoutDelayHint" in video) (video as unknown as { playoutDelayHint: number }).playoutDelayHint = 0;
        if ("jitterBufferTarget" in video) (video as unknown as { jitterBufferTarget: number }).jitterBufferTarget = 0;
        video.play().catch(() => {});
      })().catch((error: unknown) => fail("播放失败：" + (error instanceof Error ? error.message : String(error))));
      return () => { closed = true; teardown(); };
    }

    if (isDash) {
      loadScript(`${BASE}/assets/dash.all.min.js`, "dashjs", "DASH").then((mod) => {
        if (closed) return;
        const dashjs = mod as { MediaPlayer: (() => { create: () => {
          updateSettings: (s: unknown) => void; on: (e: string, cb: (ev: { error?: { message?: string } }) => void) => void;
          initialize: (v: HTMLVideoElement, u: string, auto: boolean) => void; reset: () => void; }; }) & { events: { ERROR: string } } };
        const player = dashjs.MediaPlayer().create();
        dash = player;
        player.updateSettings({ streaming: {
          delay: { liveDelay: options.vod ? 0 : options.ll ? 2 : 4 },
          buffer: { fastSwitchEnabled: true, bufferTimeAtTopQuality: 8 },
          liveCatchup: { enabled: options.vod !== true },
          lowLatencyEnabled: options.ll === true,
        } });
        player.on(dashjs.MediaPlayer.events.ERROR, (event) => fail("播放失败：" + (event?.error?.message || "未知错误")));
        player.initialize(video, url, true);
        setTitle("dash.js");
        video.play().catch(() => {});
      }).catch((error: unknown) => fail(error instanceof Error ? error.message : String(error)));
      return () => { closed = true; teardown(); };
    }

    loadScript(`${BASE}/assets/hls.min.js`, "Hls", "HLS").then((mod) => {
      if (closed) return;
      const Hls = mod as { isSupported: () => boolean; Events: { ERROR: string }; new (cfg: unknown): {
        on: (e: string, cb: (_e: unknown, data: { fatal?: boolean; details?: string; reason?: string }) => void) => void;
        loadSource: (u: string) => void; attachMedia: (v: HTMLVideoElement) => void; destroy: () => void; }; };
      if (Hls && Hls.isSupported()) {
        const instance = new Hls({ liveDurationInfinity: !options.vod, lowLatencyMode: !options.vod,
          liveSyncDurationCount: 3, backBufferLength: 10, startPosition: options.vod ? 0 : -1 });
        hls = instance;
        instance.on(Hls.Events.ERROR, (_e, data) => {
          if (data.fatal) fail("播放失败：" + (data.details || "未知错误") + (data.reason ? ` (${data.reason})` : ""));
        });
        instance.loadSource(url); instance.attachMedia(video);
        setTitle("hls.js");
      } else { video.src = url; setTitle("浏览器原生 HLS"); }
      video.play().catch(() => {});
    }).catch((error: unknown) => fail(error instanceof Error ? error.message : String(error)));
    return () => { closed = true; teardown(); };
  }, [url, generation, isDash, isWebRtc, options.dash, options.webrtc, options.ll, options.vod, options.iceServers]);

  return <div className="stack">
    <video ref={videoRef} controls autoPlay muted playsInline onPlaying={() => { if (!failed) { setStatus("正在播放"); setFailed(false); } }} />
    <div className="player-status-row"><span className="note" title={title}>{status}</span>
      <Button variant="ghost" size="small" hidden={!failed} onClick={() => { cleanupRef.current(); setGeneration((g) => g + 1); }}>重试</Button></div>
  </div>;
}
