import { useCallback, useEffect, useState } from "react";
import { Play } from "lucide-react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { bytes, copyText, dateTime, duration, exportCsv, num, today } from "../lib/format";
import type { VodStatus, VodsWindow } from "../lib/types";
import { useApp, useAutoRefresh } from "../store/AppContext";
import { playUrl } from "../components/PlayerDialog";
import { useOverlays } from "../components/Overlays";
import { Button, DetailGrid, Empty, Endpoint, Pager, SearchBox, Segmented } from "../components/Primitives";

const PAGE_SIZE = 24;
const VALID_CACHE = ["all", "cached", "uncached"];
const VALID_SORT = ["recent", "duration", "cached"];

export default function VodPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const q = params.get("q") || "";
  const cacheFilter = VALID_CACHE.includes(params.get("cache") || "") ? params.get("cache") || "all" : "all";
  const sort = VALID_SORT.includes(params.get("sort") || "") ? params.get("sort") || "recent" : "recent";
  const page = Math.max(1, Number(params.get("page") || 1) || 1);
  const [search, setSearch] = useState(q);
  const [items, setItems] = useState<VodStatus[]>([]);
  const [total, setTotal] = useState(0);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [updated, setUpdated] = useState("");
  const [loaded, setLoaded] = useState(false);

  const writeParams = (next: URLSearchParams, replace: boolean) => setParams(next, { replace });
  const fetchWindow = useCallback(async () => {
    const qs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((page - 1) * PAGE_SIZE), sort, cache: cacheFilter });
    if (q.trim()) qs.set("q", q.trim());
    try { const payload = await apiV1<VodsWindow>(`/vods?${qs}`);
      setItems(payload.items || []); setTotal(payload.total ?? 0); setLoaded(true);
      setUpdated(`更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`);
    } catch { setUpdated("刷新失败，显示上次数据"); }
  }, [page, sort, cacheFilter, q]);
  useEffect(() => { void fetchWindow(); }, [fetchWindow]);
  useEffect(() => { setSearch(q); }, [q]);
  useAutoRefresh(() => fetchWindow(), 10000);
  useEffect(() => { if (search === q) return; const t = setTimeout(() => {
    const next = new URLSearchParams(params); if (search.trim()) next.set("q", search.trim()); else next.delete("q");
    next.delete("page"); writeParams(next, true);
  }, 250); return () => clearTimeout(t); }, [search, q]);

  const setDiscrete = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [key, value] of Object.entries(patch)) { if (value) next.set(key, value); else next.delete(key); }
    if (!("page" in patch)) next.delete("page"); writeParams(next, false);
  };
  const exportAll = async () => {
    const collected: VodStatus[] = [];
    let allTotal = Number.POSITIVE_INFINITY;
    while (collected.length < allTotal) {
      const qs = new URLSearchParams({ limit: "1000", offset: String(collected.length), sort, cache: cacheFilter });
      if (q.trim()) qs.set("q", q.trim());
      try { const payload = await apiV1<VodsWindow>(`/vods?${qs}`);
        const batch = payload.items || [];
        allTotal = payload.total ?? batch.length;
        collected.push(...batch);
        if (!batch.length) break;
      } catch (err) { toast("导出失败：" + (err instanceof Error ? err.message : String(err)), "bad"); return; }
    }
    exportCsv(`vod-${today()}.csv`, ["id", "title", "duration_seconds", "plays", "cached", "cache_bytes", "playlist"],
      collected.map((v) => [v.id, v.title, v.duration_seconds, v.plays, v.cached, v.cache_bytes, v.playlist]));
    toast(`已导出 ${collected.length} 条点播`, "ok");
  };
  const toggle = (id: string, on: boolean) => setSelected((prev) => { const next = new Set(prev); if (on) next.add(id); else next.delete(id); return next; });
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  const crossPage = selected.size > items.length;
  const refreshBatch = async (ids: string[], onProgress?: (done: number, all: number) => void) => {
    const failures: { name: string; message: string }[] = [];
    for (let i = 0; i < ids.length; i++) {
      onProgress?.(i + 1, ids.length);
      try { await apiV1(`/vods/${encodeURIComponent(ids[i])}/refresh`, { method: "POST" }); }
      catch (err) { failures.push({ name: ids[i], message: err instanceof Error ? err.message : String(err) }); }
    }
    return { ok: ids.length - failures.length, failures };
  };
  const bulkRefresh = async () => {
    if (!selected.size) return;
    if (!await overlays.confirm({ title: "刷新点播缓存", message: `刷新所选 ${selected.size} 个点播的生成缓存？`, confirmLabel: "刷新" })) return;
    const ids = [...selected];
    const res = await refreshBatch(ids, (done, all) => { const btn = document.querySelector<HTMLButtonElement>("[data-vod-bulk]"); if (btn) btn.textContent = `刷新中 ${done}/${all}`; });
    setSelected(new Set());
    if (res.failures.length) overlays.bulkResult("批量刷新结果", res.ok, res.failures, async (failures) => {
      const retry = await refreshBatch(failures.map((f) => f.name));
      if (retry.failures.length) overlays.bulkResult("重试结果", retry.ok, retry.failures);
      else toast(`已补刷新 ${retry.ok} 个缓存`, "ok");
      bumpData(); void fetchWindow();
    }); else toast(`已刷新 ${res.ok} 个缓存`, "ok");
    bumpData(); void fetchWindow();
  };

  return <div className="stack">
    <div className="page-head"><div><h1>点播</h1><p>录制目录与文件 VOD 资源。{updated && <> · <span>{updated}</span></>}</p></div>
      <div className="actions"><Button data-vod-export onClick={() => void exportAll()}>导出</Button><Button onClick={() => void fetchWindow()}>刷新</Button></div></div>
    <div className="toolbar"><SearchBox attr="data-vod-search" value={search} onChange={setSearch} label="搜索点播" placeholder="搜索标题或 ID" />
      <Segmented items={[{ value: "all", label: "全部" }, { value: "cached", label: "已缓存" }, { value: "uncached", label: "未缓存" }]} value={cacheFilter}
        onChange={(v) => setDiscrete({ cache: v === "all" ? null : v })} />
      <select className="input" data-vod-sort aria-label="排序" style={{ width: "auto" }} value={sort} onChange={(e) => setDiscrete({ sort: e.target.value === "recent" ? null : e.target.value })}>
        <option value="recent">最近</option><option value="duration">时长</option><option value="cached">缓存大小</option></select>
      <span className="meta">{total} 条</span>
      <Button variant="ghost" data-vod-reset hidden={!(q.trim() || cacheFilter !== "all" || sort !== "recent" || page > 1)}
        onClick={() => { setSearch(""); setSelected(new Set()); setDiscrete({ q: null, cache: null, sort: null, page: null }); }}>重置</Button>
      {selected.size > 0 && <span className="toolbar-end"><Button variant="ghost" data-vod-copy-bulk onClick={() => void copyText([...selected].map((id) => `${location.origin}/vod/${id}/index.m3u8`).join("\n")).then(() => toast(`已复制 ${selected.size} 个地址`, "ok")).catch(() => toast("复制失败", "bad"))}>复制所选地址 ({selected.size}${crossPage ? " · 含其他页" : ""})</Button>
        <Button variant="ghost" onClick={() => setSelected(new Set())}>清空选择</Button>
        {!readonly && <Button variant="ghost" data-vod-bulk onClick={() => void bulkRefresh()}>刷新所选缓存 ({selected.size}${crossPage ? " · 含其他页" : ""})</Button>}</span>}</div>
    <div className="vod-grid" data-vod-results>{items.length ? items.map((vod) => (
      <div className={`vod-card${selected.has(vod.id) ? " selected" : ""}`} key={vod.id}>
        <div className="vod-thumb" style={{ "--hue": 200 + ([...vod.id].reduce((h, c) => (h * 31 + c.charCodeAt(0)) % 40, 0) - 20) } as React.CSSProperties}>
          <label className="vod-check"><input type="checkbox" checked={selected.has(vod.id)} aria-label={`选择 ${vod.title}`} onChange={(e) => toggle(vod.id, e.target.checked)} /></label>
          <button className="vod-play" aria-label="播放" disabled={!vod.duration_seconds} onClick={() => playUrl(vod.playlist, vod.title, { vod: true })}><Play size={18} aria-hidden="true" /></button>
          <span className="vod-duration">{vod.duration_seconds ? duration(vod.duration_seconds * 1000) : "生成中"}</span></div>
        <div className="vod-title"><h3 title={vod.title}>{vod.title}</h3><div className="cell-sub mono">{vod.id}</div></div>
        <div className="vod-meta"><span className="badge">{vod.cached ? `已缓存 · ${bytes(vod.cache_bytes)}` : "未缓存"}</span><span className="cell-sub">{dateTime(vod.created_at || 0)} · {vod.plays} 次播放</span></div>
        <div className="vod-actions"><Button disabled={!vod.duration_seconds} onClick={() => playUrl(vod.playlist, vod.title, { vod: true })}>播放</Button>
          <Button variant="ghost" disabled={!vod.duration_seconds} onClick={() => playUrl(vod.dash, vod.title, { vod: true, dash: true })}>预览 DASH</Button>
          {!readonly && <Button variant="ghost" onClick={async () => { try { await apiV1(`/vods/${encodeURIComponent(vod.id)}/refresh`, { method: "POST" }); toast("缓存已刷新", "ok"); void fetchWindow(); } catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); } }}>刷新缓存</Button>}
          <Button variant="ghost" onClick={() => openDetail(vod, overlays, readonly, () => void fetchWindow())}>详情</Button></div>
      </div>)) : loaded ? <Empty title="没有匹配的点播" hint="调整搜索条件" /> : <div className="skeleton" style={{ height: 160 }} />}</div>
    <Pager page={page} pages={pages} range={total ? `${(page - 1) * PAGE_SIZE + 1}–${(page - 1) * PAGE_SIZE + items.length} / ${total}` : "0 条"}
      onPrev={() => setDiscrete({ page: String(page - 1) })} onNext={() => setDiscrete({ page: String(page + 1) })} />
  </div>;
}

function openDetail(vod: VodStatus, overlays: ReturnType<typeof useOverlays>, readonly: boolean, reload: () => void) {
  const copy = (text: string) => void copyText(text);
  overlays.drawer({ title: vod.title, description: vod.id, showSubmit: false,
    body: <div className="stack">
      <DetailGrid items={[{ label: "录制时间", value: dateTime(vod.created_at || 0) }, { label: "时长", value: duration(vod.duration_seconds * 1000) },
        { label: "格式", value: "HLS · MPEG-TS" + (vod.dash ? " / DASH · fMP4" : "") }, { label: "缓存", value: vod.cached ? `已生成 · ${bytes(vod.cache_bytes)}` : "未生成" },
        { label: "播放次数", value: num(vod.plays) }, { label: "资源 ID", value: vod.id, mono: true }]} />
      <section className="drawer-section"><h3>播放地址</h3>
        <Endpoint label="HLS" url={location.origin + vod.playlist} onCopy={copy} />
        {vod.dash && <Endpoint label="DASH" url={location.origin + vod.dash} onCopy={copy} />}</section>
      <div className="actions"><Button disabled={!vod.duration_seconds} onClick={() => playUrl(vod.playlist, vod.title, { vod: true })}>播放</Button>
        {!readonly && <Button variant="ghost" onClick={async () => { try { await apiV1(`/vods/${encodeURIComponent(vod.id)}/refresh`, { method: "POST" }); reload(); } catch (err) { overlays.dialog({ title: "刷新失败", body: <p className="note">{err instanceof Error ? err.message : String(err)}</p> }); } }}>刷新生成缓存</Button>}</div>
    </div> });
}
