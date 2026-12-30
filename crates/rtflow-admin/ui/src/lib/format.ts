export const esc = (value: unknown): string => String(value ?? "")
  .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
  .replace(/"/g, "&quot;").replace(/'/g, "&#39;");

export const num = (value: unknown): string => Number(value || 0).toLocaleString("zh-CN");

export function bytes(value: unknown): string {
  let n = Number(value || 0);
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

export function uptime(seconds: unknown): string {
  const s = Math.max(0, Number(seconds || 0));
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  if (d) return `${d} 天 ${h} 小时`;
  if (h) return `${h} 小时 ${m} 分`;
  return `${m} 分钟`;
}

export const isoTime = (unix: number): string => unix ? new Date(Number(unix) * 1000).toISOString() : "";

export function dateTime(unix: number): string {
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

export const resolution = (track?: { width?: number | null; height?: number | null } | null): string =>
  track && track.width && track.height ? `${track.width}×${track.height}` : "—";
export const fps = (track?: { frame_rate?: string | null } | null): string => track?.frame_rate ? `${track.frame_rate} fps` : "";

export function duration(ms: number): string {
  const total = Math.max(0, Math.floor(Number(ms || 0) / 1000));
  const h = Math.floor(total / 3600), m = Math.floor((total % 3600) / 60), s = total % 60;
  return h ? `${h}:${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}` : `${m}:${String(s).padStart(2, "0")}`;
}

export function audioLabel(track?: { codec: string; channels?: number | null; sample_rate: number } | null): string {
  if (!track) return "—";
  return `${track.codec}${track.channels ? " · " + track.channels + "ch" : ""}${track.sample_rate ? " · " + Math.round(track.sample_rate / 1000) + "kHz" : ""}`;
}

export const STATUS_META: Record<string, [string, string]> = {
  streaming: ["推流中", "ok"],
  connecting: ["连接中", "info"],
  describing: ["探测中", "info"],
  backoff: ["重试中", "warn"],
  idle: ["空闲", ""],
  scheduled: ["等待窗口", ""],
  disabled: ["已停用", ""],
  stopped: ["已停止", "bad"],
  running: ["运行中", "ok"],
  starting: ["启动中", "info"],
  stopping: ["停止中", "warn"],
  failed: ["失败", "bad"],
};

export function statusInfo(state?: string | null): { label: string; cls: string } {
  const found = state ? STATUS_META[state] : undefined;
  return found ? { label: found[0], cls: found[1] } : { label: state || "—", cls: "" };
}

export function exportCsv(filename: string, header: string[], rows: (string | number | boolean | null | undefined)[][]): void {
  const quote = (value: unknown): string => {
    let text = String(value ?? "");
    if (typeof value === "string" && /^[=+\-@|]/.test(text.replace(/^[\t\r\n ]+/, ""))) text = `'${text}`;
    return `"${text.replace(/"/g, '""')}"`;
  };
  const lines = [header.map(quote).join(","), ...rows.map((row) => row.map(quote).join(","))];
  const url = URL.createObjectURL(new Blob(["\uFEFF" + lines.join("\r\n")], { type: "text/csv;charset=utf-8" }));
  const link = document.createElement("a");
  link.href = url; link.download = filename;
  document.body.appendChild(link); link.click(); link.remove();
  URL.revokeObjectURL(url);
}

export function maskUrl(url: string): string {
  const value = String(url || "");
  const match = value.match(/^([a-z][a-z0-9+.-]*:\/\/)([^\/@]*)@/i);
  if (!match || !match[2].includes(":")) return value;
  return `${match[1]}${match[2].split(":")[0]}:***@${value.slice(match[0].length)}`;
}

export async function copyText(text: unknown): Promise<void> {
  const value = String(text ?? "");
  if (navigator.clipboard?.writeText && window.isSecureContext) {
    try { await navigator.clipboard.writeText(value); return; } catch { /* fallback */ }
  }
  const active = document.activeElement;
  const area = document.createElement("textarea");
  area.value = value; area.setAttribute("readonly", "");
  area.style.position = "fixed"; area.style.top = "-1000px"; area.style.opacity = "0";
  document.body.appendChild(area); area.focus(); area.select();
  let ok = false;
  try { ok = document.execCommand("copy"); } catch { ok = false; }
  area.remove();
  if (active instanceof HTMLElement) active.focus();
  if (!ok) throw new Error("复制失败");
}

export function uniqueName(base: string, taken: string[] = []): string {
  const names = new Set(taken);
  if (!names.has(base)) return base;
  let index = 2;
  while (names.has(`${base}-${index}`)) index += 1;
  return `${base}-${index}`;
}

export const today = (): string => new Date().toISOString().slice(0, 10);
