import { useCallback, useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { copyText, dateTime, exportCsv, isoTime, today } from "../lib/format";
import type { PathRecord, SystemView } from "../lib/types";
import { useApp } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { openPathDrawer } from "../forms/PathForm";
import { Button, DetailGrid, Empty, Endpoint, SearchBox, Segmented, SortHeader } from "../components/Primitives";

export default function PathsPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const q = params.get("q") || "";
  const stateFilter = ["enabled", "disabled"].includes(params.get("state") || "") ? params.get("state") || "all" : "all";
  const sortField = ["name", "source", "max_readers", "updated_at"].includes(params.get("sort") || "") ? params.get("sort") || "name" : "name";
  const sortDir = params.get("dir") === "-1" ? -1 : 1;
  const [search, setSearch] = useState(q);
  const [all, setAll] = useState<PathRecord[]>([]);
  const [system, setSystem] = useState<Partial<SystemView>>({});

  const reload = useCallback(async () => {
    try { const [paths, sys] = await Promise.all([apiV1<PathRecord[]>("/paths/config"), apiV1<SystemView>("/system")]);
      setAll(Array.isArray(paths) ? paths : []); setSystem(sys); }
    catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  }, [toast]);
  useEffect(() => { void reload(); }, [reload]);
  useEffect(() => { setSearch(q); }, [q]);
  useEffect(() => { if (!readonly && params.get("new") === "1") {
    const next = new URLSearchParams(params); next.delete("new"); setParams(next, { replace: true });
    openPathDrawer(null, () => { bumpData(); void reload(); }); }
  }, []);

  const write = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [k, v] of Object.entries(patch)) { if (v) next.set(k, v); else next.delete(k); }
    setParams(next, { replace: patch.q !== undefined });
  };
  useEffect(() => { if (search === q) return; const t = setTimeout(() => write({ q: search.trim() || null }), 200); return () => clearTimeout(t); }, [search, q]);

  const visible = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return all.filter((p) => (!needle || p.name.toLowerCase().includes(needle)) && (stateFilter === "all" || (stateFilter === "enabled" ? p.enabled : !p.enabled)))
      .sort((a, b) => {
        const val = (p: PathRecord) => sortField === "name" ? p.name.toLowerCase() : sortField === "updated_at" ? Number(p.updated_at || 0) : sortField === "max_readers" ? Number(p.max_readers || Number.MAX_SAFE_INTEGER) : String(p.source || "");
        const x = val(a), y = val(b); return (x < y ? -1 : x > y ? 1 : 0) * sortDir;
      });
  }, [all, q, stateFilter, sortField, sortDir]);
  const writable = (item: PathRecord) => item.source !== "config" && item.metadata?.managed_by !== "rtsp-pull";

  return <div className="stack">
    <div className="page-head"><div><h1>路径</h1><p>路径策略、发布/观看开关与录制。</p></div>
      <div className="actions"><Button data-path-export onClick={() => {
        exportCsv(`paths-${today()}.csv`, ["name", "source", "enabled", "publish", "read", "record", "max_readers", "tenant", "updated_at"],
          visible.map((p) => [p.name, p.source, p.enabled, p.publish, p.read, p.record, p.max_readers, p.tenant || "", isoTime(p.updated_at)]));
        toast(`已导出 ${visible.length} 条路径`, "ok");
      }}>导出</Button>
      {!readonly && <Button variant="primary" data-action="create" onClick={() => openPathDrawer(null, () => { bumpData(); void reload(); })}>新建路径</Button>}
      <Button onClick={() => void reload()}>刷新</Button></div></div>
    <div className="toolbar"><SearchBox attr="data-path-search" value={search} onChange={setSearch} label="搜索路径" placeholder="搜索路径" />
      <Segmented items={[{ value: "all", label: "全部" }, { value: "enabled", label: "启用" }, { value: "disabled", label: "停用" }]} value={stateFilter}
        onChange={(v) => write({ state: v === "all" ? null : v })} />
      <span className="meta">{visible.length} 条 · {visible.filter((p) => p.enabled).length} 启用</span>
      <Button variant="ghost" data-path-reset hidden={!(q.trim() || stateFilter !== "all")} onClick={() => { setSearch(""); write({ q: null, state: null, sort: null, dir: null }); }}>重置</Button></div>
    <section className="panel" data-path-panel>{visible.length ? <div className="table-wrap" tabIndex={0} role="region" aria-label="数据表，可横向滚动"><table className="data paths-table">
      <caption className="sr-only">共 {visible.length} 条路径</caption><thead><tr>
      <th><SortHeader field="name" label="路径" sort={{ field: sortField, dir: sortDir }} onSort={(f) => write({ sort: f, dir: sortField === f && sortDir > 0 ? "-1" : null })} /></th>
      <th><SortHeader field="source" label="来源" sort={{ field: sortField, dir: sortDir }} onSort={(f) => write({ sort: f, dir: sortField === f && sortDir > 0 ? "-1" : null })} /></th>
      <th>发布 / 观看</th><th>录制</th>
      <th><SortHeader field="max_readers" label="最大读者" sort={{ field: sortField, dir: sortDir }} onSort={(f) => write({ sort: f, dir: sortField === f && sortDir > 0 ? "-1" : null })} /></th>
      <th><SortHeader field="updated_at" label="更新时间" sort={{ field: sortField, dir: sortDir }} onSort={(f) => write({ sort: f, dir: sortField === f && sortDir > 0 ? "-1" : null })} /></th><th><span className="sr-only">操作</span></th></tr></thead><tbody>
      {visible.map((item) => <tr key={item.name}><td><button className="link-cell mono" title={`/${item.name}`} onClick={() => openDetail(item, system, readonly, overlays, visible.map((p) => p.name), () => void reload())}>/{item.name}</button>
        <div className="cell-sub">{item.enabled ? "启用" : "停用"}</div></td>
        <td><span className="badge">{item.source === "config" ? "配置（只读）" : item.source === "dynamic" ? "动态" : item.source}</span>
          {item.metadata?.managed_by === "rtsp-pull" && <span className="badge codec" style={{ marginLeft: 4 }}>拉流托管</span>}</td>
        <td>{item.publish ? <span className="badge ok">发布</span> : ""} {item.read ? <span className="badge ok">观看</span> : <span className="badge bad">不可读</span>}</td>
        <td>{item.record ? <span className="badge ok">开启</span> : "—"}</td><td className="mono">{item.max_readers || "∞"}</td><td>{dateTime(item.updated_at)}</td>
        <td><div className="row-actions">{!readonly && writable(item) && <><Button onClick={() => openPathDrawer(item, () => { bumpData(); void reload(); })}>编辑</Button>
          <Button variant="ghost" onClick={async () => { try { await apiV1(`/paths/${encodeURIComponent(item.name)}`, { method: "PATCH", body: { enabled: !item.enabled }, headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast(item.enabled ? "路径已停用" : "路径已启用", "ok"); bumpData(); void reload(); } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); } }}>{item.enabled ? "停用" : "启用"}</Button></>}
          {!readonly && <Button variant="ghost" onClick={async () => { if (!await overlays.confirm({ title: "断开连接", message: `断开路径 ${item.name} 的全部发布者与观看者？`, confirmLabel: "断开", danger: true })) return;
            try { await apiV1(`/kick?path=${encodeURIComponent(item.name)}`, { method: "POST" }); toast("已断开", "ok"); } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); } }}>断开</Button>}
          {!readonly && writable(item) && <Button variant="danger" strong onClick={async () => { if (!await overlays.confirm({ title: "删除路径", message: `删除 ${item.name}？此操作不可撤销。`, confirmLabel: "删除", danger: true, requireText: item.name })) return;
            try { await apiV1(`/paths/${encodeURIComponent(item.name)}`, { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast("路径已删除", "ok"); bumpData(); void reload(); } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); } }}>删除</Button>}</div></td></tr>)}
    </tbody></table></div> : <Empty title={readonly ? "当前为只读模式，路径由服务端配置提供" : "暂无路径记录"} hint="新建路径或通过配置提供 glob 规则"
      action={!readonly ? <Button onClick={() => openPathDrawer(null, () => { bumpData(); void reload(); })}>新建路径</Button> : undefined} />}</section>
  </div>;
}

function openDetail(item: PathRecord, system: Partial<SystemView>, readonly: boolean, overlays: ReturnType<typeof useOverlays>, taken: string[], reload: () => void) {
  const base = String(system.rtmp_base || `rtmp://${location.hostname}:1935`).replace(/\/$/, "");
  const rtsp = String(system.rtsp_base || `rtsp://${location.hostname}:8554`).replace(/\/$/, "");
  const hls = `${location.origin}${system.hls_prefix || "/hls"}/${item.name}/index.m3u8`;
  const dash = `${location.origin}/dash/${item.name}/manifest.mpd`;
  const writable = item.source !== "config" && item.metadata?.managed_by !== "rtsp-pull";
  overlays.drawer({ title: `/${item.name}`, description: "路径策略、输出协议与关联资源。", showSubmit: false,
    body: <div className="stack">
      <DetailGrid items={[{ label: "状态", value: item.enabled ? "启用" : "停用" }, { label: "来源", value: item.source },
        { label: "允许操作", value: [item.publish && "发布", item.read && "观看", item.record && "录制"].filter(Boolean).join(" · ") || "无" },
        { label: "最大读者", value: item.max_readers || "∞" }, { label: "租户", value: item.tenant || "—" }, { label: "修订", value: item.revision || 1 }]} />
      <section className="drawer-section"><h3>输出协议</h3><div className="feature-list">
        {[item.hls && "HLS", item.dash && "DASH", item.flv && "HTTP-FLV", item.webrtc && "WebRTC"].filter(Boolean).map((p) => <span className="badge" key={String(p)}>{String(p)}</span>)}</div></section>
      <section className="drawer-section"><h3>标签与有效期</h3><DetailGrid items={[
        { label: "标签", value: Object.entries(item.labels || {}).map(([k, v]) => `${k}=${v}`).join(" · ") || "—", mono: true },
        { label: "元数据", value: item.metadata == null ? "—" : JSON.stringify(item.metadata), mono: true },
        { label: "过期时间", value: item.expires_at ? dateTime(item.expires_at) : "不过期" }]} /></section>
      <section className="drawer-section"><h3>访问地址</h3>
        <Endpoint label="HLS" url={hls} onCopy={(t) => void copyText(t)} />
        {item.dash && <Endpoint label="DASH" url={dash} onCopy={(t) => void copyText(t)} />}
        <Endpoint label="RTSP" url={`${rtsp}/${item.name}`} onCopy={(t) => void copyText(t)} />
        <Endpoint label="RTMP" url={`${base}/${item.name}`} onCopy={(t) => void copyText(t)} /></section>
      <div className="actions"><Button disabled={!writable || readonly} onClick={() => { overlays.closeTop(); openPathDrawer(item, reload); }}>编辑策略</Button>
        <Button variant="ghost" disabled={readonly} onClick={() => { overlays.closeTop(); openPathDrawer(item, reload, { clone: true, taken }); }}>复制路径</Button>
        <Button variant="danger" strong disabled={readonly} onClick={async () => { if (!await overlays.confirm({ title: "断开连接", message: `断开路径 ${item.name} 的全部发布者与观看者？`, confirmLabel: "断开", danger: true })) return;
          try { await apiV1(`/kick?path=${encodeURIComponent(item.name)}`, { method: "POST" }); overlays.closeTop(); reload(); } catch (err) { toastError(overlays, err); } }}>断开</Button></div>
    </div> });
}

function toastError(overlays: ReturnType<typeof useOverlays>, err: unknown) {
  overlays.dialog({ title: "操作失败", body: <p className="note">{err instanceof Error ? err.message : String(err)}</p> });
}
