import { useEffect, useState } from "react";
import { apiV1 } from "../lib/api";
import type { PathRecord } from "../lib/types";
import { uniqueName } from "../lib/format";
import { getOverlays } from "../components/Overlays";
import { CheckLine, Field, TextInput } from "../components/Primitives";

interface PathValues { name: string; enabled: boolean; publish: boolean; read: boolean; record: boolean; hls: boolean; dash: boolean; flv: boolean; webrtc: boolean; maxReaders: string; tenant: string; labels: string; metadata: string; ttl: string; }

export function openPathDrawer(existing: PathRecord | null, onSaved: () => void, options: { clone?: boolean; taken?: string[] } = {}) {
  const { drawer } = getOverlays();
  const clone = options.clone === true && Boolean(existing);
  const editing = Boolean(existing) && !clone;
  const base = existing || { name: "", enabled: true, publish: true, read: true, record: false, hls: true, dash: true, flv: true, webrtc: true, max_readers: 0, tenant: null, labels: {}, metadata: null, revision: 1 };
  const item = clone ? { ...base, name: uniqueName(`${base.name}-copy`, options.taken || []) } : base;
  const values: PathValues = {
    name: item.name, enabled: item.enabled, publish: item.publish, read: item.read, record: item.record,
    hls: item.hls, dash: item.dash, flv: item.flv, webrtc: item.webrtc,
    maxReaders: String(item.max_readers || 0), tenant: item.tenant || "",
    labels: Object.entries(item.labels || {}).map(([k, v]) => `${k}=${v}`).join(","),
    metadata: item.metadata == null ? "" : JSON.stringify(item.metadata, null, 2), ttl: "",
  };
  drawer({
    title: clone ? "复制路径" : editing ? "编辑路径" : "新建路径",
    description: clone ? "基于现有策略创建副本；名称不能与现有路径重复。" : "路径策略、输出协议与访问限制。",
    submitLabel: editing ? "保存修改" : clone ? "创建副本" : "创建路径",
    body: <PathFormFields values={values} editing={editing} />,
    onSubmit: async (_data, { close }) => {
      const body: Record<string, unknown> = {
        enabled: values.enabled, publish: values.publish, read: values.read, record: values.record,
        hls: values.hls, dash: values.dash, flv: values.flv, webrtc: values.webrtc,
        max_readers: Number(values.maxReaders || 0), tenant: values.tenant || null,
      };
      const labelMap: Record<string, string> = {};
      for (const part of values.labels.split(",").map((p) => p.trim()).filter(Boolean)) {
        const eq = part.indexOf("=");
        if (eq <= 0) throw new Error(`标签格式应为 k=v：${part}`);
        labelMap[part.slice(0, eq).trim()] = part.slice(eq + 1).trim();
      }
      body.labels = labelMap;
      const metaRaw = values.metadata.trim();
      if (metaRaw) { try { body.metadata = JSON.parse(metaRaw); } catch { throw new Error("元数据不是合法 JSON"); } }
      else if (editing) body.metadata = null;
      if (editing) {
        await apiV1(`/paths/${encodeURIComponent(item.name)}`, { method: "PATCH", body, headers: item.revision ? { "If-Match": String(item.revision) } : {} });
      } else {
        if (values.ttl.trim()) body.ttl = values.ttl.trim();
        await apiV1("/paths", { method: "POST", body: { name: values.name, ...body } });
      }
      close(); onSaved();
    },
  });
}

function PathFormFields({ values, editing }: { values: PathValues; editing: boolean }) {
  const [v, setV] = useState<PathValues>({ ...values });
  useEffect(() => { Object.assign(values, v); }, [v, values]);
  const set = <K extends keyof PathValues>(key: K, value: PathValues[K]) => setV((prev) => ({ ...prev, [key]: value }));
  return <div className="stack">
    <div className="form-section"><h3>基础</h3>
      <Field label="路径名" hint="由字母、数字、- _ . ~ / 组成，不能以 / 开头或结尾。">
        <TextInput name="name" value={v.name} onChange={(x) => set("name", x)} disabled={editing} required placeholder="live/cam" /></Field>
      <CheckLine name="enabled" label="启用该路径" checked={v.enabled} onChange={(x) => set("enabled", x)} /></div>
    <div className="form-section"><h3>允许的操作</h3><div style={{ display: "flex", flexWrap: "wrap", gap: "10px 16px" }}>
      <CheckLine name="publish" label="发布" checked={v.publish} onChange={(x) => set("publish", x)} />
      <CheckLine name="read" label="观看" checked={v.read} onChange={(x) => set("read", x)} />
      <CheckLine name="record" label="录制" checked={v.record} onChange={(x) => set("record", x)} />
      <CheckLine name="hls" label="HLS" checked={v.hls} onChange={(x) => set("hls", x)} />
      <CheckLine name="dash" label="DASH" checked={v.dash} onChange={(x) => set("dash", x)} />
      <CheckLine name="flv" label="HTTP-FLV" checked={v.flv} onChange={(x) => set("flv", x)} />
      <CheckLine name="webrtc" label="WebRTC" checked={v.webrtc} onChange={(x) => set("webrtc", x)} /></div></div>
    <div className="form-section"><h3>限制与归属</h3><div className="field-row">
      <Field label="最大观看数" hint="0 表示不限制。"><input className="input" type="number" min="0" name="max_readers" value={v.maxReaders} onChange={(e) => set("maxReaders", e.target.value)} /></Field>
      <Field label="租户"><TextInput name="tenant" value={v.tenant} onChange={(x) => set("tenant", x)} placeholder="可选，清空即移除" /></Field></div>
      <Field label="标签"><TextInput name="labels" value={v.labels} onChange={(x) => set("labels", x)} placeholder="k=v,k2=v2（可选）" /></Field>
      <Field label="元数据 (JSON)"><textarea className="input" name="metadata" rows={3} spellCheck={false} placeholder="{}" value={v.metadata} onChange={(e) => set("metadata", e.target.value)} /></Field>
      {!editing && <Field label="有效期"><TextInput name="ttl" value={v.ttl} onChange={(x) => set("ttl", x)} placeholder="如 24h、7d，留空表示不过期" /></Field>}</div>
  </div>;
}
