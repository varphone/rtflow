import { useCallback, useEffect, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { bytes, copyText, dateTime, exportCsv, num, today } from "../lib/format";
import type { RecordingStatus } from "../lib/types";
import { useApp, useAutoRefresh } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { Button, ButtonLink, DetailGrid, Empty, Pager, SearchBox, Segmented, SortHeader } from "../components/Primitives";

const PAGE_SIZE = 24;
const VALID_STATUS = ["active", "inactive"];
const VALID_SORT = ["path", "segments", "bytes"];

export default function RecordingsPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const q = params.get("q") || "";
  const status = VALID_STATUS.includes(params.get("status") || "") ? params.get("status") || "all" : "all";
  const sortField = VALID_SORT.includes(params.get("sort") || "") ? params.get("sort") || "path" : "path";
  const sortDir = params.get("dir") === "-1" ? -1 : 1;
  const page = Math.max(1, Number(params.get("page") || 1) || 1);
  const [search, setSearch] = useState(q);
  const [items, setItems] = useState<RecordingStatus[]>([]);
  const [total, setTotal] = useState(0);
  const [updated, setUpdated] = useState("");
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);

  const fetchWindow = useCallback(async () => {
    const qs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((page - 1) * PAGE_SIZE), sort: sortField, dir: String(sortDir) });
    if (q.trim()) qs.set("q", q.trim());
    if (status !== "all") qs.set("status", status);
    try { const payload = await apiV1<{ items?: RecordingStatus[]; total?: number } | RecordingStatus[]>(`/recordings?${qs}`);
      const list = Array.isArray(payload) ? payload : (payload.items || []);
      setItems(list); setTotal(Array.isArray(payload) ? list.length : (payload.total ?? list.length));
      setUpdated(`更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`);
    } catch { setUpdated("刷新失败，显示上次数据"); }
  }, [page, sortField, sortDir, q, status]);
  useEffect(() => { void fetchWindow(); }, [fetchWindow]);
  useEffect(() => { setSearch(q); }, [q]);
  useAutoRefresh(() => fetchWindow(), 2000, () => !hovered && !focused);
  useEffect(() => { if (search === q) return; const t = setTimeout(() => {
    const next = new URLSearchParams(params); if (search.trim()) next.set("q", search.trim()); else next.delete("q");
    next.delete("page"); setParams(next, { replace: true }); }, 250); return () => clearTimeout(t); }, [search, q]);
  const write = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [k, v] of Object.entries(patch)) { if (v) next.set(k, v); else next.delete(k); }
    if (!("page" in patch)) next.delete("page"); setParams(next);
  };
  const onSort = (field: string) => write({ sort: field, dir: sortField === field && sortDir > 0 ? "-1" : null });
  const exportAll = async () => {
    const collected: RecordingStatus[] = [];
    let allTotal = Number.POSITIVE_INFINITY;
    while (collected.length < allTotal) {
      const qs = new URLSearchParams({ limit: "1000", offset: String(collected.length), sort: sortField, dir: String(sortDir) });
      if (q.trim()) qs.set("q", q.trim());
      if (status !== "all") qs.set("status", status);
      try { const payload = await apiV1<{ items?: RecordingStatus[]; total?: number } | RecordingStatus[]>(`/recordings?${qs}`);
        const batch = Array.isArray(payload) ? payload : payload.items || [];
        allTotal = Array.isArray(payload) ? batch.length : (payload.total ?? batch.length);
        collected.push(...batch);
        if (!batch.length) break;
      } catch (err) { toast("导出失败：" + (err instanceof Error ? err.message : String(err)), "bad"); return; }
    }
    exportCsv(`recordings-${today()}.csv`, ["path", "active", "segments", "bytes", "dropped", "started_at", "last_error"],
      collected.map((r) => [r.path, r.active, r.segments, r.bytes, r.dropped, dateTime(r.started_at || 0), r.last_error || ""]));
    toast(`已导出 ${collected.length} 条录制任务`, "ok");
  };
  const action = async (item: RecordingStatus) => {
    const start = !item.active;
    if (!await overlays.confirm({ title: start ? "开始录制" : "停止录制", message: `${start ? "开始" : "停止"} ${item.path} 的录制？`, confirmLabel: start ? "开始" : "停止", danger: !start })) return;
    try { await apiV1(`/recordings/${start ? "start" : "stop"}?path=${encodeURIComponent(item.path)}`, { method: "POST" }); toast("操作已提交", "ok"); bumpData(); void fetchWindow(); }
    catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  };
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));

  return <div className="stack" onMouseEnter={() => setHovered(true)} onMouseLeave={() => setHovered(false)} onFocusCapture={() => setFocused(true)} onBlurCapture={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setFocused(false); }}>
    <div className="page-head"><div><h1>录制</h1><p>当前录制任务，数据每 2 秒原地刷新；按路径的录制开关在“路径”中设置。{updated && <> · <span>{updated}</span></>}</p></div>
      <div className="actions"><Button data-rec-export onClick={() => void exportAll()}>导出</Button><Button onClick={() => void fetchWindow()}>刷新</Button></div></div>
    <div className="toolbar"><SearchBox attr="data-rec-search" value={search} onChange={setSearch} label="搜索录制任务" placeholder="搜索录制路径" />
      <Segmented items={[{ value: "all", label: "全部" }, { value: "active", label: "录制中" }, { value: "inactive", label: "已停止" }]} value={status}
        onChange={(v) => write({ status: v === "all" ? null : v })} />
      <span className="meta">{total} 条</span>
      <Button variant="ghost" data-rec-reset hidden={!(q.trim() || status !== "all" || page > 1)} onClick={() => { setSearch(""); write({ q: null, status: null, sort: null, dir: null, page: null }); }}>重置</Button></div>
    <section className="panel">{items.length ? <div className="table-wrap" tabIndex={0} role="region" aria-label="数据表，可横向滚动"><table className="data recordings-table">
      <caption className="sr-only">共 {items.length} 条录制任务</caption><thead><tr>
      <th><SortHeader field="path" label="路径" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th>
      <th><SortHeader field="segments" label="分段" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th>
      <th><SortHeader field="bytes" label="大小" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th>
      <th>状态</th><th><span className="cell-sub">错误</span></th><th><span className="sr-only">操作</span></th></tr></thead><tbody>
      {items.map((item) => <tr key={item.path}><td><button className="link-cell mono" title={item.path} onClick={() => openDetail(item, overlays, readonly, () => void fetchWindow())}>{item.path}</button></td>
        <td className="mono">{num(item.segments)}</td><td className="mono">{bytes(item.bytes)}</td>
        <td><span className={`badge${item.active ? " ok" : ""}`}>{item.active ? "录制中" : "已停止"}</span></td>
        <td className="cell-sub" title={item.last_error || "—"}>{item.last_error || "—"}</td>
        <td><div className="row-actions"><Button variant="ghost" onClick={() => { location.hash = `#/vod?q=${encodeURIComponent(item.path)}`; }}>点播</Button>
          {!readonly && <Button onClick={() => void action(item)}>{item.active ? "停止" : "开始"}</Button>}</div></td></tr>)}
    </tbody></table></div> : <Empty title="暂无录制任务" hint="在路径中开启录制，或等待发布者上线" action={<ButtonLink size="small" href="#/config/paths">前往路径配置</ButtonLink>} />}
      <Pager page={page} pages={pages} range={total ? `${(page - 1) * PAGE_SIZE + 1}–${(page - 1) * PAGE_SIZE + items.length} / ${total}` : "0 条"}
        onPrev={() => write({ page: String(page - 1) })} onNext={() => write({ page: String(page + 1) })} />
    </section></div>;
}

function openDetail(item: RecordingStatus, overlays: ReturnType<typeof useOverlays>, readonly: boolean, reload: () => void) {
  overlays.drawer({ title: item.path, description: "录制任务运行详情", showSubmit: false,
    body: <RecDetailBody item={item} overlays={overlays} readonly={readonly} reload={reload} /> });
}

function RecDetailBody({ item, overlays, readonly, reload }: { item: RecordingStatus; overlays: ReturnType<typeof useOverlays>; readonly: boolean; reload: () => void }) {
  const [live, setLive] = useState(item);
  useEffect(() => {
    const timer = setInterval(async () => {
      if (document.hidden) return;
      try { const payload = await apiV1<{ items?: RecordingStatus[] } | RecordingStatus[]>(`/recordings?path=${encodeURIComponent(item.path)}&limit=1`);
        const list = Array.isArray(payload) ? payload : payload.items || [];
        if (list.length) setLive(list[0]); else setLive((prev) => ({ ...prev, active: false }));
      } catch { /* keep last */ }
    }, 2000);
    return () => clearInterval(timer);
  }, [item.path]);
  return <div className="stack"><DetailGrid items={[{ label: "状态", value: live.active ? "录制中" : "已停止" },
    { label: "开始时间", value: dateTime(live.started_at || 0) }, { label: "分段", value: num(live.segments) },
    { label: "已写入", value: bytes(live.bytes) }, { label: "丢弃", value: num(live.dropped) },
    { label: "错误", value: live.last_error || "—" }]} />
    <section className="drawer-section"><div style={{ display: "flex", alignItems: "center", gap: 8 }}><h3 style={{ margin: 0 }}>录制目录</h3>
      <Button variant="ghost" style={{ marginLeft: "auto" }} onClick={() => void copyText(live.directory || "")}>复制</Button></div>
      <pre className="code wrap">{live.directory || "—"}</pre></section>
    <div className="actions"><Button disabled={readonly} onClick={async () => {
      const start = !live.active;
      if (!await overlays.confirm({ title: start ? "开始录制" : "停止录制", message: `${start ? "开始" : "停止"} ${live.path} 的录制？`, confirmLabel: start ? "开始" : "停止", danger: !start })) return;
      try { await apiV1(`/recordings/${start ? "start" : "stop"}?path=${encodeURIComponent(live.path)}`, { method: "POST" }); overlays.closeTop(); reload(); }
      catch (err) { overlays.dialog({ title: "操作失败", body: <p className="note">{err instanceof Error ? err.message : String(err)}</p> }); } }}>{live.active ? "停止录制" : "开始录制"}</Button>
      <Button variant="ghost" onClick={() => { overlays.closeTop(); location.hash = `#/vod?q=${encodeURIComponent(live.path)}`; }}>查看点播</Button></div>
  </div>;
}
