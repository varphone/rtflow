import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { apiV1 } from "../lib/api";
import { copyText, dateTime, exportCsv, isoTime, today } from "../lib/format";
import type { KeyStatus } from "../lib/types";
import { useApp } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { openKeyDrawer } from "../forms/KeyForm";
import { Button, DetailGrid, Empty, SearchBox, Segmented, SortHeader } from "../components/Primitives";

const STATES = ["valid", "soon", "expired", "revoked"];
const isExpired = (k: KeyStatus) => Boolean(k.expires_at && k.expires_at * 1000 < Date.now());
function keyState(k: KeyStatus): string {
  if (!k.enabled) return "revoked";
  if (isExpired(k)) return "expired";
  const remaining = Number(k.expires_at || 0) * 1000 - Date.now();
  return k.expires_at && remaining < 24 * 3600 * 1000 ? "soon" : "valid";
}
function keyBadge(k: KeyStatus) {
  const state = keyState(k);
  const cls = state === "revoked" || state === "expired" ? "bad" : state === "soon" ? "warn" : "ok";
  const label = state === "revoked" ? "已吊销" : state === "expired" ? "已过期" : state === "soon" ? "即将过期" : "有效";
  return <span className={`badge ${cls}`}>{label}</span>;
}

export default function KeysPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [params, setParams] = useSearchParams();
  const q = params.get("q") || "";
  const stateFilter = STATES.includes(params.get("state") || "") ? params.get("state") || "all" : "all";
  const sortField = ["kid", "name", "expires_at"].includes(params.get("sort") || "") ? params.get("sort") || "expires_at" : "expires_at";
  const sortDir = params.get("dir") === "-1" ? -1 : 1;
  const [search, setSearch] = useState(q);
  const [all, setAll] = useState<KeyStatus[]>([]);

  const reload = () => apiV1<KeyStatus[]>("/keys").then(setAll).catch((e) => toast(e.message, "bad"));
  useEffect(() => { void reload(); }, []);
  useEffect(() => { setSearch(q); }, [q]);
  useEffect(() => { if (!readonly && params.get("new") === "1") {
    const next = new URLSearchParams(params); next.delete("new"); setParams(next, { replace: true });
    openKeyDrawer(null, () => { bumpData(); void reload(); }); }
  }, []);
  const write = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params);
    for (const [k, v] of Object.entries(patch)) { if (v) next.set(k, v); else next.delete(k); }
    setParams(next, { replace: patch.q !== undefined });
  };
  useEffect(() => { if (search === q) return; const t = setTimeout(() => write({ q: search.trim() || null }), 200); return () => clearTimeout(t); }, [search, q]);

  const visible = useMemo(() => {
    const needle = q.trim().toLowerCase();
    return all.filter((k) => (!needle || k.name.toLowerCase().includes(needle) || k.kid.toLowerCase().includes(needle)) && (stateFilter === "all" || keyState(k) === stateFilter))
      .sort((a, b) => {
        const val = (k: KeyStatus) => sortField === "name" ? k.name.toLowerCase() : sortField === "kid" ? k.kid : Number(k.expires_at || Number.MAX_SAFE_INTEGER);
        const x = val(a), y = val(b); return (x < y ? -1 : x > y ? 1 : 0) * sortDir;
      });
  }, [all, q, stateFilter, sortField, sortDir]);
  const issue = () => openKeyDrawer(null, () => { bumpData(); void reload(); });
  const revoke = async (item: KeyStatus) => {
    if (!await overlays.confirm({ title: "吊销密钥", message: `吊销 ${item.kid}？此操作不可撤销。`, confirmLabel: "吊销", danger: true, requireText: item.kid })) return;
    try { await apiV1(`/keys/${encodeURIComponent(item.kid)}`, { method: "DELETE" }); toast("密钥已吊销", "ok"); bumpData(); void reload(); }
    catch (err) { toast(err instanceof Error ? err.message : String(err), "bad"); }
  };

  return <div className="stack">
    <div className="page-head"><div><h1>推流密钥</h1><p>签发一次性 secret，可限定角色、协议与路径。</p></div>
      <div className="actions"><Button data-action="export" onClick={() => {
        exportCsv(`keys-${today()}.csv`, ["kid", "name", "roles", "protocols", "paths", "max_connections", "created_at", "expires_at", "status"],
          visible.map((k) => [k.kid, k.name, (k.roles || []).join(" "), (k.protocols || []).join(" "), (k.paths || []).join(" "), k.max_connections, isoTime(k.created_at), isoTime(k.expires_at), keyState(k)]));
        toast(`已导出 ${visible.length} 条密钥`, "ok"); }}>导出</Button>
      {!readonly && <Button variant="primary" data-action="issue" onClick={issue}>签发密钥</Button>}
      <Button onClick={() => void reload()}>刷新</Button></div></div>
    <div className="toolbar"><SearchBox attr="data-key-search" value={search} onChange={setSearch} label="搜索推流密钥" placeholder="搜索 Key ID 或名称" />
      <Segmented items={[{ value: "all", label: "全部" }, ...STATES.map((s) => ({ value: s, label: ({ valid: "有效", soon: "将过期", expired: "过期", revoked: "吊销" } as Record<string, string>)[s] }))]} value={stateFilter}
        onChange={(v) => write({ state: v === "all" ? null : v })} />
      <span className="meta">{visible.length} 条 · {visible.filter((k) => keyState(k) === "valid").length} 有效</span>
      <Button variant="ghost" data-key-reset hidden={!(q.trim() || stateFilter !== "all")} onClick={() => { setSearch(""); write({ q: null, state: null, sort: null, dir: null }); }}>重置</Button></div>
    <section className="panel">{visible.length ? <div className="table-wrap" tabIndex={0} role="region" aria-label="数据表，可横向滚动"><table className="data keys-table">
      <caption className="sr-only">共 {visible.length} 条推流密钥</caption><thead><tr>
      <th><SortHeader field="kid" label="Key ID" sort={{ field: sortField, dir: sortDir }} onSort={(f) => write({ sort: f, dir: sortField === f && sortDir > 0 ? "-1" : null })} /></th>
      <th><SortHeader field="name" label="名称" sort={{ field: sortField, dir: sortDir }} onSort={(f) => write({ sort: f, dir: sortField === f && sortDir > 0 ? "-1" : null })} /></th>
      <th>角色</th><th>协议</th><th>路径范围</th>
      <th><SortHeader field="expires_at" label="过期" sort={{ field: sortField, dir: sortDir }} onSort={(f) => write({ sort: f, dir: sortField === f && sortDir > 0 ? "-1" : null })} /></th>
      <th>状态</th><th><span className="sr-only">操作</span></th></tr></thead><tbody>
      {visible.map((item) => <tr key={item.kid}><td><button className="link-cell mono" title={item.kid} onClick={() => openDetail(item, overlays, readonly, () => void reload())}>{item.kid}</button></td>
        <td title={item.name}>{item.name}</td><td>{(item.roles || []).join(", ")}</td><td>{(item.protocols || []).join(", ") || "全部"}</td>
        <td className="mono" title={(item.paths || []).join(", ") || "全部"}>{(item.paths || []).join(", ") || "全部"}</td>
        <td>{dateTime(item.expires_at)}</td><td>{keyBadge(item)}</td>
        <td><div className="row-actions"><Button variant="ghost" onClick={() => void copyText(item.kid).then(() => toast("Key ID 已复制", "ok")).catch(() => toast("复制失败", "bad"))}>复制</Button>
          {!readonly && <Button variant="danger" strong disabled={!item.enabled} onClick={() => void revoke(item)}>吊销</Button>}</div></td></tr>)}
    </tbody></table></div> : <Empty title={readonly ? "当前为只读模式" : "暂未签发密钥"} hint="点击“签发密钥”创建第一条" action={!readonly ? <Button onClick={issue}>签发密钥</Button> : undefined} />}</section>
  </div>;
}

function openDetail(item: KeyStatus, overlays: ReturnType<typeof useOverlays>, readonly: boolean, reload: () => void) {
  overlays.drawer({ title: item.name || item.kid, description: "推流密钥元数据；secret 仅在签发时显示一次。", showSubmit: false,
    body: <div className="stack"><DetailGrid items={[
      { label: "状态", value: keyBadge(item) }, { label: "Key ID", value: item.kid, mono: true },
      { label: "角色", value: (item.roles || []).join(", ") || "—" }, { label: "协议", value: (item.protocols || []).join(", ") || "全部" },
      { label: "路径范围", value: (item.paths || []).join(", ") || "全部", mono: true }, { label: "最大连接", value: item.max_connections || "∞" },
      { label: "创建", value: dateTime(item.created_at) }, { label: "过期", value: dateTime(item.expires_at) }]} />
      <div className="actions"><Button variant="ghost" onClick={() => void copyText(item.kid)}>复制 Key ID</Button>
        <Button variant="ghost" disabled={readonly} onClick={async () => {
          if (!await overlays.confirm({ title: "重新签发", message: `重新签发将创建一条新密钥，旧密钥 ${item.kid} 在到期前仍保持有效（不会自动吊销）。`, confirmLabel: "继续签发" })) return;
          overlays.closeTop(); openKeyDrawer(item, reload); }}>重新签发</Button>
        <Button variant="danger" strong disabled={!item.enabled || readonly} onClick={async () => {
          if (!await overlays.confirm({ title: "吊销密钥", message: `吊销 ${item.kid}？此操作不可撤销。`, confirmLabel: "吊销", danger: true, requireText: item.kid })) return;
          try { await apiV1(`/keys/${encodeURIComponent(item.kid)}`, { method: "DELETE" }); overlays.closeTop(); reload(); } catch (err) { toastError(overlays, err); } }}>吊销</Button></div>
    </div> });
}

function toastError(overlays: ReturnType<typeof useOverlays>, err: unknown) {
  overlays.dialog({ title: "操作失败", body: <p className="note">{err instanceof Error ? err.message : String(err)}</p> });
}
