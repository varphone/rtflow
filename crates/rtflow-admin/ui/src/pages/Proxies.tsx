import { useCallback, useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { bytes, copyText, exportCsv, maskUrl, num, today } from "../lib/format";
import type { ProxyMount, ProxyStatus } from "../lib/types";
import { useApp } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { openProxyDrawer } from "../forms/ProxyForm";
import { openOnvifDiscovery } from "../components/OnvifDialog";
import { Button, DetailGrid, Empty, SearchBox, Segmented, SortHeader, StateBadge } from "../components/Primitives";

const FILTERS = ["all", "streaming", "idle", "backoff", "describing", "scheduled", "disabled"];
const VALID_SORT = ["path", "state", "attempts"];

type Row = Partial<ProxyMount> & Partial<ProxyStatus> & { path: string };

function scheduleSummary(s: { days: string[]; start: string; end: string } | null | undefined): string {
  if (!s) return "—";
  const names: Record<string, string> = { mon: "周一", tue: "周二", wed: "周三", thu: "周四", fri: "周五", sat: "周六", sun: "周日" };
  const days = s.days || [];
  const workdays = days.length === 5 && days.every((d) => ["mon", "tue", "wed", "thu", "fri"].includes(d));
  const label = days.length === 7 ? "每天" : workdays ? "工作日" : days.map((d) => names[d] || d).join("、");
  return `${label} ${s.start}–${String(s.start) > String(s.end) ? "次日 " : ""}${s.end}`;
}
function outputsSummary(o: ProxyMount["outputs"]): string {
  if (!o) return "输出由路径策略管理";
  const parts = [o.hls && "HLS", o.flv && "FLV", o.dash && "DASH", o.webrtc && "WebRTC", o.record && "录制"].filter(Boolean);
  return parts.length ? parts.join(" · ") : "仅拉流";
}
function protocolSummary(o: ProxyMount["outputs"]): string {
  if (!o) return "由路径策略管理";
  const parts = [o.read && "RTSP", o.hls && "HLS", o.flv && "HTTP-FLV", o.dash && "DASH", o.webrtc && "WebRTC"].filter(Boolean);
  return parts.length ? parts.join(" · ") : "—";
}
function recordingLabel(item: { recording?: ProxyStatus["recording"]; outputs?: ProxyMount["outputs"] }): string {
  return item.recording?.active ? "录制中" : item.outputs?.record ? "等待录制" : "关闭";
}

export default function ProxiesPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const q = params.get("q") || "";
  const filter = FILTERS.includes(params.get("state") || "") ? params.get("state") || "all" : "all";
  const sortField = VALID_SORT.includes(params.get("sort") || "") ? params.get("sort") || "path" : "path";
  const sortDir = params.get("dir") === "-1" ? -1 : 1;
  const [search, setSearch] = useState(q);
  const [all, setAll] = useState<Row[]>([]);
  const [onvif, setOnvif] = useState(false);

  const reload = useCallback(async () => {
    try {
      const [status, config] = await Promise.all([apiV1<{ proxies?: ProxyStatus[] }>("/proxies"), apiV1<{ mounts?: ProxyMount[] }>("/proxies/config")]);
      const statuses = status.proxies || []; const configs = config.mounts || [];
      const rows: Row[] = statuses.map((s) => Object.assign({}, configs.find((c) => c.path === s.path) || {}, s));
      const known = new Set(rows.map((r) => r.path));
      for (const mount of configs) if (!known.has(mount.path)) rows.push({ ...mount, state: mount.enabled ? "idle" : "disabled" });
      setAll(rows);
      apiV1<{ enabled?: boolean }>("/onvif/status").then((r) => setOnvif(r.enabled === true)).catch(() => setOnvif(false));
    } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  }, [toast]);
  useEffect(() => { void reload(); }, [reload]);
  useEffect(() => { setSearch(q); }, [q]);
  useEffect(() => { if (!readonly && params.get("new") === "1") {
    const next = new URLSearchParams(params); next.delete("new"); setParams(next, { replace: true });
    openProxyDrawer(null, () => { bumpData(); void reload(); }); }
  }, []);
  const write = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [k, v] of Object.entries(patch)) { if (v) next.set(k, v); else next.delete(k); }
    setParams(next, { replace: patch.q !== undefined });
  };
  useEffect(() => { if (search === q) return; const t = setTimeout(() => write({ q: search.trim() || null }), 200); return () => clearTimeout(t); }, [search, q]);
  const visible = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return all.filter((row) => (!needle || row.path.toLowerCase().includes(needle) || maskUrl(row.upstream || "").toLowerCase().includes(needle)) && (filter === "all" || row.state === filter))
      .sort((a, b) => {
        const val = (r: Row) => sortField === "state" ? String(r.state || "") : sortField === "attempts" ? Number(r.attempts || 0) : String(r.path || "");
        const x = val(a), y = val(b); return (x < y ? -1 : x > y ? 1 : 0) * sortDir;
      });
  }, [all, q, filter, sortField, sortDir]);
  const onSort = (field: string) => write({ sort: field, dir: sortField === field && sortDir > 0 ? "-1" : null });
  const probe = async (path: string) => {
    try { const result = await apiV1<{ session_name?: string; tracks?: unknown[] }>(`/proxies/probe?path=${encodeURIComponent(path)}`, { method: "POST" });
      overlays.dialog({ title: "上游探测", body: <div className="stack"><div className="note">{result.session_name || ""}</div><pre className="code">{JSON.stringify(result.tracks || [], null, 2)}</pre></div> });
    } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  };
  const remove = async (item: Row) => {
    if (!await overlays.confirm({ title: "删除拉流源", message: `删除 ${item.path}？同时停止拉流并移除受管输出策略，此操作不可撤销。`, confirmLabel: "删除", danger: true, requireText: item.path })) return;
    try { await apiV1(`/proxies?path=${encodeURIComponent(item.path)}`, { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast("拉流源已删除", "ok"); bumpData(); void reload(); }
    catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  };

  return <div className="stack">
    <div className="page-head"><div><h1>RTSP 拉流</h1><p>主动拉取第三方 RTSP 设备，支持直播、录制与点播。</p></div>
      <div className="actions">{onvif && !readonly && <Button onClick={() => openOnvifDiscovery(all.map((r) => r.path), () => { bumpData(); void reload(); })}>发现设备</Button>}
        <Button data-proxy-export onClick={() => {
          exportCsv(`proxies-${today()}.csv`, ["path", "state", "mode", "outputs", "schedule", "recording", "upstreams", "subscribers", "tracks", "attempts", "bytes", "last_error"],
            visible.map((r) => [r.path, r.state || "", r.mode || "", outputsSummary(r.outputs), r.schedule ? scheduleSummary(r.schedule) : "", r.recording?.active ? "recording" : "",
              (r.upstreams || []).map((u) => maskUrl(u.url)).join(" "), r.subscribers || 0, r.tracks || 0, r.attempts || 0, r.bytes || 0, r.last_error || ""]));
          toast(`已导出 ${visible.length} 条拉流源`, "ok"); }}>导出</Button>
        {!readonly && <Button variant="primary" onClick={() => openProxyDrawer(null, () => { bumpData(); void reload(); })}>新增拉流</Button>}
        <Button onClick={() => void reload()}>刷新</Button></div></div>
    <div className="toolbar"><SearchBox attr="data-proxy-search" value={search} onChange={setSearch} label="搜索 RTSP 拉流" placeholder="搜索路径或上游" />
      <Segmented items={FILTERS.map((f) => ({ value: f, label: f === "all" ? "全部" : ({ streaming: "推流中", connecting: "连接中", describing: "探测中", backoff: "重试中", idle: "空闲", scheduled: "等待窗口", disabled: "已停用" } as Record<string, string>)[f] || f }))}
        value={filter} onChange={(v) => write({ state: v === "all" ? null : v })} />
      <span className="meta">{visible.length} 条 · {visible.filter((r) => r.state === "streaming").length} 推流中 · {visible.filter((r) => r.recording?.active).length} 录制中</span>
      <Button variant="ghost" data-proxy-reset hidden={!(q.trim() || filter !== "all")} onClick={() => { setSearch(""); write({ q: null, state: null, sort: null, dir: null }); }}>重置</Button></div>
    <section className="panel">{visible.length ? <div className="table-wrap" tabIndex={0} role="region" aria-label="数据表，可横向滚动"><table className="data proxies-table">
      <caption className="sr-only">共 {visible.length} 条拉流源</caption><thead><tr>
      <th><SortHeader field="path" label="路径" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th>
      <th><SortHeader field="state" label="状态" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th>
      <th>上游</th><th>订阅</th><th>轨道</th>
      <th><SortHeader field="attempts" label="重试" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th><th>错误</th><th><span className="sr-only">操作</span></th></tr></thead><tbody>
      {visible.map((item) => <tr key={item.path}><td><button className="link-cell mono" title={item.path} onClick={() => openDetail(item, overlays, readonly, all.map((r) => r.path), () => void reload())}>{item.path}</button>
        <div className="cell-sub" title={outputsSummary(item.outputs)}>{outputsSummary(item.outputs)}{item.recording?.active ? <span className="badge ok" style={{ marginLeft: 4 }}>录制中</span> : ""}{item.schedule ? <span className="badge" style={{ marginLeft: 4 }} title={scheduleSummary(item.schedule)}>定时</span> : ""}</div></td>
        <td><StateBadge state={item.state} /></td><td className="mono" title={maskUrl(item.upstream || "—")}>{maskUrl(item.upstream || "—")}</td>
        <td className="mono">{num(item.subscribers)}</td><td className="mono">{num(item.tracks)}</td><td className="mono">{num(item.attempts)}</td>
        <td className="cell-sub" title={item.last_error || "—"}>{item.last_error || "—"}</td>
        <td><div className="row-actions">{!readonly && <><Button onClick={() => openProxyDrawer(item, () => { bumpData(); void reload(); })}>编辑</Button>
          <Button variant="ghost" disabled={item.state === "scheduled"} onClick={async () => { try { const r = await apiV1<{ pending?: boolean }>(`/proxies/restart?path=${encodeURIComponent(item.path)}`, { method: "POST" }); toast(r.pending ? "重启已排队，等待当前订阅结束" : "重启已提交", "ok"); void reload(); } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); } }}>重启</Button>
          <Button variant="ghost" onClick={() => void probe(item.path)}>探测</Button>
          <Button variant="danger" strong onClick={() => void remove(item)}>删除</Button></>}</div></td></tr>)}
    </tbody></table></div> : <Empty title={readonly ? "当前为只读模式" : "暂无拉流源"} hint="新增一个 RTSP 上游开始主动拉流" action={!readonly ? <Button onClick={() => openProxyDrawer(null, () => { bumpData(); void reload(); })}>新增拉流</Button> : undefined} />}</section>
  </div>;
}

function openDetail(item: Row, overlays: ReturnType<typeof useOverlays>, readonly: boolean, taken: string[], reload: () => void) {
  overlays.drawer({ title: item.path, description: "RTSP 拉流运行状态、输出与上游配置。", showSubmit: false,
    body: <ProxyDetailBody item={item} overlays={overlays} readonly={readonly} taken={taken} reload={reload} /> });
}

function ProxyDetailBody({ item, overlays, readonly, taken, reload }: {
  item: Row; overlays: ReturnType<typeof useOverlays>; readonly: boolean; taken: string[]; reload: () => void;
}) {
  const [live, setLive] = useState(item);
  useEffect(() => {
    const timer = setInterval(async () => {
      if (document.hidden) return;
      try { const payload = await apiV1<{ proxies?: ProxyStatus[] }>("/proxies");
        const current = (payload.proxies || []).find((p) => p.path === item.path); if (current) setLive((prev) => ({ ...prev, ...current }));
      } catch { /* keep last */ }
    }, 2000);
    return () => clearInterval(timer);
  }, [item.path]);
  const upstreams = item.upstreams || [];
  return <div className="stack"><DetailGrid items={[{ label: "状态", value: <StateBadge state={live.state} /> }, { label: "模式", value: live.mode || "—" },
    { label: "订阅连接", value: num(live.subscribers), mono: true }, { label: "轨道", value: num(live.tracks), mono: true },
    { label: "重试次数", value: num(live.attempts), mono: true }, { label: "接收流量", value: bytes(live.bytes || 0), mono: true }]} />
    <section className="drawer-section"><h3>输出与录制</h3><DetailGrid items={[{ label: "直播协议", value: protocolSummary(item.outputs) },
      { label: "录制", value: recordingLabel(live) }, { label: "录制分段", value: num(live.recording?.segments || 0) },
      { label: "录制大小", value: bytes(live.recording?.bytes || 0) }, { label: "最大观看", value: item.outputs?.max_readers ? num(item.outputs.max_readers) : "不限" },
      { label: "策略归属", value: item.managed ? "由拉流源管理" : "由路径页管理" }]} />
      {live.recording?.directory && <div className="note mono" style={{ marginTop: 8, overflowWrap: "anywhere" }}>{live.recording.directory}</div>}</section>
    <section className="drawer-section"><h3>定时</h3>{item.schedule ? <DetailGrid items={[{ label: "窗口", value: scheduleSummary(item.schedule) }, { label: "执行", value: "按服务器本地时间" }]} />
      : <div className="note">未启用定时拉流，保持配置中的按需/常连模式。</div>}</section>
    <section className="drawer-section"><h3>上游列表</h3>{upstreams.length ? <div className="stack">{upstreams.map((u, i) => (
      <div className="endpoint" key={i}><span className="endpoint-label">#{i + 1}</span><code title={maskUrl(u.url)}>{maskUrl(u.url || "—")}</code><span className="cell-sub">{u.transport || "auto"}</span></div>))}</div>
      : <div className="note">未配置上游。</div>}
      {upstreams.length > 0 && <div className="actions" style={{ marginTop: 8 }}><Button variant="ghost" onClick={() => void copyText(upstreams.map((u) => maskUrl(u.url || "")).filter(Boolean).join("\n"))}>复制上游列表</Button></div>}</section>
    {live.last_error && <div className="error-banner" role="alert">{live.last_error}</div>}
    <div className="actions"><Button disabled={readonly} onClick={() => { overlays.closeTop(); openProxyDrawer(item, reload); }}>编辑</Button>
      <Button variant="ghost" disabled={readonly} onClick={() => { overlays.closeTop(); openProxyDrawer(item, reload, { clone: true, taken }); }}>复制拉流</Button>
      <Button variant="ghost" disabled={live.state === "scheduled" || readonly} onClick={async () => { try { await apiV1(`/proxies/restart?path=${encodeURIComponent(item.path)}`, { method: "POST" }); overlays.closeTop(); reload(); } catch (err) { showErr(overlays, err); } }}>重启</Button>
      <Button variant="ghost" disabled={readonly} onClick={() => void probeProxy(item.path, overlays)}>探测上游</Button>
      <Button variant="ghost" onClick={() => { overlays.closeTop(); location.hash = `#/live?q=${encodeURIComponent(item.path)}`; }}>查看直播</Button>
      <Button variant="ghost" onClick={() => { overlays.closeTop(); location.hash = `#/vod?q=${encodeURIComponent(item.path.replace(/^\//, ""))}`; }}>查看点播</Button>
      <Button variant="danger" strong disabled={readonly} onClick={() => { overlays.closeTop(); void removeProxy(item, overlays, reload); }}>删除</Button></div>
  </div>;
}

async function probeProxy(path: string, overlays: ReturnType<typeof useOverlays>) {
  try { const r = await apiV1<{ session_name?: string; tracks?: unknown[] }>(`/proxies/probe?path=${encodeURIComponent(path)}`, { method: "POST" });
    overlays.dialog({ title: "上游探测", body: <div className="stack"><div className="note">{r.session_name || ""}</div><pre className="code">{JSON.stringify(r.tracks || [], null, 2)}</pre></div> }); }
  catch (err) { showErr(overlays, err); }
}
async function removeProxy(item: Row, overlays: ReturnType<typeof useOverlays>, reload: () => void) {
  if (!await overlays.confirm({ title: "删除拉流源", message: `删除 ${item.path}？同时停止拉流并移除受管输出策略，此操作不可撤销。`, confirmLabel: "删除", danger: true, requireText: item.path })) return;
  try { await apiV1(`/proxies?path=${encodeURIComponent(item.path)}`, { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); reload(); }
  catch (err) { showErr(overlays, err); }
}
function showErr(overlays: ReturnType<typeof useOverlays>, err: unknown) {
  overlays.dialog({ title: "操作失败", body: <p className="note">{err instanceof Error ? err.message : String(err)}</p> });
}
