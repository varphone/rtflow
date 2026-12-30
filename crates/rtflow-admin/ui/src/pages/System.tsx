import { useCallback, useEffect, useState } from "react";
import { apiV1 } from "../lib/api";
import { bytes, copyText, uptime } from "../lib/format";
import type { ConfigJsonView, ConfigView, ReloadReport, SchemaSection, StorageView, SystemView } from "../lib/types";
import { hasOpenLayers, useApp, useAutoRefresh } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { Button, KV, Panel, Segmented } from "../components/Primitives";

interface SchemaResponse { sections?: SchemaSection[]; }
const secretField = (name: string) => /password|secret|token/i.test(name);
const defaultText = (value: unknown) => value == null ? "—" : (typeof value === "string" ? value : JSON.stringify(value)).slice(0, 60);
const diagnosticText = (sys: SystemView, store: StorageView) => [
  `rtflow ${sys.version || ""}`, `time: ${new Date().toISOString()}`, `url: ${window.location.href}`,
  `uptime: ${uptime(sys.uptime_seconds)}`, `mounts: ${Number(sys.mounts || 0)}`,
  `schema: v${Number(store.schema_version || 0)}`, `database: ${bytes(store.bytes)}`,
  `features: ${(sys.features || []).join(", ")}`, `hls: ${sys.hls_prefix || "/hls"}`,
  `rtsp: ${sys.rtsp_base || "-"}`, `rtmp: ${sys.rtmp_base || "-"}`, `user-agent: ${navigator.userAgent}`,
].join("\n");

export default function SystemPage() {
  const { readonly, toast } = useApp();
  const overlays = useOverlays();
  const [sys, setSys] = useState<SystemView | null>(null);
  const [storage, setStorage] = useState<StorageView>({ schema_version: 0, bytes: 0 });
  const [schema, setSchema] = useState<SchemaSection[]>([]);
  const [configJson, setConfigJson] = useState<Record<string, unknown> | null>(null);
  const [view, setView] = useState<"form" | "toml">("toml");
  const [toml, setToml] = useState("");
  const [form, setForm] = useState<Record<string, Record<string, unknown>>>({});
  const [schemaSearch, setSchemaSearch] = useState("");
  const [report, setReport] = useState<ReloadReport | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [stale, setStale] = useState(false);
  const [startedAt] = useState(Date.now());
  const [baseUptime, setBaseUptime] = useState(0);

  const reloadReport = useCallback(async () => {
    try { setReport(await apiV1<ReloadReport>("/config/reloads")); } catch { /* placeholder */ }
  }, []);
  useEffect(() => {
    let active = true;
    (async () => {
      const settled = await Promise.allSettled([apiV1<SystemView>("/system"), apiV1<ConfigView>("/config"), apiV1<StorageView>("/storage"),
        apiV1<SchemaResponse>("/config/schema"), apiV1<ConfigJsonView>("/config-json")]);
      if (!active) return;
      if (settled[0].status !== "fulfilled") { toast("系统状态加载失败", "bad"); return; }
      const s = settled[0].value; setSys(s); setBaseUptime(Number(s.uptime_seconds || 0));
      if (settled[1].status === "fulfilled") setToml(settled[1].value.toml || "");
      else toast("服务配置加载失败，TOML 视图显示为空（请勿直接保存空配置）", "bad");
      if (settled[2].status === "fulfilled") setStorage(settled[2].value); else toast("存储信息加载失败", "bad");
      if (settled[3].status === "fulfilled") setSchema(settled[3].value.sections || []);
      if (settled[4].status === "fulfilled" && settled[4].value.config) {
        const json = settled[4].value.config; setConfigJson(json);
        const clone = JSON.parse(JSON.stringify(json)) as Record<string, Record<string, unknown>>;
        setForm(clone); setView("form");
      }
    })();
    void reloadReport();
    return () => { active = false; };
  }, [reloadReport, toast]);
  useAutoRefresh(async () => {
    try { const [s, st] = await Promise.all([apiV1<SystemView>("/system"), apiV1<StorageView>("/storage")]);
      setSys(s); setStorage(st); setBaseUptime(Number(s.uptime_seconds || 0)); setStale(false); }
    catch { setStale(true); }
  }, 15000, () => !hasOpenLayers());

  const save = async () => {
    setError("");
    let url = "/config"; let body: unknown = { toml };
    if (view === "form") {
      const out = JSON.parse(JSON.stringify(configJson || {})) as Record<string, Record<string, unknown>>;
      for (const [section, fields] of Object.entries(form)) {
        for (const [field, value] of Object.entries(fields)) {
          // Blanked secrets stay null (server restores them); genuine empty
          // strings must stay "" — null would fail String-typed fields.
          out[section] = out[section] || {}; out[section][field] = value;
        }
      }
      url = "/config-json"; body = out;
    } else {
      const lines = toml.split("\n").map((line, i) => line.includes("<redacted>") ? i + 1 : 0).filter(Boolean);
      if (lines.length) { setError(`配置仍含脱敏占位 {"<redacted>"}（行 ${lines.join("、")}），请补回真实值后再保存。`); toast("配置含脱敏字段，已阻止保存", "bad"); return; }
    }
    if (!await overlays.confirm({ title: "保存配置", message: "将写回 rtflow.toml 并触发热重载。监听、TLS、日志与鉴权等变更需重启后生效（结果见下方重载报告）。确认保存？", confirmLabel: "保存并重载" })) return;
    setBusy(true);
    try {
      const res = await apiV1<{ reload_signalled?: boolean }>(url, { method: "PUT", body });
      toast(res.reload_signalled ? "配置已保存并已触发重载" : "配置已保存；当前平台需手动重启或发送 SIGHUP", "ok");
      const before = report?.finished_at_unix_ms || 0;
      let reportSeen = false;
      for (let i = 0; i < 10; i++) {
        await new Promise((r) => setTimeout(r, 600));
        try { const next = await apiV1<ReloadReport>("/config/reloads"); setReport(next);
          if (next.finished_at_unix_ms > before) {
            reportSeen = true;
            toast(next.error ? `重载失败：${next.error}` : `重载完成：已生效 ${(next.applied || []).length} 项${(next.restart_required || []).length ? `，${next.restart_required.length} 项需重启` : ""}`, next.error ? "bad" : "ok"); break; }
        } catch { /* retry */ }
      }
      if (!reportSeen) toast("配置已保存，暂未收到重载报告，请稍后刷新页面查看", "");
      const fresh = await apiV1<ConfigJsonView>("/config-json").catch(() => null);
      if (fresh?.config) { setConfigJson(fresh.config); setForm(JSON.parse(JSON.stringify(fresh.config))); }
    } catch (err) { setError("保存失败：" + (err instanceof Error ? err.message : String(err))); toast("保存失败", "bad"); }
    finally { setBusy(false); }
  };

  if (!sys) return <div className="skeleton" style={{ height: 160 }} />;
  const backupFile = `rtflow-backup-${new Date().toISOString().slice(0, 10)}.db`;
  const backupCommand = `rtflow-server --db-backup ${backupFile}`;
  const verifyCommand = `sqlite3 ${backupFile} "PRAGMA integrity_check;"`;
  const diag = diagnosticText(sys, storage);
  const download = (text: string, name: string, type: string) => {
    const url = URL.createObjectURL(new Blob([text], { type }));
    const link = document.createElement("a"); link.href = url; link.download = name;
    document.body.appendChild(link); link.click(); link.remove(); URL.revokeObjectURL(url);
  };
  const featureInfo: Record<string, [string, string]> = { admin: ["管理控制台", "内置管理 API 与 SPA 控制台"], hls: ["HLS", "HLS / LL-HLS 切片与播放"],
    "http-flv": ["HTTP-FLV", "HTTP-FLV 低延迟播放"], webrtc: ["WebRTC", "WebRTC 播放输出"], dash: ["DASH", "MPEG-DASH 播放"],
    rtsp: ["RTSP", "RTSP 推流/拉流"], rtmp: ["RTMP", "RTMP 推流/播放"], srt: ["SRT", "SRT 推流/拉流"], record: ["录制", "录制为 VOD"] };
  return <div className="stack">
    <div className="page-head"><div><h1>系统</h1><p>服务配置可编辑并热重载，存储诊断只读。</p></div>
      <div className="actions"><Button onClick={() => void copyText(diag).then(() => toast("诊断信息已复制", "ok")).catch(() => toast("复制失败", "bad"))}>复制诊断信息</Button>
        <Button onClick={() => { download(diag, `rtflow-diagnostic-${new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19)}.txt`, "text/plain;charset=utf-8"); toast("诊断信息已下载", "ok"); }}>下载诊断</Button></div></div>
    <div className="two-col">
      <Panel title="服务配置" sub={`TOML · 可编辑${schema.length ? ` · ${schema.length} 段` : ""}`}
        actions={<><Segmented items={[{ value: "form", label: "表单" }, { value: "toml", label: "TOML 源码" }]} value={view} onChange={setView} />
          {view === "toml" && <><Button variant="ghost" onClick={() => void copyText(toml)}>复制</Button><Button variant="ghost" onClick={() => download(toml, "rtflow.toml", "text/plain;charset=utf-8")}>下载</Button></>}
          {!readonly && <Button disabled={busy} onClick={() => void save()}>保存并重载</Button>}</>}>
        <div className="panel-body"><p className="note">编辑后点「保存并重载」写回 <code>rtflow.toml</code> 并触发 SIGHUP（路径/录制/点播目录等热生效；监听、TLS、日志与鉴权变更需重启，见重载报告）。脱敏字段（{"<redacted>"}）保存前需补回真实值。</p>
          {error && <div className="form-error" role="alert">{error}</div>}
          {view === "form" ? <div className="stack">{schema.map((section) => {
            const values = form[section.name]; if (!values || typeof values !== "object") return null;
            return <div className="form-section" key={section.name}><h3>{section.name}</h3><div className="field-row">{(section.fields || []).map((field) => {
              const val = values[field.name];
              return <div className="field" key={field.name}><label htmlFor={`cfg-${section.name}-${field.name}`}>{field.name}</label>
                {typeof val === "boolean" ? <input id={`cfg-${section.name}-${field.name}`} type="checkbox" disabled={readonly} checked={val} onChange={(e) => setForm((p) => ({ ...p, [section.name]: { ...p[section.name], [field.name]: e.target.checked } }))} />
                : typeof val === "number" ? <input id={`cfg-${section.name}-${field.name}`} className="input" type="number" step="any" disabled={readonly} value={val} onChange={(e) => setForm((p) => ({ ...p, [section.name]: { ...p[section.name], [field.name]: Number(e.target.value) } }))} />
                : typeof val === "string" ? <input id={`cfg-${section.name}-${field.name}`} className="input" type={secretField(field.name) ? "password" : "text"} disabled={readonly} value={val} onChange={(e) => setForm((p) => ({ ...p, [section.name]: { ...p[section.name], [field.name]: e.target.value } }))} />
                : val == null ? <input id={`cfg-${section.name}-${field.name}`} className="input" type={secretField(field.name) ? "password" : "text"} disabled={readonly} value="" placeholder={secretField(field.name) ? "留空保持当前值" : "（空）"} onChange={(e) => setForm((p) => ({ ...p, [section.name]: { ...p[section.name], [field.name]: e.target.value || null } }))} />
                : <textarea id={`cfg-${section.name}-${field.name}`} className="input" rows={3} disabled={readonly} defaultValue={JSON.stringify(val)} onBlur={(e) => { try { setForm((p) => ({ ...p, [section.name]: { ...p[section.name], [field.name]: JSON.parse(e.target.value) } })); } catch { setError(`字段 ${section.name}.${field.name} 不是合法 JSON，保留原值`); } }} />}
              </div>; })}</div></div>; })}</div>
            : <textarea id="config-toml" className="code" style={{ width: "100%", height: 420, boxSizing: "border-box" }} spellCheck={false} disabled={readonly} value={toml} onChange={(e) => setToml(e.target.value)} />}
          <div className="note" data-reload-report>{report ? `最近重载（${report.finished_at_unix_ms ? new Date(report.finished_at_unix_ms).toLocaleString() : "尚未发生"}）：已生效 ${(report.applied || []).length} 项${(report.restart_required || []).length ? `，需重启 ${report.restart_required.length} 项（${report.restart_required.join("、")}）` : ""}${report.error ? `；重载错误：${report.error}` : ""}` : "最近重载：读取中…"}</div>
        </div></Panel>
      <div className="stack"><Panel title="运行"><div className="panel-body"><KV items={[
        ["版本", <span className="mono">{sys.version || "—"}</span>], ["运行时长", uptime(baseUptime + (Date.now() - startedAt) / 1000)],
        ["在线流", <span className="mono">{sys.mounts || 0}</span>], ["控制台路径", <span className="mono">{sys.base_path || "/admin"}</span>],
        ["HLS 前缀", <span className="mono">{sys.hls_prefix || "/hls"}</span>],
        ["RTSP 基地址", <span className="mono">{sys.rtsp_base || "—"}</span>], ["RTMP 基地址", <span className="mono">{sys.rtmp_base || "—"}</span>],
      ]} /></div></Panel>
      <Panel title="存储"><div className="panel-body"><KV items={[
        ["Schema", <span className="mono">v{storage.schema_version || 0}</span>], ["数据库大小", <span className="mono">{bytes(storage.bytes)}</span>],
        ["备份", <span className="mono">{backupCommand}</span>], ["校验", <span className="mono">{verifyCommand}</span>],
      ]} />{stale && <p className="note">状态更新失败，以下显示的是上次成功获取的数据。</p>}
        <div className="actions" style={{ marginTop: 10 }}><Button variant="ghost" onClick={() => void copyText(backupCommand)}>复制备份命令</Button>
          <Button variant="ghost" onClick={() => void copyText(verifyCommand)}>复制校验命令</Button></div>
        <p className="note" style={{ margin: "10px 0 0" }}>备份包含路径、密钥、代理、SRT 与录制索引，不包含录制媒体文件；建议在低峰期执行。</p></div></Panel>
      <Panel title="构建特性"><div className="panel-body"><div className="feature-list">{(sys.features || []).map((f) => {
        const [label, description] = featureInfo[f] || [f, f]; return <span className="badge" title={description} key={f}>{label}</span>; })}</div></div></Panel></div></div>
    <Panel title="配置结构" sub="字段与默认值（只读参考）" actions={<input className="input" type="search" value={schemaSearch} onChange={(e) => setSchemaSearch(e.target.value)} aria-label="搜索配置字段" placeholder="搜索字段或配置段" style={{ width: 220 }} />}>
      <div className="panel-body" tabIndex={0} role="region" aria-label="配置结构字段列表，可滚动区域" style={{ maxHeight: 420, overflow: "auto" }}>{schema.map((section) => {
        const fields = (section.fields || []).filter((f) => !schemaSearch || `${section.name}.${f.name}`.toLowerCase().includes(schemaSearch.toLowerCase()));
        return fields.length ? <div key={section.name}><h3>{section.name}</h3><KV items={fields.map((f) => [`${section.name}.${f.name}`, <span className="mono">{defaultText(f.default)}</span>])} /></div> : null; })}</div></Panel>
    <Panel title="安全"><div className="panel-body"><div className="security-grid">
      <div><span>会话 Cookie</span><b className="badge ok">HttpOnly · SameSite=Strict</b></div>
      <div><span>CSRF</span><b className="badge ok">写操作校验</b></div>
      <div><span>控制台模式</span><b className={`badge${sys.readonly ? "" : " ok"}`}>{sys.readonly ? "只读" : "可写"}</b></div>
      <div><span>传输</span><b className="badge warn">建议 HTTPS 反向代理</b></div></div>
      <p className="note" style={{ margin: "12px 0 0" }}>生产环境建议启用 HTTPS，并设置 <code>secure_cookies</code>；管理员密码与 TLS 证书仅通过 <code>rtflow.toml</code> 修改。</p></div></Panel>
  </div>;
}
