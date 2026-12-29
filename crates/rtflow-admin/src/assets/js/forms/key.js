import { openDrawer, field, textInput, toast } from "../ui.js";
import { esc } from "../format.js";
import { apiV1 } from "../api.js";

const KNOWN_PROTOCOLS = [
  ["rtsp", "RTSP"],
  ["rtmp", "RTMP"],
  ["srt", "SRT"],
  ["hls", "HLS"],
  ["dash", "DASH"],
  ["flv", "HTTP-FLV"],
  ["webrtc", "WebRTC"],
];

export function openKeyDrawer(onIssued, defaults = null) {
  const source = defaults || {};
  const roles = new Set(source.roles || ["publish", "read"]);
  const knownProtocols = new Set(KNOWN_PROTOCOLS.map(([value]) => value));
  const selectedProtocols = new Set((source.protocols || []).map((value) => String(value).toLowerCase()));
  const customRoles = [...roles].filter((role) => role !== "publish" && role !== "read").join(",");
  const unknownProtocols = (source.protocols || []).filter((value) => !knownProtocols.has(String(value).toLowerCase()));
  openDrawer({
    title: defaults ? "重新签发推流密钥" : "签发推流密钥",
    description: "密钥只在创建后显示一次，服务端仅保存哈希。",
    body: `
      <div class="form-section">
        <h3>标识</h3>
        ${field("名称", textInput("name", source.name ? `${source.name} 副本` : "", `required placeholder="obs"`))}
        ${field("有效期", textInput("ttl", "24h", `required placeholder="24h"`), { hint: "支持 30m、24h、7d 等格式；填 0 表示服务端默认（24 小时）。" })}
      </div>
      <div class="form-section">
        <h3>权限</h3>
        <label class="checkline"><input type="checkbox" name="publish" ${roles.has("publish") ? "checked" : ""}> 发布</label>
        <label class="checkline"><input type="checkbox" name="read" ${roles.has("read") ? "checked" : ""}> 观看</label>
        ${field("自定义角色", textInput("custom_roles", customRoles, "placeholder=\"如 admin（可选，逗号分隔）\""))}
        <div class="field"><span class="hint" style="display:block;margin-bottom:6px">允许协议（全不选表示全部；续签时已有自定义协议值会保留）</span>
          <div style="display:flex;flex-wrap:wrap;gap:10px 16px">
            ${KNOWN_PROTOCOLS.map(([value, label]) => `<label class="checkline"><input type="checkbox" name="protocol_${value}" ${selectedProtocols.has(value) ? "checked" : ""}> ${label}</label>`).join("")}
          </div>
          ${unknownProtocols.length ? `<span class="hint">已保留自定义协议：${esc(unknownProtocols.join(", "))}</span>` : ""}
        </div>
        ${field("路径范围", textInput("paths", (source.paths || []).join(","), "placeholder=\"live/*（留空全部）\""))}
        ${field("最大连接数", `<input class="input" type="number" min="0" name="max_connections" value="${source.max_connections || 0}">`, { hint: "0 表示不限制。" })}
      </div>`,
    submitLabel: "签发",
    async onSubmit(data, { close }) {
      const list = (value) => String(value || "").split(",").map((part) => part.trim()).filter(Boolean);
      const roles = [];
      if (data.get("publish") === "on") roles.push("publish");
      if (data.get("read") === "on") roles.push("read");
      for (const role of list(data.get("custom_roles"))) {
        if (!roles.includes(role)) roles.push(role);
      }
      if (!roles.length) throw new Error("至少选择发布或观看权限");
      const protocols = KNOWN_PROTOCOLS.filter(([value]) => data.get(`protocol_${value}`) === "on").map(([value]) => value);
      for (const value of unknownProtocols) {
        if (!protocols.includes(value)) protocols.push(value);
      }
      const result = await apiV1("/keys", { method: "POST", body: {
        name: data.get("name"), roles,
        protocols, paths: list(data.get("paths")),
        ttl: data.get("ttl") || "24h",
        max_connections: Number(data.get("max_connections") || 0),
      } });
      close();
      onIssued(result);
    },
  });
}
