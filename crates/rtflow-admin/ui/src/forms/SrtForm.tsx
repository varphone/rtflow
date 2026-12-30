import { useEffect, useState } from "react";
import { apiV1 } from "../lib/api";
import type { SrtEndpoint } from "../lib/types";
import { uniqueName } from "../lib/format";
import { getOverlays } from "../components/Overlays";
import { Field, TextInput } from "../components/Primitives";

interface SrtValues { name: string; remote: string; streamId: string; mount: string; passphrase: string; pbkeylen: string; latency: string; enabled: boolean; }

export function openSrtDrawer(direction: "pull" | "push", existing: SrtEndpoint | null, onSaved: () => void, options: { clone?: boolean; taken?: string[]; takenMounts?: string[] } = {}) {
  const { drawer } = getOverlays();
  const clone = options.clone === true && Boolean(existing);
  const editing = Boolean(existing) && !clone;
  const base: Partial<SrtEndpoint> = existing || { name: "", enabled: true, remote: "", stream_id: "", mount: "", pbkeylen: 0, latency_ms: null };
  const item = clone ? { ...base, name: uniqueName(`${base.name || ""}-copy`, options.taken || []),
    mount: base.mount ? uniqueName(`${base.mount}-copy`, options.takenMounts || []) : "" } : base;
  const values: SrtValues = {
    name: item.name || "", remote: item.remote || "", streamId: item.stream_id || "", mount: item.mount || "",
    passphrase: "", pbkeylen: String(item.pbkeylen || 0),
    latency: item.latency_ms == null ? "" : String(item.latency_ms), enabled: item.enabled !== false,
  };
  const route = direction === "push" ? "pushes" : "pulls";
  drawer({
    title: clone ? "复制 SRT 端点" : editing ? "编辑 SRT 端点" : direction === "push" ? "新增 SRT 推流" : "新增 SRT 拉流",
    description: direction === "push" ? "把本地 mount 推送到远端 SRT listener。" : "从远端 SRT listener 拉流并注册 mount。",
    submitLabel: editing ? "保存修改" : clone ? "创建副本" : "创建端点",
    body: <SrtFormFields values={values} direction={direction} editing={editing} />,
    onSubmit: async (_data, { close }) => {
      if (values.passphrase) { const len = new TextEncoder().encode(values.passphrase).length; if (len < 10 || len > 80) throw new Error("Passphrase 长度必须在 10..80 字节之间"); }
      if (direction === "push" && !values.mount.trim()) throw new Error("推流必须指定源 mount");
      const body: Record<string, unknown> = {
        name: values.name, enabled: values.enabled, remote: values.remote,
        stream_id: values.streamId || null, mount: values.mount || null,
        pbkeylen: clone && !values.passphrase ? 0 : Number(values.pbkeylen || 0),
        latency_ms: Number(values.latency || 0) || null,
      };
      if (values.passphrase || !editing) body.passphrase = values.passphrase || null;
      await apiV1(`/srt/${route}${editing ? "/" + encodeURIComponent(item.id || "") : ""}`, { method: editing ? "PATCH" : "POST", body,
        headers: editing && item.revision ? { "If-Match": String(item.revision) } : {} });
      close(); onSaved();
    },
  });
}

function SrtFormFields({ values, direction, editing }: { values: SrtValues; direction: "pull" | "push"; editing: boolean }) {
  const [v, setV] = useState<SrtValues>({ ...values });
  useEffect(() => { Object.assign(values, v); }, [v, values]);
  const set = <K extends keyof SrtValues>(key: K, value: SrtValues[K]) => setV((prev) => ({ ...prev, [key]: value }));
  return <div className="stack">
    <div className="form-section"><h3>连接</h3>
      <Field label="名称"><TextInput name="name" value={v.name} onChange={(x) => set("name", x)} placeholder="可选" /></Field>
      <Field label="远端地址" hint="必须是 IP 字面量:端口（不支持域名）。"><TextInput name="remote" value={v.remote} onChange={(x) => set("remote", x)} required placeholder="192.0.2.20:9000" /></Field>
      <Field label="Stream ID"><TextInput name="stream_id" value={v.streamId} onChange={(x) => set("streamId", x)} /></Field>
      <Field label={direction === "push" ? "源 mount" : "目标 mount"} hint={direction === "push" ? "必填，以 / 开头，不能为根路径。" : ""}>
        <TextInput name="mount" value={v.mount} onChange={(x) => set("mount", x)} required={direction === "push"} placeholder={direction === "push" ? "/live/cam" : "默认由 Stream ID 推导"} /></Field></div>
    <div className="form-section"><h3>加密与选项</h3>
      <Field label="Passphrase"><input className="input" type="password" name="passphrase" autoComplete="new-password" spellCheck={false}
        value={v.passphrase} placeholder={editing ? "留空保持原值" : "留空不加密，10..80 字节"} onChange={(e) => set("passphrase", e.target.value)} /></Field>
      <Field label="密钥长度"><select className="input" name="pbkeylen" value={v.pbkeylen} onChange={(e) => set("pbkeylen", e.target.value)}>
        <option value="0">自动 / 不设置</option><option value="16">16</option><option value="24">24</option><option value="32">32</option></select></Field>
      <Field label="Latency (ms)"><input className="input" type="number" min="0" name="latency_ms" value={v.latency} onChange={(e) => set("latency", e.target.value)} /></Field>
      <label className="checkline"><input type="checkbox" name="enabled" checked={v.enabled} onChange={(e) => set("enabled", e.target.checked)} /> 启用</label></div>
  </div>;
}
