import { useState } from "react";
import { apiV1 } from "../lib/api";
import type { SrtEndpoint } from "../lib/types";
import { uniqueName } from "../lib/format";
import { useOverlays } from "../components/Overlays";
import { Field, TextInput } from "../components/Primitives";

export function openSrtDrawer(direction: "pull" | "push", existing: SrtEndpoint | null, onSaved: () => void, options: { clone?: boolean; taken?: string[]; takenMounts?: string[] } = {}) {
  const { drawer } = useOverlays();
  const clone = options.clone === true && Boolean(existing);
  const editing = Boolean(existing) && !clone;
  const base: Partial<SrtEndpoint> = existing || { name: "", enabled: true, remote: "", stream_id: "", mount: "", pbkeylen: 0, latency_ms: null };
  const item = clone ? { ...base, name: uniqueName(`${base.name || ""}-copy`, options.taken || []),
    mount: base.mount ? uniqueName(`${base.mount}-copy`, options.takenMounts || []) : "" } : base;
  const route = direction === "push" ? "pushes" : "pulls";
  const [name, setName] = useState(item.name || "");
  const [remote, setRemote] = useState(item.remote || "");
  const [streamId, setStreamId] = useState(item.stream_id || "");
  const [mount, setMount] = useState(item.mount || "");
  const [passphrase, setPassphrase] = useState("");
  const [pbkeylen, setPbkeylen] = useState(String(item.pbkeylen || 0));
  const [latency, setLatency] = useState(item.latency_ms == null ? "" : String(item.latency_ms));
  const [enabled, setEnabled] = useState(item.enabled !== false);

  drawer({
    title: clone ? "复制 SRT 端点" : editing ? "编辑 SRT 端点" : direction === "push" ? "新增 SRT 推流" : "新增 SRT 拉流",
    description: direction === "push" ? "把本地 mount 推送到远端 SRT listener。" : "从远端 SRT listener 拉流并注册 mount。",
    submitLabel: editing ? "保存修改" : clone ? "创建副本" : "创建端点",
    body: <div className="stack">
      <div className="form-section"><h3>连接</h3>
        <Field label="名称"><TextInput name="name" value={name} onChange={setName} placeholder="可选" /></Field>
        <Field label="远端地址" hint="必须是 IP 字面量:端口（不支持域名）。"><TextInput name="remote" value={remote} onChange={setRemote} required placeholder="192.0.2.20:9000" /></Field>
        <Field label="Stream ID"><TextInput name="stream_id" value={streamId} onChange={setStreamId} /></Field>
        <Field label={direction === "push" ? "源 mount" : "目标 mount"} hint={direction === "push" ? "必填，以 / 开头，不能为根路径。" : ""}>
          <TextInput name="mount" value={mount} onChange={setMount} required={direction === "push"} placeholder={direction === "push" ? "/live/cam" : "默认由 Stream ID 推导"} /></Field></div>
      <div className="form-section"><h3>加密与选项</h3>
        <Field label="Passphrase"><input className="input" type="password" name="passphrase" autoComplete="new-password" spellCheck={false}
          value={passphrase} placeholder={editing ? "留空保持原值" : "留空不加密，10..80 字节"} onChange={(e) => setPassphrase(e.target.value)} /></Field>
        <Field label="密钥长度"><select className="input" name="pbkeylen" value={pbkeylen} onChange={(e) => setPbkeylen(e.target.value)}>
          <option value="0">自动 / 不设置</option><option value="16">16</option><option value="24">24</option><option value="32">32</option></select></Field>
        <Field label="Latency (ms)"><input className="input" type="number" min="0" name="latency_ms" value={latency} onChange={(e) => setLatency(e.target.value)} /></Field>
        <label className="checkline"><input type="checkbox" name="enabled" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} /> 启用</label></div>
    </div>,
    onSubmit: async (_data, { close }) => {
      if (passphrase) { const len = new TextEncoder().encode(passphrase).length; if (len < 10 || len > 80) throw new Error("Passphrase 长度必须在 10..80 字节之间"); }
      if (direction === "push" && !mount.trim()) throw new Error("推流必须指定源 mount");
      const body: Record<string, unknown> = {
        name, enabled, remote, stream_id: streamId || null, mount: mount || null,
        pbkeylen: clone && !passphrase ? 0 : Number(pbkeylen || 0),
        latency_ms: Number(latency || 0) || null,
      };
      if (passphrase || !editing) body.passphrase = passphrase || null;
      await apiV1(`/srt/${route}${editing ? "/" + encodeURIComponent(item.id || "") : ""}`, { method: editing ? "PATCH" : "POST", body,
        headers: editing && item.revision ? { "If-Match": String(item.revision) } : {} });
      close(); onSaved();
    },
  });
}
