import { useState } from "react";
import { apiV1 } from "../lib/api";
import { getOverlays, useOverlays } from "../components/Overlays";
import { Button, ErrorBanner } from "../components/Primitives";
import { openProxyDrawer } from "../forms/ProxyForm";
import type { ProxyMount } from "../lib/types";

interface Device { xaddr?: string; endpoint?: string; name?: string; types?: string; }
interface Profile { name?: string; token?: string; uri?: string; error?: string; }
interface InspectResult { device?: { manufacturer?: string; model?: string; firmware_version?: string }; media_xaddr?: string; profiles?: Profile[]; }

export function openOnvifDiscovery(existingPaths: string[], onSaved: () => void) {
  const { dialog } = useOverlays();
  dialog({ title: "ONVIF 设备发现", body: <OnvifBody taken={existingPaths} onSaved={onSaved} /> });
}

function OnvifBody({ taken, onSaved }: { taken: string[]; onSaved: () => void }) {
  const [devices, setDevices] = useState<Device[] | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const takenPaths = new Set(taken);
  const uniquePath = (host: string, token?: string) => {
    const safe = String(token || "profile").replace(/[^A-Za-z0-9_.-]+/g, "-").replace(/^-+|-+$/g, "") || "profile";
    const base = `/onvif/${String(host || "device").replace(/[^A-Za-z0-9_.-]+/g, "-")}/${safe}`;
    let path = base, index = 2;
    while (takenPaths.has(path)) path = `${base}-${index++}`;
    takenPaths.add(path);
    return path;
  };
  const scan = async () => {
    setBusy(true); setError(""); setDevices(null);
    try { const payload = await apiV1<{ devices?: Device[] }>("/onvif/discover", { method: "POST", body: { timeout_ms: 3000 } }); setDevices(payload.devices || []); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  };
  return <div className="stack">
    <p className="note">扫描局域网中的 ONVIF 设备（WS-Discovery，约 3 秒）。选择设备后输入账号密码获取 RTSP 地址。</p>
    {error && <ErrorBanner>{error}</ErrorBanner>}
    {busy && <div className="skeleton" style={{ height: 60 }} />}
    {devices && !devices.length && <div className="empty"><h3>没有发现设备</h3><div className="faint">确认设备与服务器在同一网段，且已启用 ONVIF。</div></div>}
    {devices && devices.length > 0 && <div className="stack">{devices.map((device, index) => (
      <DeviceCard key={index} device={device} takenPaths={takenPaths} uniquePath={uniquePath} onUse={(draft) => { getOverlays().closeTop(); openProxyDrawer(null, onSaved, { draft }); }} />))}</div>}
    <div className="modal-foot" style={{ padding: 0, border: 0 }}><Button variant="ghost" disabled={busy} onClick={() => void scan()}>重新扫描</Button><Button onClick={() => getOverlays().closeTop()}>关闭</Button></div>
  </div>;
}

function DeviceCard({ device, uniquePath, onUse }: { device: Device; takenPaths: Set<string>; uniquePath: (host: string, token?: string) => string; onUse: (draft: ProxyMount) => void }) {
  const [user, setUser] = useState("");
  const [pass, setPass] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [detail, setDetail] = useState<InspectResult | null>(null);
  const inspect = async () => {
    setBusy(true); setError("");
    try { setDetail(await apiV1<InspectResult>("/onvif/inspect", { method: "POST", body: { xaddr: device.xaddr, username: user.trim() || null, password: pass || null } })); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setBusy(false); }
  };
  return <div className="detail-item"><span>{device.name || "ONVIF 设备"}</span>
    <strong className="mono">{device.xaddr || device.endpoint || "—"}</strong><small>{device.types || ""}</small>
    <div className="field-row" style={{ marginTop: 8 }}><input className="input" value={user} onChange={(e) => setUser(e.target.value)} placeholder="用户名" autoComplete="username" />
      <input className="input" type="password" value={pass} onChange={(e) => setPass(e.target.value)} placeholder="密码" autoComplete="current-password" /></div>
    <div className="actions" style={{ marginTop: 8 }}><Button disabled={busy} onClick={() => void inspect()}>获取流地址</Button></div>
    {error && <ErrorBanner>{error}</ErrorBanner>}
    {detail && <div className="stack" style={{ marginTop: 8 }}>
      <div className="note">{[detail.device?.manufacturer, detail.device?.model, detail.device?.firmware_version].filter(Boolean).join(" · ") || "已连接设备"}</div>
      {(detail.profiles || []).map((profile, i) => <div className="detail-item" key={i}><span>{profile.name || profile.token}</span>
        <strong className="mono">{profile.uri || profile.error || "无可用地址"}</strong>
        {profile.uri && <div className="actions" style={{ marginTop: 6 }}><Button onClick={() => {
          let host = "onvif"; try { host = new URL(device.xaddr || "").hostname; } catch { /* default */ }
          onUse({ path: uniquePath(host, profile.token), mode: "on-demand", upstreams: [{ url: profile.uri || "", transport: "tcp", username: user.trim() || null, password: pass || null }],
            outputs: { read: true, hls: true, flv: true, dash: false, webrtc: false, record: false, max_readers: 0 } });
        }}>使用此流</Button></div>}</div>)}</div>}
  </div>;
}
