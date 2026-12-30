import { useEffect, useState } from "react";
import { apiV1 } from "../lib/api";
import type { ProxyMount, ProxySchedule, UpstreamEndpoint } from "../lib/types";
import { uniqueName } from "../lib/format";
import { getOverlays } from "../components/Overlays";
import { Button, CheckLine, Field, TextInput } from "../components/Primitives";

const DAYS: [string, string][] = [["mon","周一"],["tue","周二"],["wed","周三"],["thu","周四"],["fri","周五"],["sat","周六"],["sun","周日"]];
const NEW_OUTPUTS = { read: true, hls: true, dash: false, flv: true, webrtc: false, record: false, max_readers: 0 };

interface FormUpstream { url: string; transport: string; username: string; password: string; clearPassword: boolean; reqTimeout: string; idleTimeout: string; }
interface ProxyValues { path: string; mode: string; idleGrace: string; descriptionRefresh: string; enabled: boolean; manageOutputs: boolean;
  out: { read: boolean; hls: boolean; dash: boolean; flv: boolean; webrtc: boolean; record: boolean; max_readers: number };
  scheduleOn: boolean; days: string[]; start: string; end: string; upstreams: FormUpstream[]; hasPasswords: boolean[]; }

function humantimeSeconds(value?: string): string {
  if (!value) return "";
  const m = /^(\d+(?:\.\d+)?)(ms|s|m|h)$/.exec(value.trim());
  if (!m) return "";
  const mult = m[2] === "ms" ? 0.001 : m[2] === "s" ? 1 : m[2] === "m" ? 60 : 3600;
  return String(Number(m[1]) * mult);
}

function initialUpstreams(items: UpstreamEndpoint[] | undefined, showPassword: boolean): FormUpstream[] {
  const list = items && items.length ? items : [{ url: "", transport: "tcp" }];
  return list.map((u) => ({
    url: u.url || "", transport: u.transport || "tcp", username: u.username || "",
    password: showPassword ? (u.password || "") : "", clearPassword: false,
    reqTimeout: u.request_timeout_ms ? String(u.request_timeout_ms / 1000) : humantimeSeconds(u.request_timeout),
    idleTimeout: u.media_idle_timeout_ms ? String(u.media_idle_timeout_ms / 1000) : humantimeSeconds(u.media_idle_timeout),
  }));
}

export function openProxyDrawer(existing: (Partial<ProxyMount> & { path: string }) | null, onSaved: () => void, options: { clone?: boolean; taken?: string[]; draft?: ProxyMount } = {}) {
  const { drawer } = getOverlays();
  const clone = options.clone === true && Boolean(existing);
  const editing = Boolean(existing) && !clone;
  const source = existing || options.draft || null;
  const mount = clone && source ? { ...source, path: uniqueName(`${source.path}-copy`, options.taken || []) } : source;
  const managed = editing ? Boolean(existing?.managed) : true;
  const schedule = mount?.schedule || null;
  const values: ProxyValues = {
    path: mount?.path || "", mode: mount?.mode || "on-demand",
    idleGrace: mount?.idle_grace_ms ? `${mount.idle_grace_ms / 1000}s` : "",
    descriptionRefresh: mount?.description_refresh_ms ? `${mount.description_refresh_ms / 1000}s` : "",
    enabled: mount?.enabled !== false, manageOutputs: managed,
    out: { ...NEW_OUTPUTS, ...(mount?.outputs || {}) },
    scheduleOn: Boolean(schedule), days: schedule?.days || DAYS.map(([v]) => v),
    start: schedule?.start || "08:00", end: schedule?.end || "18:00",
    upstreams: initialUpstreams(mount?.upstreams, !existing && Boolean(options.draft)),
    hasPasswords: (mount?.upstreams || []).map((u) => Boolean(u.password)),
  };
  const passwordHint = editing ? "留空保持不变（URL 变更时旧密码无法自动匹配）" : clone ? "克隆不会复制原密码，请重新填写" : "";
  const originalUrls = (mount?.upstreams || []).map((u) => u.url || "");

  drawer({
    title: clone ? "复制 RTSP 拉流" : editing ? "编辑 RTSP 拉流" : "新增 RTSP 拉流",
    description: clone ? "复制上游、模式与输出；路径不能与现有拉流源重复。" : "主动拉取第三方 RTSP 设备；密码只写不读。",
    submitLabel: editing ? "保存修改" : clone ? "创建副本" : "创建拉流",
    body: <ProxyFormFields values={values} editing={editing} managed={managed} passwordHint={passwordHint} originalUrls={originalUrls} />,
    onSubmit: async (_data, { close }) => {
      const bodyUpstreams = values.upstreams.map((u) => {
        const entry: UpstreamEndpoint = {
          url: u.url, transport: u.transport,
          username: u.clearPassword ? null : (u.username || null),
          password: u.clearPassword ? "" : (u.password || null),
        };
        const req = Number.parseFloat(u.reqTimeout);
        if (Number.isFinite(req) && req > 0) entry.request_timeout = `${Math.round(req * 1000)}ms`;
        const idle = Number.parseFloat(u.idleTimeout);
        if (Number.isFinite(idle) && idle > 0) entry.media_idle_timeout = `${Math.round(idle * 1000)}ms`;
        return entry;
      });
      const body: Record<string, unknown> = { path: editing && mount ? mount.path : values.path, enabled: values.enabled, mode: values.mode,
        idle_grace: values.idleGrace || null, upstreams: bodyUpstreams };
      if (values.descriptionRefresh) body.description_refresh = values.descriptionRefresh;
      if (values.manageOutputs) body.outputs = values.out;
      if (values.scheduleOn) {
        if (!values.days.length) throw new Error("定时拉流至少选择一天");
        if (values.start === values.end) throw new Error("定时窗口的开始与结束不能相同");
        body.schedule = { days: values.days, start: values.start, end: values.end } as ProxySchedule;
      } else body.schedule = null;
      await apiV1("/proxies", { method: editing ? "PATCH" : "POST", body,
        headers: editing && mount?.revision ? { "If-Match": String(mount.revision) } : {} });
      close(); onSaved();
    },
  });
}

function ProxyFormFields({ values, editing, managed, passwordHint, originalUrls }: {
  values: ProxyValues; editing: boolean; managed: boolean; passwordHint: string; originalUrls: string[];
}) {
  const [v, setV] = useState<ProxyValues>({ ...values, out: { ...values.out }, upstreams: values.upstreams.map((u) => ({ ...u })), days: [...values.days] });
  useEffect(() => { Object.assign(values, v); }, [v, values]);
  const set = <K extends keyof ProxyValues>(key: K, value: ProxyValues[K]) => setV((prev) => ({ ...prev, [key]: value }));
  const setOut = <K extends keyof ProxyValues["out"]>(key: K, value: ProxyValues["out"][K]) => setV((prev) => ({ ...prev, out: { ...prev.out, [key]: value } }));
  const updateUpstream = (index: number, patch: Partial<FormUpstream>) => setV((prev) => ({ ...prev,
    upstreams: prev.upstreams.map((u, i) => i === index ? { ...u, ...patch } : u) }));
  return <div className="stack">
    <div className="form-section"><h3>拉流</h3>
      <Field label="路径" hint="作为直播、录制与点播的路径标识。"><TextInput name="path" value={v.path} onChange={(x) => set("path", x)} disabled={editing} required placeholder="/cameras/front" /></Field>
      <div className="field-row"><Field label="模式" hint="常连会持续占用上游带宽。">
        <select className="input" name="mode" value={v.mode} onChange={(e) => set("mode", e.target.value)}><option value="on-demand">按需</option><option value="always">常连</option></select></Field>
        <Field label="空闲断开"><TextInput name="idle_grace" value={v.idleGrace} onChange={(x) => set("idleGrace", x)} placeholder="5s" /></Field></div>
      <Field label="描述刷新间隔"><TextInput name="description_refresh" value={v.descriptionRefresh} onChange={(x) => set("descriptionRefresh", x)} placeholder="留空沿用全局默认" /></Field>
      <CheckLine name="enabled" label="启用该拉流源" checked={v.enabled} onChange={(x) => set("enabled", x)} /></div>
    <div className="form-section"><h3>输出</h3>
      {!managed && <CheckLine label="由拉流源管理直播与录制输出" checked={v.manageOutputs} onChange={(x) => set("manageOutputs", x)} />}
      {(!managed ? v.manageOutputs : true) && <div className="stack">
        <div style={{ display: "flex", flexWrap: "wrap", gap: "10px 16px" }}>
          <CheckLine label="RTSP 观看" checked={v.out.read} onChange={(x) => setOut("read", x)} />
          <CheckLine label="HLS" checked={v.out.hls} onChange={(x) => setOut("hls", x)} />
          <CheckLine label="HTTP-FLV" checked={v.out.flv} onChange={(x) => setOut("flv", x)} />
          <CheckLine label="DASH" checked={v.out.dash} onChange={(x) => setOut("dash", x)} />
          <CheckLine label="WebRTC" checked={v.out.webrtc} onChange={(x) => setOut("webrtc", x)} /></div>
        <CheckLine label="录制" checked={v.out.record} onChange={(x) => { setOut("record", x); if (x) set("mode", "always"); }} />
        <span className="hint">常连模式下无需观看即可持续录制；按需模式需要首次观看触发。</span>
        <Field label="最大观看数" hint="0 表示不限制。"><input className="input" type="number" min="0" name="output_max_readers" value={v.out.max_readers}
          onChange={(e) => setOut("max_readers", Number(e.target.value || 0))} /></Field>
      </div>}</div>
    <div className="form-section"><h3>定时</h3>
      <CheckLine label="启用定时拉流" checked={v.scheduleOn} onChange={(x) => set("scheduleOn", x)} />
      {v.scheduleOn && <div className="stack">
        <div style={{ display: "flex", flexWrap: "wrap", gap: "8px 14px" }}>{DAYS.map(([value, label]) => (
          <CheckLine key={value} label={label} checked={v.days.includes(value)}
            onChange={(checked) => set("days", checked ? [...v.days, value] : v.days.filter((d) => d !== value))} />))}</div>
        <div className="field-row"><Field label="开始"><input className="input" type="time" name="schedule_start" value={v.start} onChange={(e) => set("start", e.target.value)} /></Field>
          <Field label="结束"><input className="input" type="time" name="schedule_end" value={v.end} onChange={(e) => set("end", e.target.value)} /></Field></div>
        <span className="hint">按服务器本地时间执行；结束早于开始表示跨天。窗口外停止拉流并结束录制。</span></div>}</div>
    <div id="upstreams" className="form-list">{v.upstreams.map((u, index) => {
      const urlChanged = originalUrls[index] && u.url.trim() !== originalUrls[index];
      return <div className="form-section" data-upstream-row key={index}>
        <div style={{ display: "flex", alignItems: "center", gap: 8 }}><h3 style={{ margin: 0 }}>上游 {index + 1}</h3>
          <Button variant="ghost" style={{ marginLeft: "auto" }} disabled={v.upstreams.length <= 1}
            onClick={() => set("upstreams", v.upstreams.filter((_, i) => i !== index))}>移除</Button></div>
        <Field label="RTSP URL"><TextInput name="url" value={u.url} onChange={(x) => updateUpstream(index, { url: x })} required placeholder="rtsp://192.0.2.10/live" /></Field>
        <div className="field-row"><Field label="传输"><select className="input" name="transport" value={u.transport} onChange={(e) => updateUpstream(index, { transport: e.target.value })}>
          <option value="tcp">TCP</option><option value="udp">UDP</option><option value="auto">Auto</option></select></Field>
          <Field label="用户名"><TextInput name="username" value={u.username} onChange={(x) => updateUpstream(index, { username: x })} /></Field></div>
        <div className="field-row"><Field label="请求超时（秒）"><input className="input" type="number" min="0" step="0.1" name="req_timeout" value={u.reqTimeout} placeholder="默认 5" onChange={(e) => updateUpstream(index, { reqTimeout: e.target.value })} /></Field>
          <Field label="媒体空闲超时（秒）"><input className="input" type="number" min="0" step="0.1" name="media_idle_timeout" value={u.idleTimeout} placeholder="默认 15" onChange={(e) => updateUpstream(index, { idleTimeout: e.target.value })} /></Field></div>
        <Field label="密码"><input className="input" type="password" name="password" autoComplete="new-password" spellCheck={false}
          value={u.password} placeholder={passwordHint} onChange={(e) => updateUpstream(index, { password: e.target.value })} /></Field>
        {originalUrls[index] && (v.hasPasswords[index]) && <CheckLine label="清除已保存密码" checked={u.clearPassword}
          onChange={(x) => updateUpstream(index, { clearPassword: x })} />}
        {urlChanged && !u.password && !u.clearPassword && <span className="hint">URL 已变更：留空将按新 URL 匹配不到已保存密码，凭据可能丢失，请重新填写或勾选清除。</span>}
      </div>; })}</div>
    <Button onClick={() => set("upstreams", [...v.upstreams, { url: "", transport: "tcp", username: "", password: "", clearPassword: false, reqTimeout: "", idleTimeout: "" }])}>添加上游</Button>
  </div>;
}

