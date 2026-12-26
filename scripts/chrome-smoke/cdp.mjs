// Minimal CDP driver: navigate, poll window.__result, optional screenshot.
// usage: node cdp.mjs <url> [screenshotPath] [timeoutSec]
const url = process.argv[2];
const shot = process.argv[3] || "";
const timeoutSec = Number(process.argv[4] || 60);
const targets = await (await fetch("http://127.0.0.1:9222/json/list")).json();
const target = targets.find((t) => t.type === "page");
if (!target) { console.error("no page target"); process.exit(2); }
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((resolve, reject) => { ws.addEventListener("open", resolve); ws.addEventListener("error", reject); });
let id = 0;
const pending = new Map();
ws.addEventListener("message", (ev) => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) { const p = pending.get(msg.id); pending.delete(msg.id); p(msg); }
});
function send(method, params = {}) {
  return new Promise((resolve) => { const i = ++id; pending.set(i, resolve); ws.send(JSON.stringify({id: i, method, params})); });
}
await send("Page.enable");
await send("Runtime.enable");
await send("Page.navigate", {url});
const deadline = Date.now() + timeoutSec * 1000;
let lastStatus = "?";
while (Date.now() < deadline) {
  const r = await send("Runtime.evaluate", {expression: "window.__result ? JSON.stringify(window.__result) : JSON.stringify({pending: window.__status || \"?\"})", returnByValue: true});
  const val = r.result && r.result.result ? r.result.result.value : undefined;
  if (typeof val === "string") {
    let parsed;
    try { parsed = JSON.parse(val); } catch { parsed = null; }
    if (parsed && parsed.pending !== undefined) {
      lastStatus = parsed.pending;
    } else if (parsed) {
      console.log("RESULT " + val);
      if (shot) {
        const s = await send("Page.captureScreenshot", {format: "png"});
        if (s.result && s.result.data) {
          const fs = await import("node:fs");
          fs.writeFileSync(shot, Buffer.from(s.result.data, "base64"));
          console.log("SCREENSHOT " + shot);
        }
      }
      ws.close();
      process.exit(parsed.ok ? 0 : 1);
    }
  }
  await new Promise((r2) => setTimeout(r2, 500));
}
console.log("TIMEOUT last=" + lastStatus);
ws.close();
process.exit(3);
