import { useState } from "react";
import { apiV1 } from "../lib/api";
import type { PathRecord } from "../lib/types";
import { uniqueName } from "../lib/format";
import { useOverlays } from "../components/Overlays";
import { CheckLine, Field, TextInput } from "../components/Primitives";

export function openPathDrawer(existing: PathRecord | null, onSaved: () => void, options: { clone?: boolean; taken?: string[] } = {}) {
  const { drawer } = useOverlays();
  const clone = options.clone === true && Boolean(existing);
  const editing = Boolean(existing) && !clone;
  const base = existing || { name: "", enabled: true, publish: true, read: true, record: false, hls: true, dash: true, flv: true, webrtc: true, max_readers: 0, tenant: null, labels: {}, metadata: null, revision: 1 };
  const item = clone ? { ...base, name: uniqueName(`${base.name}-copy`, options.taken || []) } : base;
  const [enabled, setEnabled] = useState(item.enabled);
  const [publish, setPublish] = useState(item.publish);
  const [read, setRead] = useState(item.read);
  const [record, setRecord] = useState(item.record);
  const [hls, setHls] = useState(item.hls);
  const [dash, setDash] = useState(item.dash);
  const [flv, setFlv] = useState(item.flv);
  const [webrtc, setWebrtc] = useState(item.webrtc);
  const [maxReaders, setMaxReaders] = useState(String(item.max_readers || 0));
  const [tenant, setTenant] = useState(item.tenant || "");
  const [labels, setLabels] = useState(Object.entries(item.labels || {}).map(([k, v]) => `${k}=${v}`).join(","));
  const [metadata, setMetadata] = useState(item.metadata == null ? "" : JSON.stringify(item.metadata, null, 2));
  const [ttl, setTtl] = useState("");

  drawer({
    title: clone ? "复制路径" : editing ? "编辑路径" : "新建路径",
    description: clone ? "基于现有策略创建副本；名称不能与现有路径重复。" : "路径策略、输出协议与访问限制。",
    submitLabel: editing ? "保存修改" : clone ? "创建副本" : "创建路径",
    body: <div className="stack">
      <div className="form-section"><h3>基础</h3>
        <Field label="路径名" hint="由字母、数字、- _ . ~ / 组成，不能以 / 开头或结尾。">
          <TextInput name="name" value={item.name} disabled={editing} required placeholder="live/cam" /></Field>
        <CheckLine name="enabled" label="启用该路径" checked={enabled} onChange={setEnabled} /></div>
      <div className="form-section"><h3>允许的操作</h3><div style={{ display: "flex", flexWrap: "wrap", gap: "10px 16px" }}>
        <CheckLine name="publish" label="发布" checked={publish} onChange={setPublish} />
        <CheckLine name="read" label="观看" checked={read} onChange={setRead} />
        <CheckLine name="record" label="录制" checked={record} onChange={setRecord} />
        <CheckLine name="hls" label="HLS" checked={hls} onChange={setHls} />
        <CheckLine name="dash" label="DASH" checked={dash} onChange={setDash} />
        <CheckLine name="flv" label="HTTP-FLV" checked={flv} onChange={setFlv} />
        <CheckLine name="webrtc" label="WebRTC" checked={webrtc} onChange={setWebrtc} /></div></div>
      <div className="form-section"><h3>限制与归属</h3><div className="field-row">
        <Field label="最大观看数" hint="0 表示不限制。"><input className="input" type="number" min="0" name="max_readers" value={maxReaders} onChange={(e) => setMaxReaders(e.target.value)} /></Field>
        <Field label="租户"><TextInput name="tenant" value={tenant} onChange={setTenant} placeholder="可选，清空即移除" /></Field></div>
        <Field label="标签"><TextInput name="labels" value={labels} onChange={setLabels} placeholder="k=v,k2=v2（可选）" /></Field>
        <Field label="元数据 (JSON)"><textarea className="input" name="metadata" rows={3} spellCheck={false} placeholder="{}" value={metadata} onChange={(e) => setMetadata(e.target.value)} /></Field>
        {!editing && <Field label="有效期"><TextInput name="ttl" value={ttl} onChange={setTtl} placeholder="如 24h、7d，留空表示不过期" /></Field>}</div>
    </div>,
    onSubmit: async (_data, { close }) => {
      const body: Record<string, unknown> = {
        enabled, publish, read, record, hls, dash, flv, webrtc,
        max_readers: Number(maxReaders || 0), tenant: tenant || null,
      };
      const labelMap: Record<string, string> = {};
      for (const part of labels.split(",").map((p) => p.trim()).filter(Boolean)) {
        const eq = part.indexOf("=");
        if (eq <= 0) throw new Error(`标签格式应为 k=v：${part}`);
        labelMap[part.slice(0, eq).trim()] = part.slice(eq + 1).trim();
      }
      body.labels = labelMap;
      const metaRaw = metadata.trim();
      if (metaRaw) { try { body.metadata = JSON.parse(metaRaw); } catch { throw new Error("元数据不是合法 JSON"); } }
      else if (editing) body.metadata = null;
      if (editing) {
        await apiV1(`/paths/${encodeURIComponent(item.name)}`, { method: "PATCH", body, headers: item.revision ? { "If-Match": String(item.revision) } : {} });
      } else {
        if (ttl.trim()) body.ttl = ttl.trim();
        await apiV1("/paths", { method: "POST", body: { name: item.name, ...body } });
      }
      close(); onSaved();
    },
  });
}
