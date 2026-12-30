import { useCallback, useEffect, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { copyText, dateTime, exportCsv, today } from "../lib/format";
import type { AuditEvent, AuditWindow } from "../lib/types";
import { useApp, useAutoRefresh } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { Button, DetailGrid, Empty, Pager, SearchBox, Segmented } from "../components/Primitives";

const PAGE_SIZE = 25;
const AUDIT_LIMIT = 1000;
const LABELS: Record<string, string> = { "path.create": "创建路径", "path.update": "更新路径", "path.delete": "删除路径", "path.kick": "断开路径",
  "key.issue": "签发密钥", "key.revoke": "吊销密钥", "proxy.upsert": "保存代理", "proxy.delete": "删除代理", "proxy.restart": "重启代理",
  "srt.upsert": "保存 SRT", "srt.delete": "删除 SRT", "vod.refresh": "刷新点播缓存", "record.start": "开始录制", "record.stop": "停止录制",
  "auth.login": "登录", "auth.logout": "退出", "auth.failed": "登录失败", "system.reload": "重载配置", "testing.start": "启动测试流", "testing.stop": "停止测试流" };
const CATEGORIES = ["path", "key", "proxy", "srt", "record", "auth"];

function resultBadge(result: string) {
  const cls = /ok|success|allow/i.test(result) ? "ok" : /fail|deny|error/i.test(result) ? "bad" : "";
  return <span className={`badge ${cls}`}>{result || "—"}</span>;
}
function detail(value: unknown): string {
  const text = String(value ?? "");
  return text.length > 90 ? `${text.slice(0, 87)}…` : text;
}
function timeCell(ts: number) {
  const stamp = dateTime(ts);
  const match = stamp.match(/^(\d{4}\/\d{1,2}\/\d{1,2})\s+(.+)$/);
  return match ? <td className="mono time-cell"><div>{match[1]}</div><div className="cell-sub">{match[2]}</div></td>
    : <td className="mono time-cell">{stamp}</td>;
}

export default function AuditPage() {
  const { toast } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const q = params.get("q") || "";
  const kind = ["change", "auth"].includes(params.get("kind") || "") ? params.get("kind") || "all" : "all";
  const category = CATEGORIES.includes(params.get("type") || "") ? params.get("type") || "all" : "all";
  const page = Math.max(1, Number(params.get("page") || 1) || 1);
  const [search, setSearch] = useState(q);
  const [events, setEvents] = useState<AuditEvent[]>([]);
  const [total, setTotal] = useState(0);
  const [enabled, setEnabled] = useState(true);
  const [newCount, setNewCount] = useState(0);
  const [updated, setUpdated] = useState("");
  const [automatic, setAutomatic] = useState(() => localStorage.getItem("rtflow-auto-audit") !== "off");
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);

  const fetchWindow = useCallback(async () => {
    const qs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((page - 1) * PAGE_SIZE) });
    if (q.trim()) qs.set("q", q.trim());
    if (kind !== "all") qs.set("kind", kind);
    if (category !== "all") qs.set("type", category);
    const payload = await apiV1<AuditWindow>(`/audit?${qs}`);
    return { events: payload.events || [], total: payload.total ?? (payload.events || []).length, enabled: payload.enabled !== false };
  }, [page, q, kind, category]);
  const apply = useCallback((res: { events: AuditEvent[]; total: number; enabled: boolean }) => {
    setEvents(res.events); setTotal(res.total); setEnabled(res.enabled); setNewCount(0);
    setUpdated(`更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`);
  }, []);
  const refresh = useCallback(async () => {
    try { const res = await fetchWindow();
      if (page === 1) {
        const prevFirst = events[0]?.ts;
        const added = prevFirst ? res.events.filter((e) => e.ts > prevFirst).length : 0;
        if (added > 0) setNewCount((n) => n + added);
        apply(res);
      } else setNewCount((n) => n + Math.max(0, res.total - total));
    } catch { /* keep current window */ }
  }, [fetchWindow, page, events, total, apply]);
  useEffect(() => { void fetchWindow().then(apply).catch(() => {}); }, [fetchWindow, apply]);
  useEffect(() => { setSearch(q); }, [q]);
  useAutoRefresh(() => refresh(), 5000, () => automatic && !hovered && !focused);
  useEffect(() => { localStorage.setItem("rtflow-auto-audit", automatic ? "on" : "off"); }, [automatic]);
  const write = (patch: Record<string, string | null>, replace = false) => {
    const next = new URLSearchParams(params);
    for (const [k, v] of Object.entries(patch)) { if (v) next.set(k, v); else next.delete(k); }
    setParams(next, { replace });
  };
  useEffect(() => { if (search === q) return; const t = setTimeout(() => write({ q: search.trim() || null, page: null }, true), 250); return () => clearTimeout(t); }, [search, q]);
  const onPrev = () => write({ page: String(page - 1) });
  const onNext = () => write({ page: String(page + 1) });
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  const exportAll = async () => {
    const collected: AuditEvent[] = []; let allTotal = Number.POSITIVE_INFINITY;
    while (collected.length < allTotal) {
      const qs = new URLSearchParams({ limit: String(AUDIT_LIMIT), offset: String(collected.length) });
      if (q.trim()) qs.set("q", q.trim()); if (kind !== "all") qs.set("kind", kind); if (category !== "all") qs.set("type", category);
      try { const payload = await apiV1<AuditWindow>(`/audit?${qs}`);
        const batch = payload.events || []; allTotal = payload.total ?? batch.length; collected.push(...batch);
        if (!batch.length) break; } catch (err) { toast("导出失败：" + (err instanceof Error ? err.message : String(err)), "bad"); return; }
    }
    exportCsv(`audit-${today()}.csv`, ["time", "action", "result", "user", "role", "protocol", "path", "key_id", "peer", "detail"],
      collected.map((e) => [e.ts ? new Date(Number(e.ts) * 1000).toISOString() : "", e.action, e.result, e.user, e.role, e.protocol, e.path, e.key_id, e.peer, e.detail]));
    toast(`已导出 ${collected.length} 条审计事件`, "ok");
  };

  return <div className="stack" onMouseEnter={() => setHovered(true)} onMouseLeave={() => setHovered(false)} onFocusCapture={() => setFocused(true)} onBlurCapture={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setFocused(false); }}>
    <div className="page-head"><div><h1>审计日志</h1><p>管理操作与认证事件{updated && <> · <span>{updated}</span></>}</p></div>
      <div className="actions"><Button data-audit-export disabled={!events.length} onClick={() => void exportAll()}>导出</Button>
        <Button variant="ghost" className={automatic ? "active" : ""} aria-pressed={automatic} onClick={() => setAutomatic(!automatic)}>自动刷新：{automatic ? "开" : "关"}</Button>
        <Button data-audit-refresh onClick={() => void refresh()}>刷新</Button>
        <Button variant="ghost" data-audit-new hidden={!newCount} onClick={() => { write({ page: null }); void fetchWindow().then(apply); }}>{newCount} 条新事件</Button></div></div>
    <div className="toolbar"><SearchBox attr="data-audit-search" value={search} onChange={setSearch} label="搜索审计日志" placeholder="搜索动作、对象、操作者或详情" />
      <Segmented items={[{ value: "all", label: "全部" }, { value: "change", label: "变更" }, { value: "auth", label: "认证" }]} value={kind}
        onChange={(v) => write({ kind: v === "all" ? null : v, type: v === "auth" ? "all" : category === "auth" ? null : category, page: null })} />
      <select className="input" data-audit-category aria-label="事件类型" style={{ width: "auto" }} value={category}
        onChange={(e) => write({ type: e.target.value === "all" ? null : e.target.value, page: null })}>
        <option value="all">全部类型</option>{CATEGORIES.map((c) => <option key={c} value={c}>{({ path: "路径", key: "密钥", proxy: "代理", srt: "SRT", record: "录制", auth: "认证" } as Record<string, string>)[c]}</option>)}</select>
      <span className="meta">{total} 条</span>
      <Button variant="ghost" data-audit-reset hidden={!(q.trim() || kind !== "all" || category !== "all" || page > 1)}
        onClick={() => { setSearch(""); write({ q: null, kind: null, type: null, page: null }); }}>重置</Button></div>
    {!enabled && <div className="error-banner" role="alert">审计日志未启用：在服务配置中设置审计路径后重启。</div>}
    <section className="panel">{events.length ? <div className="table-wrap audit-table" tabIndex={0} role="region" aria-label="审计数据表，可横向滚动"><table className="data audit-table">
      <caption className="sr-only">审计事件列表</caption><thead><tr><th>时间</th><th>动作</th><th>结果</th><th>对象</th><th>操作者</th><th>详情</th><th><span className="sr-only">操作</span></th></tr></thead><tbody data-audit-rows>
      {events.map((event, index) => <tr key={`${event.ts}-${index}`}>{timeCell(event.ts)}
        <td><div className="cell-main"><span className={`audit-dot ${String(event.action).split(".")[0]}`} />{LABELS[event.action] || event.action}</div><div className="cell-sub mono">{event.action}</div></td>
        <td>{resultBadge(event.result)}</td>
        <td title={event.path || event.key_id || event.detail || "—"}><div className="cell-main mono">{detail(event.path || event.key_id || event.detail)}</div><div className="cell-sub">{event.protocol || ""}</div></td>
        <td title={event.user || event.role || "—"}><div className="cell-main">{detail(event.user || event.role)}</div><div className="cell-sub mono">{event.peer || ""}</div></td>
        <td className="cell-sub" title={event.detail || "—"}>{detail(event.detail)}</td>
        <td><Button variant="ghost" data-audit-detail onClick={() => openDetail(event, overlays, toast)}>详情</Button></td></tr>)}
      </tbody></table></div> : <Empty title="没有匹配的审计事件" hint="调整搜索条件或等待新的操作" />}
      {events.length > 0 && <Pager page={page} pages={pages} range={total ? `${(page - 1) * PAGE_SIZE + 1}–${(page - 1) * PAGE_SIZE + events.length} / ${total}` : "0 条"}
        prevAttr="data-audit-prev" nextAttr="data-audit-next" onPrev={onPrev} onNext={onNext} />}
    </section></div>;
}

function openDetail(event: AuditEvent, overlays: ReturnType<typeof useOverlays>, toast: (m: string, k?: "" | "ok" | "bad") => void) {
  const fields: [string, string][] = [["时间", dateTime(event.ts)], ["动作", `${LABELS[event.action] || event.action} (${event.action})`],
    ["结果", event.result || "—"], ["用户", event.user || "—"], ["角色", event.role || "—"], ["协议", event.protocol || "—"],
    ["路径", event.path || "—"], ["Key ID", event.key_id || "—"], ["来源", event.peer || "—"], ["详情", event.detail || "—"]];
  const links: [string, string][] = [];
  if (event.path) { links.push(["查看路径", `#/config/paths?q=${encodeURIComponent(event.path)}`], ["查看直播", `#/live?q=${encodeURIComponent(event.path)}`]); }
  if (String(event.action).startsWith("proxy.") && event.path) links.push(["查看代理", `#/config/proxies?q=${encodeURIComponent(event.path)}`]);
  if (String(event.action).startsWith("record.") && event.path) links.push(["查看录制", `#/config/recordings?q=${encodeURIComponent(event.path)}`]);
  if (String(event.action).startsWith("srt.") && event.detail) links.push(["查看 SRT", `#/config/srt?q=${encodeURIComponent(event.detail)}`]);
  overlays.drawer({ title: "审计事件", description: `${LABELS[event.action] || event.action} · ${dateTime(event.ts)}`, showSubmit: false,
    body: <div className="stack"><DetailGrid items={fields.map(([label, value]) => ({ label, value }))} />
      {links.length > 0 && <section className="drawer-section"><h3>关联资源</h3><div className="actions">{links.map(([label, href]) => (
        <Button key={label} onClick={() => { overlays.closeTop(); location.hash = href; }}>{label}</Button>))}</div></section>}
      <section className="drawer-section"><div style={{ display: "flex", alignItems: "center", gap: 8 }}><h3 style={{ margin: 0 }}>原始记录</h3>
        <Button variant="ghost" style={{ marginLeft: "auto" }} onClick={() => void copyText(JSON.stringify(event, null, 2)).then(() => toast("JSON 已复制", "ok")).catch(() => toast("复制失败", "bad"))}>复制 JSON</Button></div>
        <pre className="code">{JSON.stringify(event, null, 2)}</pre></section></div> });
}
