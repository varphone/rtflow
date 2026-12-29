import { openDrawer, field, textInput, checkbox, toast } from "../ui.js";
import { apiV1 } from "../api.js";
import { esc, uniqueName } from "../format.js";

export function openPathDrawer(existing, onSaved, options = {}) {
  const clone = options.clone === true && Boolean(existing);
  const source = existing || { name: "", enabled: true, publish: true, read: true, record: false, hls: true, dash: true, flv: true, webrtc: true, max_readers: 0, tenant: null, labels: {}, metadata: null };
  const item = clone ? { ...source, name: uniqueName(`${source.name}-copy`, options.taken || []) } : source;
  const editing = Boolean(existing) && !clone;
  const labelsText = Object.entries(item.labels || {}).map(([key, value]) => `${key}=${value}`).join(",");
  const metadataText = item.metadata == null ? "" : JSON.stringify(item.metadata, null, 2);
  openDrawer({
    title: clone ? "复制路径" : (existing ? "编辑路径" : "新建路径"),
    description: clone ? "基于现有策略创建副本；名称不能与现有路径重复。" : "路径策略、输出协议与访问限制。",
    body: `
      <div class="form-section">
        <h3>基础</h3>
        ${field("路径名", textInput("name", item.name, `required ${editing ? "disabled" : ""} placeholder="live/cam"`), { hint: "由字母、数字、- _ . ~ / 组成，不能以 / 开头或结尾。" })}
        ${checkbox("enabled", "启用该路径", item.enabled !== false)}
      </div>
      <div class="form-section">
        <h3>允许的操作</h3>
        <div style="display:flex;flex-wrap:wrap;gap:10px 16px">
          ${checkbox("publish", "发布", item.publish)}
          ${checkbox("read", "观看", item.read)}
          ${checkbox("record", "录制", item.record)}
          ${checkbox("hls", "HLS", item.hls)}
          ${checkbox("dash", "DASH", item.dash)}
          ${checkbox("flv", "HTTP-FLV", item.flv)}
          ${checkbox("webrtc", "WebRTC", item.webrtc)}
        </div>
      </div>
      <div class="form-section">
        <h3>限制与归属</h3>
        <div class="field-row">
          ${field("最大观看数", `<input class="input" type="number" min="0" name="max_readers" value="${Number(item.max_readers || 0)}">`, { hint: "0 表示不限制。" })}
          ${field("租户", textInput("tenant", item.tenant || "", "placeholder=\"可选，清空即移除\""))}
        </div>
        ${field("标签", textInput("labels", labelsText, "placeholder=\"k=v,k2=v2（可选）\""))}
        ${field("元数据 (JSON)", `<textarea class="input" name="metadata" rows="3" spellcheck="false" placeholder="{}">${esc(metadataText)}</textarea>`)}
        ${editing ? "" : field("有效期", textInput("ttl", "", "placeholder=\"如 24h、7d，留空表示不过期\""))}
      </div>`,
    submitLabel: editing ? "保存修改" : (clone ? "创建副本" : "创建路径"),
    async onSubmit(data, { close }) {
      const body = {
        enabled: data.get("enabled") === "on",
        publish: data.get("publish") === "on",
        read: data.get("read") === "on",
        record: data.get("record") === "on",
        hls: data.get("hls") === "on",
        dash: data.get("dash") === "on",
        flv: data.get("flv") === "on",
        webrtc: data.get("webrtc") === "on",
        max_readers: Number(data.get("max_readers") || 0),
        tenant: data.get("tenant") || null,
      };
      const labels = {};
      for (const part of String(data.get("labels") || "").split(",").map((value) => value.trim()).filter(Boolean)) {
        const eq = part.indexOf("=");
        if (eq <= 0) throw new Error(`标签格式应为 k=v：${part}`);
        labels[part.slice(0, eq).trim()] = part.slice(eq + 1).trim();
      }
      body.labels = labels;
      const metadataRaw = String(data.get("metadata") || "").trim();
      if (metadataRaw) {
        try { body.metadata = JSON.parse(metadataRaw); } catch (_) { throw new Error("元数据不是合法 JSON"); }
      } else if (editing) {
        body.metadata = null;
      }
      if (editing) {
        await apiV1("/paths/" + encodeURIComponent(item.name), { method: "PATCH", body, headers: item.revision ? { "If-Match": String(item.revision) } : {} });
      } else {
        const ttl = String(data.get("ttl") || "").trim();
        if (ttl) body.ttl = ttl;
        await apiV1("/paths", { method: "POST", body: Object.assign({ name: data.get("name") }, body) });
      }
      close();
      toast(editing ? "路径已保存" : "路径已创建", "ok");
      onSaved();
    },
  });
}
