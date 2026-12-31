// Admin console browser smoke: real server + real Chromium (playwright-core).
//
// Run from crates/rtflow-admin/ui:  npm run e2e
// Needs target/debug/rtflow-server (cargo build -p rtflow-server) and a
// Chromium binary: set CHROME_BIN, or install Playwright's chromium
// (`npx playwright-core install chromium`).
import { chromium } from "playwright-core";
import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const UI_ROOT = path.resolve(HERE, "..");
const REPO_ROOT = path.resolve(HERE, "../../../..");
const SERVER_BIN = process.env.RTFLOW_E2E_SERVER || path.join(REPO_ROOT, "target/debug/rtflow-server");
const AXE_SRC = fs.readFileSync(path.join(UI_ROOT, "node_modules/axe-core/axe.min.js"), "utf8");
const ROUTES = [
  ["overview", "概览"], ["live", "直播流"], ["vod", "点播"],
  ["config/paths", "路径"], ["config/keys", "推流密钥"], ["config/proxies", "RTSP 拉流"],
  ["config/srt", "SRT"], ["config/recordings", "录制"], ["testing", "测试体验"],
  ["system", "系统"], ["audit", "审计日志"], ["ha", "高可用集群"],
];

let failures = 0;
const ok = (name, detail = "") => console.log(`OK   ${name}${detail ? " :: " + detail : ""}`);
const fail = (name, error) => { failures += 1; console.log(`FAIL ${name} :: ${String(error).split("\n")[0].slice(0, 300)}`); };
const step = async (name, fn) => { try { const detail = await fn(); ok(name, detail || ""); } catch (error) { fail(name, error?.message || error); } };

function freePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

async function waitFor(url, timeoutMs = 30000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      if (response.ok) return;
    } catch { /* not up yet */ }
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error(`server did not answer ${url}`);
}

async function launchBrowser() {
  const args = ["--no-sandbox", "--disable-dev-shm-usage"];
  if (process.env.CHROME_BIN) return chromium.launch({ executablePath: process.env.CHROME_BIN, args });
  try { return await chromium.launch({ args }); } catch {
    // CI images often ship a system Chrome channel instead of Playwright's own build.
    return chromium.launch({ channel: process.env.RTFLOW_E2E_CHANNEL || "chrome", args });
  }
}

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "rtflow-admin-e2e-"));
const port = await freePort();
const base = `http://127.0.0.1:${port}`;
const configPath = path.join(tmp, "rtflow.toml");
fs.writeFileSync(configPath, [
  "[server]",
  `name = "admin-e2e"`, `state_dir = "${path.join(tmp, "state")}"`,
  "[log]", "level = " + JSON.stringify("error"), "format = " + JSON.stringify("text"),
  "[rtsp]", "enabled = false", "[rtmp]", "enabled = false", "[srt]", "enabled = false",
  "[webrtc]", "enabled = false", "[flv]", "enabled = false", "[hls]", "enabled = false",
  "[testing]", "enabled = false", "[recording]", "enabled = false",
  "[http]", `listen = "127.0.0.1:${port}"`, "admin = true",
  "admin_username = " + JSON.stringify("admin"), "admin_password = " + JSON.stringify("e2e-pass"),
  "",
].join("\n"));

if (!fs.existsSync(SERVER_BIN)) {
  console.error(`missing ${SERVER_BIN}; build it with: cargo build -p rtflow-server`);
  process.exit(2);
}
const server = spawn(SERVER_BIN, ["--config", configPath], { env: { ...process.env, RUST_LOG: "error" }, stdio: ["ignore", "ignore", "pipe"] });
let serverLog = "";
server.stderr.on("data", (chunk) => { serverLog += chunk.toString(); });
let browser;
try {
  await waitFor(`${base}/healthz`);
  browser = await launchBrowser();

  const desktop = await browser.newContext({ viewport: { width: 1440, height: 900 } });
  const page = await desktop.newPage();
  const pageErrors = [];
  const consoleErrors = [];
  page.on("pageerror", (error) => pageErrors.push(error.message.slice(0, 200)));
  page.on("console", (message) => { if (message.type() === "error") consoleErrors.push(message.text().slice(0, 200)); });

  await step("login", async () => {
    await page.goto(`${base}/admin/`);
    await page.fill("#login-user", "admin");
    await page.fill("#login-pass", "e2e-pass");
    await Promise.all([page.waitForSelector("#sidebar"), page.click("#login-form button[type=submit]")]);
    return "sidebar ready";
  });

  await page.addScriptTag({ content: AXE_SRC });
  await step("12 routes render with zero axe violations", async () => {
    const violations = [];
    for (const [route, heading] of ROUTES) {
      await page.evaluate((hash) => { location.hash = hash; }, `#/${route}`);
      await page.waitForFunction((text) => document.querySelector(".page-head h1")?.textContent?.includes(text), heading, { timeout: 15000 });
      await page.waitForTimeout(300);
      const result = await page.evaluate(() => window.axe.run(document, { resultTypes: ["violations"] }));
      for (const violation of result.violations) {
        violations.push(`${route}:${violation.id}(${violation.nodes.length})`);
      }
    }
    if (violations.length) throw new Error(violations.slice(0, 8).join(" "));
    return "12/12 clean";
  });

  await step("drawer dirty-guard: cancel, then abandon with Escape", async () => {
    await page.evaluate(() => { location.hash = "#/config/paths"; });
    await page.waitForFunction(() => document.querySelector(".page-head h1")?.textContent?.includes("路径"));
    await page.locator(".page-head button", { hasText: "新建路径" }).click();
    await page.waitForSelector(".drawer input[name=name]");
    await page.fill(".drawer input[name=name]", "e2e/dirty");
    await page.keyboard.press("Escape");
    await page.waitForSelector(".modal");
    const title = await page.locator(".modal h2").textContent();
    await page.locator(".modal-foot button", { hasText: "取消" }).first().click();
    await page.waitForTimeout(300);
    if (!(await page.locator(".drawer").count())) throw new Error("drawer closed after cancel");
    await page.keyboard.press("Escape");
    await page.waitForSelector(".modal");
    await page.locator(".modal-foot button", { hasText: "放弃" }).first().click();
    await page.waitForSelector(".drawer", { state: "detached" });
    return `confirm=${title?.trim()}`;
  });

  await step("command palette opens and closes with Escape", async () => {
    await page.keyboard.press("Control+k");
    await page.waitForSelector(".command-palette");
    await page.keyboard.press("Escape");
    await page.waitForSelector(".command-palette", { state: "detached" });
    return "ok";
  });

  await step("no page errors or console errors on desktop", async () => {
    if (pageErrors.length || consoleErrors.length) {
      throw new Error(JSON.stringify([...pageErrors, ...consoleErrors].slice(0, 5)));
    }
    return "0/0";
  });
  await desktop.close();

  const mobile = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  const phone = await mobile.newPage();
  await step("mobile: login, 12 routes without horizontal overflow, axe clean", async () => {
    await phone.goto(`${base}/admin/`);
    await phone.fill("#login-user", "admin");
    await phone.fill("#login-pass", "e2e-pass");
    await Promise.all([phone.waitForSelector("#sidebar"), phone.click("#login-form button[type=submit]")]);
    await phone.addScriptTag({ content: AXE_SRC });
    const overflow = [];
    const violations = [];
    for (const [route, heading] of ROUTES) {
      await phone.evaluate((hash) => { location.hash = hash; }, `#/${route}`);
      await phone.waitForFunction((text) => document.querySelector(".page-head h1")?.textContent?.includes(text), heading, { timeout: 15000 });
      await phone.waitForTimeout(250);
      const wide = await phone.evaluate(() => document.documentElement.scrollWidth > window.innerWidth + 1);
      if (wide) overflow.push(route);
      const result = await phone.evaluate(() => window.axe.run(document, { resultTypes: ["violations"] }));
      for (const violation of result.violations) violations.push(`${route}:${violation.id}(${violation.nodes.length})`);
    }
    if (overflow.length) throw new Error("overflow: " + overflow.join(","));
    if (violations.length) throw new Error(violations.slice(0, 8).join(" "));
    return "12/12";
  });
  await step("mobile: sidebar opens and navigates", async () => {
    await phone.locator(".menu-btn").click();
    await phone.waitForFunction(() => document.getElementById("sidebar")?.classList.contains("open"));
    await phone.locator("#sidebar a.nav-item", { hasText: "系统" }).click();
    await phone.waitForFunction(() => document.querySelector(".page-head h1")?.textContent?.includes("系统"));
    return "ok";
  });
  await mobile.close();
} catch (error) {
  failures += 1;
  console.error("FAIL e2e harness :: " + (error?.message || error));
  if (serverLog.trim()) console.error("server log:\n" + serverLog.trim().slice(-2000));
} finally {
  await browser?.close().catch(() => {});
  server.kill("SIGTERM");
  await new Promise((resolve) => { server.once("exit", resolve); setTimeout(resolve, 3000); });
  fs.rmSync(tmp, { recursive: true, force: true });
}
if (failures) { console.error(`${failures} e2e failure(s)`); process.exit(1); }
console.log("admin e2e: ok");
