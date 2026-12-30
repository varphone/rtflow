import { useEffect, useState } from "react";
import { apiV1 } from "../lib/api";
import type { KeyStatus } from "../lib/types";
import { getOverlays } from "../components/Overlays";
import { CheckLine, Field, TextInput } from "../components/Primitives";

const PROTOCOLS: [string, string][] = [
  ["rtsp", "RTSP"], ["rtmp", "RTMP"], ["srt", "SRT"], ["hls", "HLS"],
  ["dash", "DASH"], ["flv", "HTTP-FLV"], ["webrtc", "WebRTC"],
];

interface KeyValues { name: string; ttl: string; publish: boolean; read: boolean; extraRoles: string; protocols: Set<string>; paths: string; maxConnections: string; }

export function openKeyDrawer(defaults: KeyStatus | null, onIssued: (secret: string) => void) {
  const { drawer, secret } = getOverlays();
  const source: Partial<KeyStatus> = defaults || {};
  const roles = new Set(source.roles || ["publish", "read"]);
  const selected = new Set((source.protocols || []).map((p) => String(p).toLowerCase()));
  const known = new Set(PROTOCOLS.map(([v]) => v));
  const customRoles = [...roles].filter((r) => r !== "publish" && r !== "read").join(",");
  const unknown = (source.protocols || []).filter((p) => !known.has(String(p).toLowerCase()));
  const values: KeyValues = {
    name: source.name ? `${source.name} 副本` : "", ttl: "24h",
    publish: roles.has("publish"), read: roles.has("read"), extraRoles: customRoles,
    protocols: selected, paths: (source.paths || []).join(","), maxConnections: String(source.max_connections || 0),
  };
  drawer({
    title: defaults ? "重新签发推流密钥" : "签发推流密钥",
    description: "密钥只在创建后显示一次，服务端仅保存哈希。",
    submitLabel: "签发",
    body: <KeyFormFields values={values} unknown={unknown} />,
    onSubmit: async (_data, { close }) => {
      const list = (value: string) => value.split(",").map((p) => p.trim()).filter(Boolean);
      const roleList: string[] = [];
      if (values.publish) roleList.push("publish");
      if (values.read) roleList.push("read");
      for (const role of list(values.extraRoles)) if (!roleList.includes(role)) roleList.push(role);
      if (!roleList.length) throw new Error("至少选择发布或观看权限");
      const result = await apiV1<{ secret: string }>("/keys", { method: "POST", body: {
        name: values.name, roles: roleList, protocols: [...values.protocols, ...unknown], paths: list(values.paths),
        ttl: values.ttl || "24h", max_connections: Number(values.maxConnections || 0),
      } });
      close(); secret("推流密钥（只显示一次）", result.secret); onIssued(result.secret);
    },
  });
}

function KeyFormFields({ values, unknown }: { values: KeyValues; unknown: string[] }) {
  const [v, setV] = useState<KeyValues>({ ...values });
  useEffect(() => { Object.assign(values, v); }, [v, values]);
  const set = <K extends keyof KeyValues>(key: K, value: KeyValues[K]) => setV((prev) => ({ ...prev, [key]: value }));
  const toggleProtocol = (value: string) => setV((prev) => {
    const next = new Set(prev.protocols); if (next.has(value)) next.delete(value); else next.add(value);
    return { ...prev, protocols: next };
  });
  return <div className="stack">
    <div className="form-section"><h3>标识</h3>
      <Field label="名称"><TextInput name="name" value={v.name} onChange={(x) => set("name", x)} required placeholder="obs" /></Field>
      <Field label="有效期" hint="支持 30m、24h、7d 等格式；填 0 表示服务端默认（24 小时）。">
        <TextInput name="ttl" value={v.ttl} onChange={(x) => set("ttl", x)} required placeholder="24h" /></Field></div>
    <div className="form-section"><h3>权限</h3><div style={{ display: "flex", flexWrap: "wrap", gap: "10px 16px" }}>
      <CheckLine name="publish" label="发布" checked={v.publish} onChange={(x) => set("publish", x)} />
      <CheckLine name="read" label="观看" checked={v.read} onChange={(x) => set("read", x)} /></div>
      <Field label="自定义角色"><TextInput name="custom_roles" value={v.extraRoles} onChange={(x) => set("extraRoles", x)} placeholder="如 admin（可选，逗号分隔）" /></Field>
      <div className="field"><span className="hint" style={{ display: "block", marginBottom: 6 }}>允许协议（全不选表示全部；续签时已有自定义协议值会保留）</span>
        <div style={{ display: "flex", flexWrap: "wrap", gap: "10px 16px" }}>{PROTOCOLS.map(([value, label]) => (
          <CheckLine key={value} label={label} checked={v.protocols.has(value)} onChange={() => toggleProtocol(value)} />))}</div>
        {unknown.length > 0 && <span className="hint">已保留自定义协议：{unknown.join(", ")}</span>}</div>
      <Field label="路径范围"><TextInput name="paths" value={v.paths} onChange={(x) => set("paths", x)} placeholder="live/*（留空全部）" /></Field>
      <Field label="最大连接数" hint="0 表示不限制。"><input className="input" type="number" min="0" name="max_connections" value={v.maxConnections} onChange={(e) => set("maxConnections", e.target.value)} /></Field>
    </div></div>;
}
