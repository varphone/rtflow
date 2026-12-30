import { useCallback, useEffect, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { audioLabel, bytes, copyText, exportCsv, fps, num, resolution, today } from "../lib/format";
import type { StreamView, StreamsWindow } from "../lib/types";
import { useApp, useAutoRefresh } from "../store/AppContext";
import { playUrl } from "../components/PlayerDialog";
import { useOverlays } from "../components/Overlays";
import { Button, DetailGrid, Empty, Endpoint, Panel, Pager, SearchBox, Segmented, SortHeader } from "../components/Primitives";

const PAGE_SIZE = 24;
const canPlay = (s: StreamView) => s.playable ?? s.publisher;
const VALID_STATUS = ["all", "live", "idle"];
const VALID_SORT = ["name", "status", "subscribers", "frames"];

export default function LivePage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const q = params.get("q") || "";
  const status = VALID_STATUS.includes(params.get("status") || "") ? params.get("status") || "all" : "all";
  const sortField = VALID_SORT.includes(params.get("sort") || "") ? params.get("sort") || "name" : "name";
  const sortDir = params.get("dir") === "-1" ? -1 : 1;
  const sort = { field: sortField, dir: sortDir };
  const page = Math.max(1, Number(params.get("page") || 1) || 1);
  const [search, setSearch] = useState(q);
  const [items, setItems] = useState<StreamView[]>([]);
  const [total, setTotal] = useState(0);
  const [liveTotal, setLiveTotal] = useState(0);
  const [updated, setUpdated] = useState("");
  const [automatic, setAutomatic] = useState(() => localStorage.getItem("rtflow-auto-live") !== "off");
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [loaded, setLoaded] = useState(false);
  const selectionRef = useRef(selected); selectionRef.current = selected;

  const writeParams = useCallback((next: URLSearchParams, replace: boolean) => {
    setParams(next, { replace });
  }, [setParams]);

  const fetchWindow = useCallback(async () => {
    const qs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((page - 1) * PAGE_SIZE), sort: sortField, dir: String(sortDir) });
    if (q.trim()) qs.set("q", q.trim());
    if (status !== "all") qs.set("status", status);
    try {
      const payload = await apiV1<StreamsWindow>(`/streams?${qs}`);
      setItems(payload.items || []); setTotal(payload.total ?? 0); setLiveTotal(payload.live_total ?? 0);
      setUpdated(`更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`); setLoaded(true);
    } catch { setUpdated("刷新失败，显示上次数据"); }
  }, [page, sortField, sortDir, q, status]);

  useEffect(() => { void fetchWindow(); }, [fetchWindow]);
  useEffect(() => { setSearch(q); }, [q]);
  useAutoRefresh(() => fetchWindow(), 5000, () => automatic);
  useEffect(() => { localStorage.setItem("rtflow-auto-live", automatic ? "on" : "off"); }, [automatic]);

  const updateQuery = (value: string, replace: boolean) => {
    const next = new URLSearchParams(params);
    if (value.trim()) next.set("q", value.trim()); else next.delete("q");
    next.delete("page"); writeParams(next, replace);
  };
  useEffect(() => {
    if (search === q) return;
    const timer = setTimeout(() => updateQuery(search, true), 250);
    return () => clearTimeout(timer);
  }, [search, q]);

  const setDiscrete = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [key, value] of Object.entries(patch)) { if (value) next.set(key, value); else next.delete(key); }
    if (!("page" in patch)) next.delete("page");
    writeParams(next, false);
  };
  const onSort = (field: string) => setDiscrete({ sort: field, dir: sort.field === field && sort.dir > 0 ? "-1" : null });
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  const crossPage = selected.size > items.length;
  const syncSelection = () => {
    const all = document.querySelector<HTMLInputElement>("[data-select-all]");
    const picked = items.filter((i) => selected.has(i.path)).length;
    if (all) { all.checked = picked === items.length && items.length > 0; all.indeterminate = picked > 0 && picked < items.length; }
  };
  useEffect(() => { syncSelection(); }, [items, selected]);

  const kickBatch = async (paths: string[], onProgress?: (done: number, total: number) => void) => {
    const failures: { name: string; message: string }[] = [];
    for (let i = 0; i < paths.length; i++) {
      onProgress?.(i + 1, paths.length);
      try { await apiV1(`/kick?path=${encodeURIComponent(paths[i])}`, { method: "POST" }); }
      catch (err) { failures.push({ name: paths[i], message: err instanceof Error ? err.message : String(err) }); }
    }
    return { ok: paths.length - failures.length, failures };
  };
  const bulkKick = async () => {
    if (!selected.size) return;
    if (!await overlays.confirm({ title: "批量断开", message: `断开所选 ${selected.size} 条流并关闭全部订阅？此操作不可撤销。`, confirmLabel: "全部断开", danger: true, level: "high" })) return;
    const targets = [...selected];
    const res = await kickBatch(targets, (done, all) => { const btn = document.querySelector<HTMLButtonElement>("[data-bulk-kick]"); if (btn) btn.textContent = `断开中 ${done}/${all}`; });
    setSelected(new Set());
    if (res.failures.length) overlays.bulkResult("批量断开结果", res.ok, res.failures, async (items) => {
      const retry = await kickBatch(items.map((i) => i.name));
      if (retry.failures.length) overlays.bulkResult("重试结果", retry.ok, retry.failures);
      else toast(`已补断 ${retry.ok} 条流`, "ok");
      bumpData(); void fetchWindow();
    });
    else toast(`已断开 ${res.ok} 条流`, "ok");
    bumpData(); void fetchWindow();
  };
  const exportAll = async () => {
    const collected: StreamView[] = [];
    let allTotal = Number.POSITIVE_INFINITY;
    while (collected.length < allTotal) {
      const qs = new URLSearchParams({ limit: "1000", offset: String(collected.length), sort: sortField, dir: String(sortDir) });
      if (q.trim()) qs.set("q", q.trim());
      if (status !== "all") qs.set("status", status);
      try { const payload = await apiV1<StreamsWindow>(`/streams?${qs}`);
        const batch = payload.items || [];
        allTotal = payload.total ?? batch.length;
        collected.push(...batch);
        if (!batch.length) break;
      } catch (err) { toast("导出失败：" + (err instanceof Error ? err.message : String(err)), "bad"); return; }
    }
    exportCsv(`streams-${today()}.csv`,
      ["path", "name", "publisher", "subscribers", "video_codec", "audio_codec", "accepted_frames", "dropped_frames", "hls", "dash", "dash_ll", "webrtc", "rtsp", "rtmp"],
      collected.map((s) => [s.path, s.name, s.publisher, s.subscribers, s.video?.codec || "", s.audio?.codec || "", s.accepted_frames, s.dropped_frames, s.hls_url, s.dash_url, s.dash_ll_url, s.webrtc_url, s.rtsp_url, s.rtmp_url]));
    toast(`已导出 ${collected.length} 条流`, "ok");
  };
  const togglePath = (path: string, on: boolean) => setSelected((prev) => { const next = new Set(prev); if (on) next.add(path); else next.delete(path); return next; });
  const toggleAll = (on: boolean) => setSelected((prev) => { const next = new Set(prev); for (const item of items) { if (on) next.add(item.path); else next.delete(item.path); } return next; });

  return <div className="stack">
    <div className="page-head"><div><h1>直播流</h1><p>实时发布状态、播放与流控制。{updated && <> · <span>{updated}</span></>}</p></div>
      <div className="actions"><Button data-live-export onClick={() => void exportAll()}>导出</Button>
      <Button variant="ghost" className={automatic ? "active" : ""} aria-pressed={automatic} onClick={() => setAutomatic(!automatic)}>自动刷新：{automatic ? "开" : "关"}</Button>
      <Button onClick={() => void fetchWindow()}>刷新</Button>
      {!readonly && <><Button variant="ghost" hidden={!selected.size} onClick={() => setSelected(new Set())}>清空选择</Button>
        <Button variant="danger" strong data-bulk-kick disabled={!selected.size} onClick={() => void bulkKick()}>{selected.size ? `断开所选 (${selected.size}${crossPage ? " · 含其他页" : ""})` : "断开所选"}</Button></>}</div></div>
    <div className="toolbar">
      <SearchBox attr="data-live-search" value={search} onChange={setSearch} label="搜索直播流" placeholder="搜索名称、路径或编码" />
      <Segmented items={[{ value: "all", label: "全部" }, { value: "live", label: "直播中" }, { value: "idle", label: "待机" }]} value={status} onChange={(v) => setDiscrete({ status: v === "all" ? null : v })} />
      <span className="meta" data-live-count>{total} 条 · {liveTotal} 直播中</span>
      <Button variant="ghost" data-live-reset hidden={!(q.trim() || status !== "all" || page > 1)} onClick={() => { setSearch(""); setSelected(new Set()); setDiscrete({ q: null, status: null, sort: null, dir: null, page: null }); }}>重置</Button>
    </div>
    <Panel>{items.length ? <div className="table-wrap" tabIndex={0} role="region" aria-label="数据表，可横向滚动"><table className="data live-table"><caption className="sr-only">共 {items.length} 条直播流</caption><thead><tr>
      <th className="select-col"><input type="checkbox" data-select-all aria-label="选择全部" onChange={(e) => toggleAll(e.target.checked)} /></th>
      <th><SortHeader field="name" label="流" sort={sort} onSort={onSort} /></th>
      <th><SortHeader field="status" label="状态" sort={sort} onSort={onSort} /></th><th>视频</th><th>音频</th>
      <th><SortHeader field="subscribers" label="订阅" sort={sort} onSort={onSort} /></th>
      <th><SortHeader field="frames" label="接收 / 丢弃" sort={sort} onSort={onSort} /></th><th><span className="sr-only">操作</span></th></tr></thead><tbody>
      {items.map((stream) => <tr key={stream.path} className={selected.has(stream.path) ? "selected" : ""} data-stream={stream.path}>
        <td className="select-col"><input type="checkbox" checked={selected.has(stream.path)} aria-label={`选择 ${stream.name}`} onChange={(e) => togglePath(stream.path, e.target.checked)} /></td>
        <td><button className="link-cell" data-action="detail" onClick={() => openDetail(stream, overlays, readonly, () => void fetchWindow())}>{stream.name}</button>
          <div className="cell-sub mono" title={stream.path}>{stream.path}</div></td>
        <td><span className={`badge${stream.publisher ? " ok" : stream.proxy ? " warn" : ""}`}>{stream.publisher ? "● 直播中" : stream.proxy ? "待拉流" : "待机"}</span></td><td><span className="badge codec">{stream.video?.codec || "—"}</span><div className="cell-sub">{resolution(stream.video)} {fps(stream.video)}</div></td>
        <td className="faint">{audioLabel(stream.audio)}</td><td className="mono">{num(stream.subscribers)}</td>
        <td className="mono"><span style={{ color: "var(--ok)" }}>{num(stream.accepted_frames)}</span> / <span style={{ color: "var(--bad)" }}>{num(stream.dropped_frames)}</span></td>
        <td><div className="row-actions"><Button variant="ghost" onClick={() => openDetail(stream, overlays, readonly, () => void fetchWindow())}>详情</Button>
          <Button disabled={!canPlay(stream)} onClick={() => playUrl(stream.hls_url, `${stream.name} · HLS`)}>HLS</Button>
          <Button variant="ghost" disabled={!canPlay(stream)} onClick={() => playUrl(stream.ll_hls_url, `${stream.name} · LL-HLS`)}>LL</Button>
          <Button variant="ghost" disabled={!canPlay(stream)} onClick={() => playUrl(stream.dash_url, `${stream.name} · DASH`, { dash: true })}>DASH</Button>
          <Button variant="ghost" disabled={!canPlay(stream)} onClick={() => playUrl(stream.webrtc_url, `${stream.name} · WebRTC`, { webrtc: true, iceServers: stream.ice_servers || [] })}>WebRTC</Button>
          {!readonly && <Button variant="danger" disabled={!canPlay(stream)} onClick={async () => {
            if (!await overlays.confirm({ title: "断开流", message: `断开 ${stream.path} 并关闭全部订阅？`, confirmLabel: "断开", danger: true })) return;
            try { await apiV1(`/kick?path=${encodeURIComponent(stream.path)}`, { method: "POST" }); toast("流已断开", "ok"); bumpData(); void fetchWindow(); }
            catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
          }}>断开</Button>}</div></td></tr>)}
    </tbody></table></div> : loaded ? <Empty title="没有匹配的流" hint="调整筛选条件或等待推流" /> : <div className="skeleton" style={{ height: 160 }} />}
      {items.length > 0 && <Pager page={page} pages={pages} range={total ? `${(page - 1) * PAGE_SIZE + 1}–${(page - 1) * PAGE_SIZE + items.length} / ${total}` : "0 条"}
        prevAttr="data-live-prev" nextAttr="data-live-next"
        onPrev={() => setDiscrete({ page: String(page - 1) })} onNext={() => setDiscrete({ page: String(page + 1) })} />}
    </Panel></div>;
}

function openDetail(stream: StreamView, overlays: ReturnType<typeof useOverlays>, readonly: boolean, reload: () => void) {
  overlays.drawer({ title: stream.name, description: stream.path, showSubmit: false,
    body: <DetailBody stream={stream} readonly={readonly} overlays={overlays} reload={reload} /> });
}

function DetailBody({ stream, readonly, overlays, reload }: {
  stream: StreamView; readonly: boolean; overlays: ReturnType<typeof useOverlays>;
  reload: () => void;
}) {
  const [live, setLive] = useState(stream);
  useEffect(() => {
    const onUpdate = (event: Event) => setLive((event as CustomEvent<StreamView>).detail);
    window.addEventListener("rtflow:stream-detail", onUpdate);
    return () => { window.removeEventListener("rtflow:stream-detail", onUpdate); document.dispatchEvent(new Event("rtflow:drawer-closed")); };
  }, []);
  const { toast } = useApp();
  const copy = (text: string) => void copyText(text).then(() => toast("地址已复制", "ok")).catch(() => toast("复制失败", "bad"));
  useEffect(() => {
    const timer = setInterval(async () => {
      if (document.hidden) return;
      try { const payload = await apiV1<StreamsWindow>(`/streams?path=${encodeURIComponent(stream.path)}&limit=1`);
        const found = (payload.items || []).find((s) => s.path === stream.path);
        if (found) setLive(found); else setLive((prev) => ({ ...prev, publisher: false }));
      } catch { /* keep last */ }
    }, 3000);
    return () => clearInterval(timer);
  }, [stream.path]);
  return <div className="stack">
    <DetailGrid items={[
      { label: "状态", value: live.publisher ? "发布中" : "待机" }, { label: "路径", value: live.path, mono: true },
      { label: "协议", value: (live.protocols || []).join(" · ") || "—" }, { label: "订阅连接", value: num(live.subscribers), mono: true },
      { label: "视频", value: `${live.video?.codec || "—"} · ${resolution(live.video)}` }, { label: "音频", value: audioLabel(live.audio) },
      { label: "接收帧", value: num(live.accepted_frames), mono: true }, { label: "丢弃帧", value: num(live.dropped_frames), mono: true },
      { label: "RTP 包", value: num(live.rtp_packets), mono: true }, { label: "RTP 流量", value: bytes(live.rtp_octets), mono: true },
    ]} />
    <section className="drawer-section"><h3>播放地址</h3>
      <Endpoint label="HLS" url={live.hls_url} onCopy={copy} /><Endpoint label="LL-HLS" url={live.ll_hls_url} onCopy={copy} />
      <Endpoint label="DASH" url={live.dash_url} onCopy={copy} /><Endpoint label="LL-DASH" url={live.dash_ll_url} onCopy={copy} />
      <Endpoint label="WebRTC" url={live.webrtc_url} onCopy={copy} /><Endpoint label="RTSP" url={live.rtsp_url} onCopy={copy} />
      <Endpoint label="RTMP" url={live.rtmp_url} onCopy={copy} /></section>
    <div className="actions">
      <Button disabled={!canPlay(live)} onClick={() => playUrl(live.hls_url, `${live.name} · HLS`)}>预览 HLS</Button>
      <Button disabled={!canPlay(live)} onClick={() => playUrl(live.dash_url, `${live.name} · DASH`, { dash: true })}>预览 DASH</Button>
      <Button disabled={!canPlay(live)} onClick={() => playUrl(live.webrtc_url, `${live.name} · WebRTC`, { webrtc: true, iceServers: live.ice_servers || [] })}>预览 WebRTC</Button>
      <Button variant="ghost" onClick={() => copy([live.hls_url, live.ll_hls_url, live.dash_url, live.dash_ll_url, live.webrtc_url, live.rtsp_url, live.rtmp_url].filter(Boolean).join("\n"))}>复制全部地址</Button>
      {!readonly && <Button variant="danger" disabled={!canPlay(live)} onClick={async () => {
        if (!await overlays.confirm({ title: "断开流", message: `断开 ${live.path} 并关闭全部订阅？`, confirmLabel: "断开", danger: true })) return;
        try { await apiV1(`/kick?path=${encodeURIComponent(live.path)}`, { method: "POST" }); overlays.closeTop(); reload(); }
        catch (err) { overlays.dialog({ title: "操作失败", body: <p className="note">{err instanceof Error ? err.message : String(err)}</p> }); }
      }}>断开此流</Button>}</div>
  </div>;
}
