import { iconSvg } from "./icons.js";
export { iconSvg };

export const esc = (value) => String(value ?? "")
  .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
  .replace(/"/g, "&quot;").replace(/'/g, "&#39;");

export const num = (value) => Number(value || 0).toLocaleString("zh-CN");

export function bytes(value) {
  let n = Number(value || 0);
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

export function uptime(seconds) {
  const s = Math.max(0, Number(seconds || 0));
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  if (d) return `${d} 天 ${h} 小时`;
  if (h) return `${h} 小时 ${m} 分`;
  return `${m} 分钟`;
}

export const isoTime = (unix) => unix ? new Date(Number(unix) * 1000).toISOString() : "";
export function dateTime(unix) {
  if (!unix) return "—";
  const date = new Date(Number(unix) * 1000);
  if ((localStorage.getItem("rtflow-time") || "absolute") !== "relative") return date.toLocaleString("zh-CN");
  const seconds = Math.max(0, (Date.now() - date.getTime()) / 1000);
  if (seconds < 45) return "刚刚";
  if (seconds < 3600) return `${Math.floor(seconds / 60)} 分钟前`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)} 小时前`;
  if (seconds < 7 * 86400) return `${Math.floor(seconds / 86400)} 天前`;
  return date.toLocaleDateString("zh-CN");
}
export const resolution = (track) => track && track.width && track.height ? `${track.width}×${track.height}` : "—";
export const fps = (track) => track && track.frame_rate ? `${track.frame_rate} fps` : "";
export function duration(ms) {
  const total = Math.max(0, Math.floor(Number(ms || 0) / 1000));
  const h = Math.floor(total / 3600), m = Math.floor((total % 3600) / 60), s = total % 60;
  return h ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}` : `${m}:${String(s).padStart(2, "0")}`;
}
export function audioLabel(track) {
  if (!track) return "—";
  return `${track.codec}${track.channels ? " · " + track.channels + "ch" : ""}${track.sample_rate ? " · " + Math.round(track.sample_rate / 1000) + "kHz" : ""}`;
}

export function statusBadge(stream) {
  return stream.publisher ? `<span class="badge ok">● 直播中</span>` : `<span class="badge">待机</span>`;
}

// Single status dictionary shared by proxy badges, filter segments and
// detail drawers so wording and semantic colour never drift between pages.
export const STATUS_META = {
  streaming: ["推流中", "ok"],
  connecting: ["连接中", "info"],
  describing: ["探测中", "info"],
  backoff: ["重试中", "warn"],
  idle: ["空闲", ""],
  scheduled: ["等待窗口", ""],
  disabled: ["已停用", ""],
  stopped: ["已停止", "bad"],
};

export function statusInfo(state) {
  const found = STATUS_META[state];
  return found ? { label: found[0], cls: found[1] } : { label: state || "—", cls: "" };
}

export function stateBadge(state) {
  const { label, cls } = statusInfo(state);
  return `<span class="badge ${cls}">${esc(label)}</span>`;
}

export const errorBanner = (message) => `<div class="error-banner" role="alert">${esc(message)}</div>`;

export function empty(title, hint, icon = "inbox", action = "") {
  return `<div class="empty">${iconSvg(icon)}<h3>${esc(title)}</h3><div class="faint">${esc(hint)}</div>${action ? `<div class="actions" style="justify-content:center;margin-top:14px">${action}</div>` : ""}</div>`;
}

export function exportCsv(filename, header, rows) {
  const quote = (value) => {
    let text = String(value ?? "");
    if (typeof value === "string" && /^[=+\-@|]/.test(text.replace(/^[\t\r\n ]+/, ""))) text = `'${text}`;
    return `"${text.replace(/"/g, '""')}"`;
  };
  const lines = [header.map(quote).join(","), ...rows.map((row) => row.map(quote).join(","))];
  const blob = new Blob(["\uFEFF" + lines.join("\r\n")], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
}


export function uniqueName(base, taken = []) {
  const names = new Set(taken || []);
  if (!names.has(base)) return base;
  let index = 2;
  while (names.has(`${base}-${index}`)) index += 1;
  return `${base}-${index}`;
}
