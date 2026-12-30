import { useState } from "react";
import { copyText } from "../lib/format";
import { useApp } from "../store/AppContext";
import { getOverlays, useOverlays } from "./Overlays";
import { Button } from "./Primitives";

export interface SavedView { name: string; hash: string; route?: string; ts: number; }

export function savedViews(): SavedView[] {
  try { const parsed = JSON.parse(localStorage.getItem("rtflow-views") || "[]"); return Array.isArray(parsed) ? parsed : []; }
  catch { return []; }
}

function parseImported(parsed: unknown): SavedView[] {
  if (!Array.isArray(parsed)) throw new Error("format");
  const clean = parsed
    .filter((v): v is Record<string, unknown> => Boolean(v) && typeof v === "object")
    .filter((v) => typeof v.name === "string" && v.name.trim() && typeof v.hash === "string" && String(v.hash).startsWith("#/"))
    .map((v) => ({ name: String(v.name).trim().slice(0, 40), hash: String(v.hash), ts: Number(v.ts) || Date.now() }))
    .filter((v, i, list) => list.findIndex((item) => item.name === v.name) === i)
    .slice(0, 12);
  if (!clean.length) throw new Error("empty");
  return clean;
}

export function saveCurrentView(route: string, validRoutes: Set<string>) {
  const hash = location.hash || `#/${route}`;
  const suggested = `${validRoutes.has(route) ? (ROUTE_LABELS[route] || route) : route} 视图`;
  const { dialog } = getOverlays();
  dialog({ title: "保存当前视图", footer: null, body: <SaveViewBody hash={hash} suggested={suggested} /> });
}

const ROUTE_LABELS: Record<string, string> = {
  overview: "概览", live: "直播流", vod: "点播", "config/paths": "路径", "config/keys": "推流密钥",
  "config/proxies": "RTSP 拉流", "config/srt": "SRT", "config/recordings": "录制",
  testing: "测试体验", system: "系统", audit: "审计日志", ha: "高可用集群",
};

function SaveViewBody({ hash, suggested }: { hash: string; suggested: string }) {
  const { toast } = useApp();
  const { closeTop } = useOverlays();
  const [name, setName] = useState(suggested);
  const save = () => {
    const trimmed = name.trim();
    if (!trimmed) { toast("请输入视图名称", "bad"); return; }
    const views = savedViews().filter((view) => view.name !== trimmed);
    views.unshift({ name: trimmed, hash, route: location.hash.replace(/^#\/?/, "").split("?")[0], ts: Date.now() });
    localStorage.setItem("rtflow-views", JSON.stringify(views.slice(0, 12)));
    closeTop(); toast(`视图“${trimmed}”已保存`, "ok");
  };
  return <div className="stack">
    <div className="field"><label htmlFor="view-name">视图名称</label>
      <input className="input" id="view-name" maxLength={40} autoFocus value={name} onChange={(e) => setName(e.target.value)}
        onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); save(); } }} /></div>
    <div className="note">保存当前页面与筛选条件：<span className="mono">{hash}</span></div>
    <div className="modal-foot" style={{ padding: 0, border: 0 }}><Button size="medium" onClick={closeTop}>取消</Button><Button variant="primary" size="medium" onClick={save}>保存</Button></div>
  </div>;
}

export function manageViews(validRoutes: Set<string>) {
  const { dialog, closeTop } = getOverlays();
  closeTop();
  dialog({ title: "保存的视图", footer: null, body: <ViewsBody validRoutes={validRoutes} /> });
}

function ViewsBody({ validRoutes }: { validRoutes: Set<string> }) {
  const { toast } = useApp();
  const { dialog, closeTop, confirm } = useOverlays();
  const [views, setViews] = useState<SavedView[]>(savedViews);
  const commit = (next: SavedView[]) => { localStorage.setItem("rtflow-views", JSON.stringify(next)); setViews(next); };
  const importFile = () => {
    const input = document.createElement("input");
    input.type = "file"; input.accept = "application/json,.json"; input.hidden = true;
    input.onchange = async () => {
      const file = input.files?.[0]; input.remove(); if (!file) return;
      if (file.size > 256 * 1024) { toast("导入失败：文件超过 256 KB", "bad"); return; }
      try {
        const clean = parseImported(JSON.parse(await file.text())).filter((v) => validRoutes.has(v.hash.replace(/^#\//, "").split("?")[0]));
        if (!clean.length) throw new Error("empty");
        const merged = [...clean, ...savedViews().filter((v) => !clean.some((c) => c.name === v.name))].slice(0, 12);
        commit(merged); toast(`已导入 ${clean.length} 个视图`, "ok");
      } catch { toast("导入失败：文件格式不正确", "bad"); }
    };
    document.body.appendChild(input); input.click();
  };
  const exportFile = () => {
    if (!views.length) { toast("还没有可导出的视图", "bad"); return; }
    const url = URL.createObjectURL(new Blob([JSON.stringify(views, null, 2)], { type: "application/json" }));
    const link = document.createElement("a"); link.href = url; link.download = `rtflow-views-${new Date().toISOString().slice(0, 10)}.json`;
    document.body.appendChild(link); link.click(); link.remove(); setTimeout(() => URL.revokeObjectURL(url), 1000);
    toast("视图已导出", "ok");
  };
  const rename = (index: number) => {
    const current = views[index]; if (!current) return;
    closeTop();
    dialog({ title: "重命名视图", footer: null, body: <RenameBody current={current} index={index} /> });
  };
  return <div className="stack">
    {views.length ? <div className="view-list">{views.map((view, index) => <div className="view-row" key={`${view.name}-${index}`}>
      <div><button className="link-cell" onClick={() => { closeTop(); location.hash = view.hash; }}>{view.name}</button>
        <button className="cell-sub mono view-hash" onClick={() => void copyText(`${location.origin}${location.pathname}${view.hash}`).then(() => toast("视图链接已复制", "ok")).catch(() => toast("复制失败", "bad"))}>{view.hash}</button></div>
      <div className="row-actions">
        <Button variant="ghost" size="small" disabled={index === 0} aria-label="上移" onClick={() => { const next = [...views]; [next[index - 1], next[index]] = [next[index], next[index - 1]]; commit(next); }}>↑</Button>
        <Button variant="ghost" size="small" disabled={index === views.length - 1} aria-label="下移" onClick={() => { const next = [...views]; [next[index + 1], next[index]] = [next[index], next[index + 1]]; commit(next); }}>↓</Button>
        <Button variant="ghost" size="small" onClick={() => rename(index)}>重命名</Button>
        <Button variant="danger" size="small" strong onClick={() => { commit(views.filter((_, i) => i !== index)); toast("视图已删除", "ok"); }}>删除</Button>
      </div></div>)}</div> : <div className="note">还没有保存的视图。在命令面板中选择“保存当前视图”。</div>}
    <div className="modal-foot" style={{ padding: 0, border: 0 }}>
      <Button variant="ghost" size="medium" onClick={importFile}>导入</Button>{views.length > 0 && <><Button variant="ghost" size="medium" onClick={exportFile}>导出</Button>
        <Button variant="ghostDanger" size="small" onClick={async () => { if (await confirm({ title: "清空视图", message: "删除全部保存的视图？", confirmLabel: "清空", danger: true })) { localStorage.removeItem("rtflow-views"); setViews([]); toast("视图已清空", "ok"); } }}>清空全部</Button></>}
      <Button size="medium" onClick={closeTop}>关闭</Button></div>
  </div>;
}

function RenameBody({ current, index }: { current: SavedView; index: number }) {
  const { toast } = useApp();
  const { closeTop } = useOverlays();
  const [name, setName] = useState(current.name);
  const save = () => {
    const trimmed = name.trim();
    if (!trimmed) { toast("请输入视图名称", "bad"); return; }
    const next = savedViews();
    if (next.some((view, i) => i !== index && view.name === trimmed)) { toast("视图名称已存在", "bad"); return; }
    if (next[index]) next[index] = { ...next[index], name: trimmed };
    localStorage.setItem("rtflow-views", JSON.stringify(next));
    closeTop(); toast("视图已重命名", "ok");
  };
  return <div className="stack"><div className="field"><label htmlFor="view-rename">视图名称</label>
    <input className="input" id="view-rename" maxLength={40} autoFocus value={name} onChange={(e) => setName(e.target.value)}
      onKeyDown={(e) => { if (e.key === "Enter") { e.preventDefault(); save(); } }} /></div>
    <div className="modal-foot" style={{ padding: 0, border: 0 }}><Button size="medium" onClick={closeTop}>取消</Button><Button variant="primary" size="medium" onClick={save}>保存</Button></div></div>;
}
