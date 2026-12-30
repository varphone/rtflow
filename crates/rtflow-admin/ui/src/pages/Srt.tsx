import { useCallback, useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { bytes, copyText, exportCsv, num, today } from "../lib/format";
import type { SrtEndpoint } from "../lib/types";
import { useApp } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { openSrtDrawer } from "../forms/SrtForm";
import { Button, DetailGrid, Empty, SearchBox, Segmented, SortHeader } from "../components/Primitives";

export default function SrtPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const tab = params.get("tab") === "push" ? "push" : "pull";
  const q = params.get("q") || "";
  const conn = ["connected", "offline"].includes(params.get("conn") || "") ? params.get("conn") || "all" : "all";
  const sortField = ["name", "remote", "connected", "bytes"].includes(params.get("sort") || "") ? params.get("sort") || "name" : "name";
  const sortDir = params.get("dir") === "-1" ? -1 : 1;
  const [search, setSearch] = useState(q);
  const [data, setData] = useState<{ pull: SrtEndpoint[]; push: SrtEndpoint[] }>({ pull: [], push: [] });
  const route = tab === "push" ? "pushes" : "pulls";

  const reload = useCallback(async () => {
    try { const [pulls, pushes] = await Promise.all([apiV1<{ items?: SrtEndpoint[] }>("/srt/pulls"), apiV1<{ items?: SrtEndpoint[] }>("/srt/pushes")]);
      setData({ pull: pulls.items || [], push: pushes.items || [] }); }
    catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  }, [toast]);
  useEffect(() => { void reload(); }, [reload]);
  useEffect(() => { setSearch(q); }, [q]);
  useEffect(() => { if (!readonly && params.get("new") === "1") {
    const next = new URLSearchParams(params); next.delete("new"); setParams(next, { replace: true });
    openSrtDrawer(tab, null, () => { bumpData(); void reload(); }); }
  }, []);
  const write = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [k, v] of Object.entries(patch)) { if (v) next.set(k, v); else next.delete(k); }
    setParams(next, { replace: patch.q !== undefined });
  };
  useEffect(() => { if (search === q) return; const t = setTimeout(() => write({ q: search.trim() || null }), 200); return () => clearTimeout(t); }, [search, q]);
  const visible = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return (data[tab] || []).filter((item) => (!needle || `${item.name || ""} ${item.id} ${item.remote || ""}`.toLowerCase().includes(needle)) && (conn === "all" || (conn === "connected" ? item.connected : !item.connected)))
      .sort((a, b) => {
        const val = (item: SrtEndpoint) => sortField === "remote" ? String(item.remote || "") : sortField === "connected" ? Number(Boolean(item.connected)) : sortField === "bytes" ? Number(item.bytes || 0) : String(item.name || item.id || "");
        const x = val(a), y = val(b); return (x < y ? -1 : x > y ? 1 : 0) * sortDir;
      });
  }, [data, tab, q, conn, sortField, sortDir]);
  const onSort = (field: string) => write({ sort: field, dir: sortField === field && sortDir > 0 ? "-1" : null });
  const create = () => openSrtDrawer(tab, null, () => { bumpData(); void reload(); });
  const toggle = async (item: SrtEndpoint) => {
    try { await apiV1(`/srt/${route}/${encodeURIComponent(item.id)}`, { method: "PATCH",
      body: { name: item.name, enabled: !item.enabled, remote: item.remote, stream_id: item.stream_id || null, mount: item.mount || null, pbkeylen: item.pbkeylen || 0, latency_ms: item.latency_ms || null },
      headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast("状态已更新", "ok"); bumpData(); void reload(); }
    catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  };
  const remove = async (item: SrtEndpoint) => {
    if (!await overlays.confirm({ title: "删除 SRT 端点", message: `删除 ${item.id}？此操作不可撤销。`, confirmLabel: "删除", danger: true, requireText: item.id })) return;
    try { await apiV1(`/srt/${route}/${encodeURIComponent(item.id)}`, { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast("已删除", "ok"); bumpData(); void reload(); }
    catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  };

  return <div className="stack">
    <div className="page-head"><div><h1>SRT</h1><p>SRT 拉流与推流端点，保存后单端点热更新。</p></div>
      <div className="actions"><Button data-srt-export onClick={() => {
        exportCsv(`srt-${tab}-${today()}.csv`, ["direction", "id", "name", "enabled", "connected", "remote", "mount", "stream_id", "latency_ms", "pbkeylen", "bytes", "last_error"],
          visible.map((i) => [tab, i.id, i.name || "", i.enabled, i.connected, i.remote || "", i.mount || "", i.stream_id || "", i.latency_ms || "", i.pbkeylen || 0, i.bytes || 0, i.last_error || ""]));
        toast(`已导出 ${visible.length} 个 SRT 端点`, "ok"); }}>导出</Button>
      {!readonly && <Button variant="primary" data-action="create" onClick={create}>{tab === "push" ? "新增推流" : "新增拉流"}</Button>}
      <Button onClick={() => void reload()}>刷新</Button></div></div>
    <div className="tabs"><button className={`tab${tab === "pull" ? " active" : ""}`} data-srt-tab="pull" onClick={() => write({ tab: null })}>拉流</button>
      <button className={`tab${tab === "push" ? " active" : ""}`} data-srt-tab="push" onClick={() => write({ tab: "push" })}>推流</button></div>
    <div className="toolbar"><SearchBox attr="data-srt-search" value={search} onChange={setSearch} label="搜索 SRT 端点" placeholder="搜索名称、ID 或远端地址" />
      <Segmented items={[{ value: "all", label: "全部" }, { value: "connected", label: "已连接" }, { value: "offline", label: "未连接" }]} value={conn}
        onChange={(v) => write({ conn: v === "all" ? null : v })} />
      <span className="meta">{visible.length} 条 · {visible.filter((i) => i.connected).length} 已连接</span>
      <Button variant="ghost" data-srt-reset hidden={!(q.trim() || conn !== "all")} onClick={() => { setSearch(""); write({ q: null, conn: null, sort: null, dir: null }); }}>重置</Button></div>
    <section className="panel">{visible.length ? <div className="table-wrap" tabIndex={0} role="region" aria-label="数据表，可横向滚动"><table className="data srt-table">
      <caption className="sr-only">共 {visible.length} 个 SRT 端点</caption><thead><tr><th><SortHeader field="name" label="名称" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th><th>状态</th>
        <th><SortHeader field="remote" label="远端" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th><th>Mount</th>
        <th><SortHeader field="connected" label="连接" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th>
        <th><SortHeader field="bytes" label="流量" sort={{ field: sortField, dir: sortDir }} onSort={onSort} /></th><th>错误</th><th><span className="sr-only">操作</span></th></tr></thead><tbody>
      {visible.map((item) => <tr key={item.id}><td><button className="link-cell" title={item.name || item.id} onClick={() => openDetail(item, tab, overlays, readonly, data[tab].map((e) => e.name || ""), data[tab].map((e) => e.mount).filter(Boolean) as string[], () => void reload())}>{item.name || item.id}</button><div className="cell-sub mono">{item.id}</div></td>
        <td><span className={`badge${item.enabled ? " ok" : ""}`}>{item.enabled ? "启用" : "停用"}</span></td><td className="mono" title={item.remote}>{item.remote}</td>
        <td className="mono" title={item.mount || "—"}>{item.mount || "—"}</td><td>{item.connected ? <span className="badge ok">已连接</span> : "—"}</td>
        <td className="mono">{bytes(item.bytes || 0)}</td><td className="cell-sub" title={item.last_error || "—"}>{item.last_error || "—"}</td>
        <td><div className="row-actions">{!readonly && <><Button onClick={() => openSrtDrawer(tab, item, () => { bumpData(); void reload(); })}>编辑</Button>
          <Button variant="ghost" onClick={() => void toggle(item)}>{item.enabled ? "停用" : "启用"}</Button>
          <Button variant="danger" strong onClick={() => void remove(item)}>删除</Button></>}</div></td></tr>)}
    </tbody></table></div> : <Empty title={`暂无 SRT ${tab === "push" ? "推流" : "拉流"}`} hint="创建第一个端点开始推流或拉流"
      action={!readonly ? <Button onClick={create}>{tab === "push" ? "新增推流" : "新增拉流"}</Button> : undefined} />}</section>
  </div>;
}

function openDetail(item: SrtEndpoint, tab: "pull" | "push", overlays: ReturnType<typeof useOverlays>, readonly: boolean, taken: string[], takenMounts: string[], reload: () => void) {
  overlays.drawer({ title: item.name || item.id, description: `SRT ${tab === "push" ? "推流" : "拉流"}端点`, showSubmit: false,
    body: <SrtDetailBody item={item} tab={tab} overlays={overlays} readonly={readonly} taken={taken} takenMounts={takenMounts} reload={reload} /> });
}

function SrtDetailBody({ item, tab, overlays, readonly, taken, takenMounts, reload }: {
  item: SrtEndpoint; tab: "pull" | "push"; overlays: ReturnType<typeof useOverlays>; readonly: boolean;
  taken: string[]; takenMounts: string[]; reload: () => void;
}) {
  const [live, setLive] = useState(item);
  const route = tab === "push" ? "pushes" : "pulls";
  useEffect(() => {
    const timer = setInterval(async () => {
      if (document.hidden) return;
      try { const payload = await apiV1<{ items?: SrtEndpoint[] }>(`/srt/${route}`);
        const found = (payload.items || []).find((e) => e.id === item.id); if (found) setLive(found);
      } catch { /* keep last */ }
    }, 2000);
    return () => clearInterval(timer);
  }, [item.id, route]);
  return <div className="stack"><DetailGrid items={[
    { label: "状态", value: live.enabled ? "启用" : "停用" }, { label: "连接", value: live.connected ? "已连接" : "未连接" },
    { label: "远端", value: live.remote || "—", mono: true }, { label: "Mount", value: live.mount || "—", mono: true },
    { label: "Stream ID", value: live.stream_id || "—", mono: true }, { label: "已传输", value: bytes(live.bytes || 0), mono: true },
    { label: "延迟", value: live.latency_ms ? `${num(live.latency_ms)} ms` : "默认" },
    { label: "加密", value: live.encrypted ? `AES-${(live.pbkeylen || 16) * 8}` : "未启用" }]} />
    {live.last_error && <div className="error-banner" role="alert">{live.last_error}</div>}
    <div className="actions"><Button disabled={readonly} onClick={() => { overlays.closeTop(); openSrtDrawer(tab, item, reload); }}>编辑</Button>
      <Button variant="ghost" disabled={readonly} onClick={async () => { try { await apiV1(`/srt/${route}/${encodeURIComponent(item.id)}`, {
        method: "PATCH", body: { name: item.name, enabled: !live.enabled, remote: item.remote, stream_id: item.stream_id || null, mount: item.mount || null, pbkeylen: item.pbkeylen || 0, latency_ms: item.latency_ms || null },
        headers: item.revision ? { "If-Match": String(item.revision) } : {} }); overlays.closeTop(); reload(); } catch (err) { showErr(overlays, err); } }}>{live.enabled ? "停用" : "启用"}</Button>
      <Button variant="ghost" disabled={readonly} onClick={() => { overlays.closeTop(); openSrtDrawer(tab, item, reload, { clone: true, taken, takenMounts }); }}>复制端点</Button>
      <Button variant="ghost" onClick={() => void copyText(item.remote)}>复制远端</Button>
      {item.mount && <Button variant="ghost" onClick={() => { overlays.closeTop(); location.hash = `#/live?q=${encodeURIComponent(item.mount || "")}`; }}>查看 Mount</Button>}
      <Button variant="danger" strong disabled={readonly} onClick={async () => {
        if (!await overlays.confirm({ title: "删除 SRT 端点", message: `删除 ${item.id}？此操作不可撤销。`, confirmLabel: "删除", danger: true, requireText: item.id })) return;
        try { await apiV1(`/srt/${route}/${encodeURIComponent(item.id)}`, { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); overlays.closeTop(); reload(); }
        catch (err) { showErr(overlays, err); } }}>删除</Button></div>
  </div>;
}

function showErr(overlays: ReturnType<typeof useOverlays>, err: unknown) {
  overlays.dialog({ title: "操作失败", body: <p className="note">{err instanceof Error ? err.message : String(err)}</p> });
}
