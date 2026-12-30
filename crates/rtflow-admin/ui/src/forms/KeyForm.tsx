import { useState } from "react";
import { apiV1 } from "../lib/api";
import type { KeyStatus } from "../lib/types";
import { useOverlays } from "../components/Overlays";
import { CheckLine, Field, TextInput } from "../components/Primitives";

const PROTOCOLS: [string, string][] = [
  ["rtsp", "RTSP"], ["rtmp", "RTMP"], ["srt", "SRT"], ["hls", "HLS"],
  ["dash", "DASH"], ["flv", "HTTP-FLV"], ["webrtc", "WebRTC"],
];

export function openKeyDrawer(defaults: KeyStatus | null, onIssued: (secret: string) => void) {
  const { drawer, secret } = useOverlays();
  const source: Partial<KeyStatus> = defaults || {};
  const roles = new Set(source.roles || ["publish", "read"]);
  const selected = new Set((source.protocols || []).map((p) => String(p).toLowerCase()));
  const known = new Set(PROTOCOLS.map(([v]) => v));
  const customRoles = [...roles].filter((r) => r !== "publish" && r !== "read").join(",");
  const unknown = (source.protocols || []).filter((p) => !known.has(String(p).toLowerCase()));

  const [name, setName] = useState(source.name ? `${source.name} 副本` : "");
  const [ttl, setTtl] = useState("24h");
  const [publish, setPublish] = useState(roles.has("publish"));
  const [read, setRead] = useState(roles.has("read"));
  const [extraRoles, setExtraRoles] = useState(customRoles);
  const [protocols, setProtocols] = useState(selected);
  const [paths, setPaths] = useState((source.paths || []).join(","));
  const [maxConnections, setMaxConnections] = useState(String(source.max_connections || 0));

  const toggleProtocol = (value: string) => setProtocols((prev) => {
    const next = new Set(prev); if (next.has(value)) next.delete(value); else next.add(value); return next;
  });

  drawer({
    title: defaults ? "重新签发推流密钥" : "签发推流密钥",
    description: "密钥只在创建后显示一次，服务端仅保存哈希。",
    submitLabel: "签发",
    body: <div className="stack">
      <div className="form-section"><h3>标识</h3>
        <Field label="名称"><TextInput name="name" value={name} onChange={setName} required placeholder="obs" /></Field>
        <Field label="有效期" hint="支持 30m、24h、7d 等格式；填 0 表示服务端默认（24 小时）。">
          <TextInput name="ttl" value={ttl} onChange={setTtl} required placeholder="24h" /></Field></div>
      <div className="form-section"><h3>权限</h3><div style={{ display: "flex", flexWrap: "wrap", gap: "10px 16px" }}>
        <CheckLine name="publish" label="发布" checked={publish} onChange={setPublish} />
        <CheckLine name="read" label="观看" checked={read} onChange={setRead} /></div>
        <Field label="自定义角色"><TextInput name="custom_roles" value={extraRoles} onChange={setExtraRoles} placeholder="如 admin（可选，逗号分隔）" /></Field>
        <div className="field"><span className="hint" style={{ display: "block", marginBottom: 6 }}>允许协议（全不选表示全部；续签时已有自定义协议值会保留）</span>
          <div style={{ display: "flex", flexWrap: "wrap", gap: "10px 16px" }}>{PROTOCOLS.map(([value, label]) => (
            <CheckLine key={value} label={label} checked={protocols.has(value)} onChange={() => toggleProtocol(value)} />))}</div>
          {unknown.length > 0 && <span className="hint">已保留自定义协议：{unknown.join(", ")}</span>}</div>
        <Field label="路径范围"><TextInput name="paths" value={paths} onChange={setPaths} placeholder="live/*（留空全部）" /></Field>
        <Field label="最大连接数" hint="0 表示不限制。"><input className="input" type="number" min="0" name="max_connections" value={maxConnections} onChange={(e) => setMaxConnections(e.target.value)} /></Field>
      </div></div>,
    onSubmit: async (_data, { close }) => {
      const list = (value: string) => value.split(",").map((p) => p.trim()).filter(Boolean);
      const roleList: string[] = [];
      if (publish) roleList.push("publish");
      if (read) roleList.push("read");
      for (const role of list(extraRoles)) if (!roleList.includes(role)) roleList.push(role);
      if (!roleList.length) throw new Error("至少选择发布或观看权限");
      const result = await apiV1<{ secret: string }>("/keys", { method: "POST", body: {
        name, roles: roleList, protocols: [...protocols, ...unknown], paths: list(paths),
        ttl: ttl || "24h", max_connections: Number(maxConnections || 0),
      } });
      close(); secret("推流密钥（只显示一次）", result.secret); onIssued(result.secret);
    },
  });
}
