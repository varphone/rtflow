import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { bytes, copyText, dateTime, num, uptime } from "../lib/format";
import type { AuditEvent, Overview, ProxyStatus, RecordingStatus, StreamView, SystemView } from "../lib/types";
import { useApp, useAutoRefresh } from "../store/AppContext";
import { Button, Empty, Panel, Segmented, btnClasses } from "../components/Primitives";

interface OverviewData {
  overview: Partial<Overview>; streams: StreamView[]; proxies: ProxyStatus[];
  pulls: { name?: string; id: string; enabled: boolean; connected: boolean; last_error?: string | null }[];
  pushes: { name?: string; id: string; enabled: boolean; connected: boolean; last_error?: string | null }[];
  recordings: RecordingStatus[]; system: Partial<SystemView>; audit: AuditEvent[]; degraded: boolean;
}

const ACTION_NAMES: Record<string, string> = {
  "path.create": "创建路径", "path.update": "更新路径", "path.delete": "删除路径", "path.kick": "断开路径",
  "key.issue": "签发密钥", "key.revoke": "吊销密钥", "proxy.upsert": "保存代理", "proxy.delete": "删除代理",
  "proxy.restart": "重启代理", "srt.upsert": "保存 SRT", "srt.delete": "删除 SRT", "vod.refresh": "刷新点播缓存",
  "record.start": "开始录制", "record.stop": "停止录制",
};

const EMPTY_DATA: OverviewData = { overview: {}, streams: [], proxies: [], pulls: [], pushes: [], recordings: [], system: {}, audit: [], degraded: false };

async function loadOverview(prev: OverviewData): Promise<OverviewData> {
  const settled = await Promise.allSettled([
    apiV1<Overview>("/overview"), apiV1<{ items?: StreamView[] } | StreamView[]>("/streams"),
    apiV1<{ proxies?: ProxyStatus[] }>("/proxies"), apiV1<{ items?: OverviewData["pulls"] }>("/srt/pulls"),
    apiV1<{ items?: OverviewData["pushes"] }>("/srt/pushes"), apiV1<RecordingStatus[]>("/recordings"),
    apiV1<SystemView>("/system"), apiV1<{ events?: AuditEvent[] }>("/audit?limit=100"),
  ]);
  const value = <T,>(i: number, fallback: T): T => settled[i].status === "fulfilled" ? settled[i].value as T : fallback;
  const streamsPayload = value<{ items?: StreamView[] } | StreamView[]>(1, prev.streams ? { items: prev.streams } : {});
  const proxiesPayload = value<{ proxies?: ProxyStatus[] }>(2, prev.proxies ? { proxies: prev.proxies } : {});
  return {
    overview: value(0, prev.overview),
    streams: Array.isArray(streamsPayload) ? streamsPayload : (streamsPayload.items || []),
    proxies: proxiesPayload.proxies || [],
    pulls: value(3, { items: [] }).items || [],
    pushes: value(4, { items: [] }).items || [],
    recordings: value(5, prev.recordings),
    system: value(6, prev.system),
    audit: value(7, { events: [] }).events || [],
    degraded: settled.some((s) => s.status === "rejected"),
  };
}

interface Attention { kind: string; name: string; detail: string; level: string; href: string; }

function derive(data: OverviewData) {
  const attention: Attention[] = [];
  for (const proxy of data.proxies) if (proxy.state === "backoff") attention.push({ kind: "代理", name: proxy.path, detail: proxy.last_error || "上游不可达", level: "bad", href: `#/config/proxies?q=${encodeURIComponent(proxy.path)}` });
  for (const ep of [...data.pulls, ...data.pushes]) if (ep.enabled && !ep.connected) attention.push({ kind: "SRT", name: ep.name || ep.id, detail: ep.last_error || "未连接", level: "warn", href: `#/config/srt?q=${encodeURIComponent(ep.name || ep.id)}` });
  for (const rec of data.recordings) if (rec.last_error) attention.push({ kind: "录制", name: rec.path, detail: rec.last_error, level: "warn", href: `#/config/recordings?q=${encodeURIComponent(rec.path)}` });
  const activeAll = data.streams.filter((s) => s.publisher);
  const changesAll = data.audit.filter((e) => !String(e.action).startsWith("auth."));
  return { attention, active: activeAll.slice(0, 6), activeTotal: activeAll.length, changes: changesAll.slice(0, 4), changesTotal: changesAll.length };
}

export default function OverviewPage() {
  const { readonly, toast } = useApp();
  const [data, setData] = useState<OverviewData>(EMPTY_DATA);
  const [loaded, setLoaded] = useState(false);
  const [updated, setUpdated] = useState("");
  const [automatic, setAutomatic] = useState(() => localStorage.getItem("rtflow-auto-overview") !== "off");
  const [metric, setMetric] = useState<"frames" | "subscribers">("frames");
  const [windowSeconds, setWindowSeconds] = useState(120);
  const [samples, setSamples] = useState<{ frames: number; subscribers: number }[]>([]);
  const previous = useRef({ frames: 0, at: Date.now() });
  const lastAttention = useRef(0);
  const [pulse, setPulse] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const next = await loadOverview(data);
      setData(next); setLoaded(true);
      setUpdated(`更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}${next.degraded ? " · 部分数据刷新失败" : ""}`);
      const now = Date.now();
      const frames = Number(next.overview.accepted_frames || 0);
      const seconds = Math.max(1, (now - previous.current.at) / 1000);
      previous.current = { frames, at: now };
      setSamples((prev) => [...prev, { frames: Math.max(0, (frames - previous.current.frames) / seconds), subscribers: Number(next.overview.subscribers || 0) }].slice(-120));
      const attention = derive(next).attention.length;
      if (attention > lastAttention.current) { setPulse(true); setTimeout(() => setPulse(false), 600); }
      lastAttention.current = attention;
    } catch { setUpdated("更新失败，显示上次数据"); }
  }, [data]);

  useEffect(() => { void refresh(); /* initial load */ }, []);
  useAutoRefresh(() => refresh(), 8000, () => automatic);
  useEffect(() => { localStorage.setItem("rtflow-auto-overview", automatic ? "on" : "off"); }, [automatic]);
  useEffect(() => { const frames = Number(data.overview.accepted_frames || 0); previous.current = { frames, at: Date.now() }; }, []);

  const d = derive(data);
  const values = samples.slice(-Math.max(2, Math.ceil(windowSeconds / 8))).map((s) => s[metric]);
  const max = Math.max(...values, 0);
  const peak = Math.max(max * 1.25, metric === "subscribers" ? 2 : 1);
  const points = values.map((value, index) => `${((index / Math.max(1, values.length - 1)) * 1000).toFixed(1)},${(82 - (value / peak) * 68).toFixed(1)}`);
  const suffix = metric === "frames" ? " fps" : "";
  const rtmp = `${data.system.rtmp_base || `rtmp://${location.hostname}:1935`}/live/your-stream`;

  return <div className="stack">
    <div className="page-head"><div><h1>概览</h1><p>运行状态、异常与活跃流。 · <span data-ov-updated>{updated || (loaded ? "更新于 --" : "读取中…")}</span></p></div>
      <div className="actions"><Button variant="ghost" className={automatic ? "active" : ""} aria-pressed={automatic} onClick={() => setAutomatic(!automatic)}>自动刷新：{automatic ? "开" : "关"}</Button><Button onClick={() => void refresh()}>刷新</Button></div></div>
    <div className="stat-grid">
      <div className="stat primary"><div className="label">在线流</div><div className="value">{num(data.overview.mounts)}</div><div className="hint"><span>{num(data.overview.publishers)}</span> 个发布中</div></div>
      <div className={`stat attention${d.attention.length ? "" : ""}${pulse ? " pulse" : ""}`}><div className="label">需要关注</div><div className={`value${d.attention.length ? " warn" : ""}`}>{num(d.attention.length)}</div><div className="hint">代理 / SRT / 录制异常</div></div>
      <div className="stat"><div className="label">观看连接</div><div className="value">{num(data.overview.subscribers)}</div><div className="hint">RTP {bytes(data.overview.rtp_octets)}</div></div>
      <div className="stat"><div className="label">代理推流中</div><div className="value">{num(data.proxies.filter((p) => p.state === "streaming").length)}</div><div className="hint">共 {num(data.proxies.length)} 个代理</div></div>
    </div>
    <div className="quick-actions">
      <Link className="quick-action" to={`/config/paths${readonly ? "" : "?new=1"}`}><span className="kicker">配置</span><strong>{readonly ? "查看路径" : "新建路径"}</strong><small>注册路径与发布策略</small></Link>
      <Link className="quick-action" to={`/config/keys${readonly ? "" : "?new=1"}`}><span className="kicker">安全</span><strong>{readonly ? "查看密钥" : "签发密钥"}</strong><small>一次性 secret 与权限范围</small></Link>
      <Link className="quick-action" to={`/config/proxies${readonly ? "" : "?new=1"}`}><span className="kicker">回源</span><strong>{readonly ? "查看拉流" : "新增代理"}</strong><small>拉取 RTSP/RTSPS 上游</small></Link>
      <Link className="quick-action" to="/system"><span className="kicker">诊断</span><strong>服务与存储</strong><small>TOML、DB schema、版本</small></Link>
    </div>
    <Panel className="traffic-panel" actions={<div className="panel-head" style={{ padding: 0, border: 0, marginLeft: "auto" }}>
      <h2>{metric === "frames" ? "接收帧速率" : "订阅连接"}</h2>
      <Segmented items={[{ value: "frames", label: "帧率" }, { value: "subscribers", label: "订阅" }]} value={metric} onChange={setMetric} />
      <Segmented items={[{ value: "120", label: "2m" }, { value: "300", label: "5m" }, { value: "900", label: "15m" }]} value={String(windowSeconds)} onChange={(v) => setWindowSeconds(Number(v))} />
      <span className="meta">{(values[values.length - 1] || 0).toFixed(0)}{suffix} · 峰值 {peak.toFixed(0)}{suffix}</span>
    </div>}>
      <div className="traffic-chart"><svg viewBox="0 0 1000 90" preserveAspectRatio="none" aria-hidden="true">
        <path className="traffic-area" d={points.length > 1 ? `M0,90 L${points.join(" L")} L1000,90 Z` : ""} />
        <path className="traffic-line" d={points.length > 1 ? `M${points.join(" L")}` : ""} /></svg>
        <span className="traffic-empty" hidden={values.some((v) => v > 0)}>{metric === "frames" ? "等待流量…" : "等待订阅…"}</span></div>
      <div className="traffic-axis"><span>{windowSeconds >= 60 ? `${windowSeconds / 60} 分钟前` : `${windowSeconds} 秒前`}</span><span>现在</span></div>
    </Panel>
    <div className="two-col">
      <Panel title="活跃流" sub={`${d.activeTotal} 条`} actions={<Link className={btnClasses({ variant: "ghost", size: "small" })} to="/live">查看全部</Link>}>
        <div className="panel-body">{d.active.length ? <div className="table-wrap"><table className="data"><thead><tr><th>流</th><th>编码</th><th>订阅</th><th>接收 / 丢弃</th></tr></thead><tbody>
          {d.active.map((s) => <tr key={s.path}><td><Link className="link-cell" to={`/live?q=${encodeURIComponent(s.path)}`}>{s.name}</Link><div className="cell-sub mono">{s.path}</div></td>
            <td><span className="badge codec">{s.video?.codec || "—"}</span></td><td className="mono">{num(s.subscribers)}</td>
            <td className="mono"><span style={{ color: "var(--ok)" }}>{num(s.accepted_frames)}</span> / <span style={{ color: "var(--bad)" }}>{num(s.dropped_frames)}</span></td></tr>)}
        </tbody></table></div> : <Empty title="暂无直播流" hint="使用 RTMP / RTSP / SRT 推流后出现在这里；也可以先注册一条路径。"
          action={<>{!readonly && <Link className={btnClasses({ size: "small" })} to="/config/paths?new=1">新建路径</Link>}<Button variant="ghost" onClick={() => void copyText(rtmp).then(() => toast("推流地址已复制", "ok")).catch(() => toast("复制失败", "bad"))}>复制推流地址</Button></>} />}
          {!d.active.length && <pre className="code" style={{ textAlign: "left", maxWidth: 520, margin: "14px auto 0" }}>{rtmp}</pre>}</div>
      </Panel>
      <div className="stack">
        <Panel title="需要关注" sub={`${d.attention.length} 项`}><div className="panel-body">{d.attention.length ? <div className="stack" style={{ gap: 8 }}>
          {d.attention.slice(0, 8).map((item, i) => <div className="attention-item" key={i}><div><div style={{ display: "flex", gap: 7, alignItems: "center" }}><span className={`badge ${item.level}`}>{item.kind}</span><b>{item.name}</b></div>
            <div className="cell-sub">{item.detail}</div></div><Link className={btnClasses({ variant: "ghost", size: "small" })} to={item.href}>查看</Link></div>)}</div> : <div className="note">当前没有需要处理的异常。</div>}</div></Panel>
        <Panel title="运行"><div className="panel-body"><dl className="kv"><dt>运行时长</dt><dd>{uptime(data.overview.uptime_seconds)}</dd>
          <dt>点播资源</dt><dd>{num(data.overview.vods)}</dd><dt>接收帧</dt><dd className="mono">{num(data.overview.accepted_frames)}</dd>
          <dt>RTP 包</dt><dd className="mono">{num(data.overview.rtp_packets)}</dd></dl></div></Panel>
        <Panel title="最近变更" sub={`${d.changesTotal} 项`} actions={<Link className={btnClasses({ variant: "ghost", size: "small" })} to="/audit">审计</Link>}><div className="panel-body">
          {d.changes.length ? <div className="stack" style={{ gap: 6 }}>{d.changes.map((e, i) => <div className="event-row" key={i}><span className="badge">{ACTION_NAMES[e.action] || e.action}</span>
            <div className="event-main"><b>{e.path || e.key_id || e.detail || "—"}</b><span className="cell-sub">{e.user || e.role || "admin"} · {dateTime(e.ts)}</span></div></div>)}</div>
            : <div className="note">暂无管理变更。</div>}</div></Panel>
      </div></div>
  </div>;
}
