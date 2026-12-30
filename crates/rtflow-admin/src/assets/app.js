import { apiV1, setCsrf, setReadonly } from "./js/api.js";
import { icon } from "./js/icons.js";
import { esc } from "./js/format.js";
import { closeAllLayers, closeDialog, confirmDialog, copyText, hasOpenLayers, openCommandPalette, openDialog, toast, trapFocus } from "./js/ui.js";
import * as overview from "./js/pages/overview.js";
import * as live from "./js/pages/live.js";
import * as vod from "./js/pages/vod.js";
import * as paths from "./js/pages/paths.js";
import * as keys from "./js/pages/keys.js";
import * as proxies from "./js/pages/proxies.js";
import * as srt from "./js/pages/srt.js";
import * as recordings from "./js/pages/recordings.js";
import * as system from "./js/pages/system.js";
import * as testing from "./js/pages/testing.js";
import * as audit from "./js/pages/audit.js";
import * as ha from "./js/pages/ha.js";

const BASE = window.__ADMIN_BASE__ || "/admin";
const app = document.getElementById("app");
const content = () => document.getElementById("page-content");
const routes = {
  overview: { page: overview, group: "运行", label: "概览" },
  live: { page: live, group: "运行", label: "直播流" },
  vod: { page: vod, group: "运行", label: "点播" },
  "config/paths": { page: paths, group: "配置", label: "路径" },
  "config/keys": { page: keys, group: "配置", label: "推流密钥" },
  "config/proxies": { page: proxies, group: "配置", label: "RTSP 拉流" },
  "config/srt": { page: srt, group: "配置", label: "SRT" },
  "config/recordings": { page: recordings, group: "配置", label: "录制" },
  testing: { page: testing, group: "系统", label: "测试体验" },
  system: { page: system, group: "系统", label: "系统" },
  audit: { page: audit, group: "系统", label: "审计日志" },
  ha: { page: ha, group: "系统", label: "高可用" },
};
const state = { session: null, route: "overview", loading: false, counts: { live: 0, proxies: 0, srt: 0 } };
let pageCleanup = null;
let pageDataRefresh = null;
let pageController = null;
let navSeq = 0;

const navGroups = [
  ["运行", [["overview", "概览"], ["live", "直播流"], ["vod", "点播"]]],
  ["配置", [["config/paths", "路径"], ["config/keys", "推流密钥"], ["config/proxies", "RTSP 拉流"], ["config/srt", "SRT"], ["config/recordings", "录制"]]],
  ["系统", [["testing", "测试体验"], ["system", "系统"], ["audit", "审计日志"], ["ha", "高可用"]]],
];
const navIcons = { overview: "overview", live: "live", vod: "vod", "config/paths": "paths", "config/keys": "keys", "config/proxies": "proxy", "config/srt": "srt", "config/recordings": "record", testing: "test", system: "system", audit: "audit", ha: "ha" };

async function refreshCounts() {
  try {
    const [overview, proxies, pulls, pushes] = await Promise.all([
      apiV1("/overview"), apiV1("/proxies"), apiV1("/srt/pulls"), apiV1("/srt/pushes"),
    ]);
    state.counts = {
      live: Number(overview.mounts || 0),
      proxies: (proxies.proxies || []).length,
      srt: (pulls.items || []).length + (pushes.items || []).length,
    };
    for (const [key, value] of Object.entries(state.counts)) {
      const node = document.querySelector(`[data-nav-count="${key}"]`);
      if (node) node.textContent = value || "";
    }
  } catch (_) { /* counts are best effort */ }
}

function currentRoute() {
  let route = (location.hash || "").replace(/^#\/?/, "").split("?")[0];
  if (route === "control") route = "config/paths";
  if (routes[route]) return route;
  if (route && location.hash) history.replaceState(null, "", "#/overview");
  return "overview";
}

function theme() {
  const value = localStorage.getItem("rtflow-theme") || "dark";
  return ["dark", "light", "system"].includes(value) ? value : "dark";
}
function resolveTheme(value) {
  if (value !== "system") return value;
  return window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark";
}
function applyTheme(value) {
  const preference = ["dark", "light", "system"].includes(value) ? value : "dark";
  document.documentElement.dataset.theme = resolveTheme(preference);
  document.documentElement.dataset.themePref = preference;
  localStorage.setItem("rtflow-theme", preference);
}
window.matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => {
  if (theme() === "system") applyTheme("system");
});
applyTheme(theme());
function density() { return localStorage.getItem("rtflow-density") || "comfortable"; }
function applyDensity(value) {
  document.documentElement.dataset.density = value;
  localStorage.setItem("rtflow-density", value);
}
applyDensity(density());
function sidebarCollapsed() { return localStorage.getItem("rtflow-sidebar") === "collapsed"; }
function isNarrowLayout() { return window.matchMedia("(max-width: 820px)").matches; }
function syncSidebarToggle() {
  const button = document.querySelector("[data-menu]");
  if (!button) return;
  if (isNarrowLayout()) {
    button.setAttribute("aria-label", "打开菜单");
    button.title = "打开菜单";
    button.setAttribute("aria-expanded", String(document.getElementById("sidebar")?.classList.contains("open") || false));
    return;
  }
  const collapsed = document.documentElement.dataset.sidebar === "collapsed";
  button.setAttribute("aria-label", collapsed ? "展开侧栏" : "收起侧栏");
  button.title = collapsed ? "展开侧栏" : "收起侧栏";
  button.setAttribute("aria-expanded", String(!collapsed));
}
function applySidebar(collapsed) {
  document.documentElement.dataset.sidebar = collapsed ? "collapsed" : "open";
  localStorage.setItem("rtflow-sidebar", collapsed ? "collapsed" : "open");
  syncSidebarToggle();
}
applySidebar(sidebarCollapsed());

async function boot() {
  try {
    const session = await apiV1("/session");
    if (!session.authenticated) return renderLogin();
    state.session = session;
    setReadonly(session.readonly);
    setCsrf(session.csrf);
    renderShell();
    await navigate();
    refreshCounts();
  } catch (error) {
    renderLogin(error.message);
  }
}

function renderLogin(message = "", username = "") {
  setReadonly(false);
  if (pageCleanup) { try { pageCleanup(); } catch (_) {} pageCleanup = null; }
  pageDataRefresh = null;
  pageController?.abort();
  closeAllLayers();
  document.title = `登录 · ${state.session?.title || "rtflow"}`;
  app.innerHTML = `<main class="login-wrap"><div class="login-shell">
    <section class="login-aside">
      <div class="brand"><span class="brand-logo">R</span><span>${esc(state.session?.title || "rtflow")}</span></div>
      <span class="login-kicker">CONTROL PLANE</span>
      <h2>流媒体控制台</h2>
      <p>从一个界面管理发布、播放、录制与回源，掌握每条流的运行状态。</p>
      <ul class="login-points">
        <li><b>多协议</b><span>RTSP · RTMP · SRT · HLS · WebRTC</span></li>
        <li><b>运行可观测</b><span>实时吞吐、异常与审计记录</span></li>
        <li><b>安全可控</b><span>推流密钥、路径策略与只读模式</span></li>
      </ul>
      <div class="login-aside-foot">SELF-HOSTED · ${esc(location.host)}</div>
    </section>
    <section class="login-card">
      <div class="brand login-mobile-brand"><span class="brand-logo">R</span><span>${esc(state.session?.title || "rtflow")}</span></div>
      <h1>登录</h1><p class="sub">使用管理员账号进入控制台。</p>
      <form id="login-form" class="stack">
        ${message ? `<div class="form-error">${esc(message)}</div>` : ""}
        <div class="field"><label for="login-user">用户名</label><input class="input" id="login-user" name="username" autocomplete="username" required autofocus value="${esc(username)}"></div>
        <div class="field"><label for="login-pass">密码</label><div class="password-field"><input class="input" id="login-pass" name="password" type="password" autocomplete="current-password" required><button type="button" class="password-toggle" data-toggle-password aria-label="显示密码">${icon("eye")}</button></div></div>
        <button class="btn primary block" type="submit">登录</button>
      </form>
      <div class="login-foot"><span>rtflow admin</span><span class="login-hint">登录后按 <kbd>?</kbd> 查看快捷键</span></div>
    </section>
  </div></main>`;
  const form = document.getElementById("login-form");
  const password = form.querySelector("#login-pass");
  const toggle = form.querySelector("[data-toggle-password]");
  toggle.onclick = () => {
    const show = password.type === "password";
    password.type = show ? "text" : "password";
    toggle.innerHTML = icon(show ? "eyeOff" : "eye");
    toggle.setAttribute("aria-label", show ? "隐藏密码" : "显示密码");
    password.focus();
  };
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = form.querySelector("button");
    button.disabled = true;
    button.classList.add("loading");
    button.textContent = "登录中…";
    button.setAttribute("aria-busy", "true");
    try {
      await apiV1("/login", { method: "POST", body: { username: form.username.value, password: form.password.value } });
      await boot();
    } catch (error) {
      renderLogin(error.message, form.username.value);
    }
  });
}

function navCount(route) {
  if (route === "live") return `<span class="count" data-nav-count="live">${state.counts.live || ""}</span>`;
  if (route === "config/proxies") return `<span class="count" data-nav-count="proxies">${state.counts.proxies || ""}</span>`;
  if (route === "config/srt") return `<span class="count" data-nav-count="srt">${state.counts.srt || ""}</span>`;
  return "";
}

let shellListenersInstalled = false;
function ensureShellListeners() {
  if (shellListenersInstalled) return;
  shellListenersInstalled = true;
  const closeSidebarMobile = (restoreFocus) => {
    const sidebar = document.getElementById("sidebar");
    if (!sidebar?.classList.contains("open")) return;
    sidebar.classList.remove("open");
    document.body.classList.remove("nav-open");
    syncSidebarToggle();
    if (restoreFocus && sidebar.contains(document.activeElement)) document.querySelector("[data-menu]")?.focus();
  };
  const closeUserMenu = (restoreFocus) => {
    const popover = document.querySelector("[data-user-popover]");
    const userButton = document.querySelector("[data-user-menu]");
    if (!popover || popover.hidden) return;
    popover.hidden = true;
    userButton?.setAttribute("aria-expanded", "false");
    if (restoreFocus) userButton?.focus();
  };
  document.addEventListener("keydown", (event) => { if (event.key === "Escape") closeSidebarMobile(true); });
  window.matchMedia("(max-width: 820px)").addEventListener("change", () => { closeSidebarMobile(false); syncSidebarToggle(); });
  document.addEventListener("click", () => closeUserMenu(false));
  document.addEventListener("keydown", (event) => { if (event.key === "Escape") closeUserMenu(true); });
}

function renderShell() {
  app.innerHTML = `<div class="layout">
    <aside class="sidebar" id="sidebar" aria-label="主导航">
      <a class="brand" href="#/overview" aria-label="返回概览"><span class="brand-logo">R</span><span>rtflow</span></a>
      ${navGroups.map(([label, items]) => `<nav class="nav-group" aria-label="${label}">
        <div class="nav-label">${label}</div>
        ${items.map(([route, text]) => `<a class="nav-item" data-route="${route}" href="#/${route}" title="${esc(text)}">${icon(navIcons[route] || "overview")}<span>${text}</span>${navCount(route)}</a>`).join("")}
      </nav>`).join("")}
      <div class="sidebar-foot"><span>rtflow ${esc(state.session?.version || "")}</span><span>${state.session?.readonly ? "只读模式" : "管理模式"}</span></div>
    </aside>
    <button class="sidebar-backdrop" data-sidebar-backdrop aria-label="关闭菜单"></button>
    <div class="main">
      <header class="topbar">
        <button class="btn ghost small menu-btn" data-menu aria-label="打开菜单" aria-controls="sidebar" aria-expanded="false">${icon("menu")}</button>
        <div class="crumbs" id="crumbs" role="navigation" aria-label="面包屑"></div>
        <div class="top-actions">
          <button class="command-trigger" data-command-open aria-label="打开命令面板" aria-haspopup="dialog" aria-keyshortcuts="Control+K Meta+K">${icon("search")}<span>搜索</span><kbd>Ctrl K</kbd></button>
          <a class="health" href="#/system" title="查看系统状态" data-health><span class="dot ok"></span><span data-health-label aria-live="polite">运行中</span></a>
          <button class="user-chip" data-user-menu aria-haspopup="menu" aria-expanded="false"><span class="avatar">${esc((state.session?.username || "A").slice(0, 1).toUpperCase())}</span><span>${esc(state.session?.username || "admin")}</span><span class="chev">▾</span></button>
          <div class="user-popover" data-user-popover role="menu" aria-label="用户菜单" hidden>
            <div class="user-popover-head"><b>${esc(state.session?.username || "admin")}</b><span>${state.session?.readonly ? "只读模式" : "管理员"}</span></div>
            <button role="menuitem" data-user-theme><span>外观</span><b data-label-theme></b></button>
            <button role="menuitem" data-user-density><span>表格密度</span><b data-label-density></b></button>
            <button role="menuitem" data-user-time><span>时间显示</span><b data-label-time></b></button>
            <button role="menuitem" data-user-save-view><span>保存当前视图</span><b>★</b></button>
            <button role="menuitem" data-user-manage-views><span>管理视图</span><b>☆</b></button>
            <button role="menuitem" data-user-shortcuts><span>键盘快捷键</span><b>?</b></button>
            <button data-user-logout class="danger"><span>退出登录</span></button>
          </div>
        </div>
      </header>
      <main class="content" id="content"><div id="page-content"></div></main>
      <div class="sr-only" aria-live="polite" data-page-announcer></div>
    </div>
  </div>`;
  const sidebar = document.getElementById("sidebar");
  const menuButton = app.querySelector("[data-menu]");
  const setSidebar = (open, restoreFocus = false) => {
    sidebar.classList.toggle("open", open);
    document.body.classList.toggle("nav-open", open);
    syncSidebarToggle();
    if (open) requestAnimationFrame(() => sidebar.querySelector("[data-route]")?.focus());
    else if (restoreFocus && sidebar.contains(document.activeElement)) menuButton.focus();
  };
  app.querySelectorAll("[data-route]").forEach((link) => link.addEventListener("click", () => setSidebar(false)));
  menuButton.onclick = () => {
    if (isNarrowLayout()) setSidebar(!sidebar.classList.contains("open"));
    else applySidebar(document.documentElement.dataset.sidebar !== "collapsed");
  };
  app.querySelector("[data-sidebar-backdrop]").onclick = () => setSidebar(false, true);
  sidebar.addEventListener("keydown", (event) => trapFocus(sidebar, event));
  ensureShellListeners();
  app.querySelector("[data-command-open]").onclick = () => openPalette();
  syncSidebarToggle();
  const popover = app.querySelector("[data-user-popover]");
  const userButton = app.querySelector("[data-user-menu]");
  const syncMenu = () => {
    const themeLabel = app.querySelector("[data-label-theme]");
    const densityLabel = app.querySelector("[data-label-density]");
    const timeLabel = app.querySelector("[data-label-time]");
    if (themeLabel) themeLabel.textContent = document.documentElement.dataset.themePref === "system" ? `系统 · ${document.documentElement.dataset.theme === "light" ? "浅色" : "深色"}` : document.documentElement.dataset.theme === "light" ? "浅色" : "深色";
    if (densityLabel) densityLabel.textContent = document.documentElement.dataset.density === "compact" ? "紧凑" : "舒适";
    if (timeLabel) timeLabel.textContent = localStorage.getItem("rtflow-time") === "relative" ? "相对" : "绝对";
  };
  const closeMenu = (restoreFocus = false) => {
    const wasOpen = !popover.hidden;
    popover.hidden = true;
    userButton.setAttribute("aria-expanded", "false");
    if (wasOpen && restoreFocus) userButton.focus();
  };
  userButton.onclick = (event) => {
    event.stopPropagation();
    popover.hidden = !popover.hidden;
    userButton.setAttribute("aria-expanded", String(!popover.hidden));
    syncMenu();
    if (!popover.hidden) requestAnimationFrame(() => popover.querySelector('[role="menuitem"]')?.focus());
  };
  popover.onclick = (event) => event.stopPropagation();
  app.querySelector("[data-user-theme]").onclick = () => {
    const current = theme();
    applyTheme(current === "dark" ? "light" : current === "light" ? "system" : "dark");
    syncMenu();
  };
  app.querySelector("[data-user-density]").onclick = () => { applyDensity(document.documentElement.dataset.density === "compact" ? "comfortable" : "compact"); syncMenu(); };
  app.querySelector("[data-user-time]").onclick = () => { closeMenu(); toggleTimeDisplay(); };
  app.querySelector("[data-user-save-view]").onclick = () => { closeMenu(); saveCurrentView(); };
  app.querySelector("[data-user-manage-views]").onclick = () => { closeMenu(); manageViews(); };
  app.querySelector("[data-user-shortcuts]").onclick = () => { closeMenu(); openShortcuts(); };
  app.querySelector("[data-user-logout]").onclick = async () => {
    try { await apiV1("/logout", { method: "POST" }); } catch (_) {}
    state.session = null;
    renderLogin();
  };
}

function setCrumbs(route) {
  const info = routes[route];
  const crumbs = document.getElementById("crumbs");
  if (!crumbs) return;
  crumbs.innerHTML = `<span>${info.group}</span><span>/</span><b>${info.label}</b>`;
  document.title = `${info.label} · ${state.session?.title || "rtflow"}`;
  app.querySelectorAll("[data-route]").forEach((link) => {
    const active = link.dataset.route === route;
    link.classList.toggle("active", active);
    if (active) link.setAttribute("aria-current", "page"); else link.removeAttribute("aria-current");
  });
}

async function navigate(options = {}) {
  if (!state.session) return;
  if (pageCleanup) { try { pageCleanup(); } catch (_) {} pageCleanup = null; }
  pageDataRefresh = null;
  pageController?.abort();
  pageController = new AbortController();
  const sequence = ++navSeq;
  const route = currentRoute();
  const routeChanged = state.route !== route;
  state.route = route;
  setCrumbs(route);
  const contentEl = document.getElementById("content");
  if (contentEl) contentEl.dataset.printTitle = routes[route].label;
  const previous = content();
  if (!previous) return;
  const focus = options.keepFocus && document.activeElement && previous.contains(document.activeElement)
    ? { placeholder: document.activeElement.placeholder, start: document.activeElement.selectionStart }
    : null;
  const contentNode = document.getElementById("content");
  contentNode?.setAttribute("aria-busy", "true");
  if (!options.silent && (routeChanged || !previous.querySelector("[data-page]"))) {
    previous.innerHTML = `<div class="stack"><div class="skeleton" style="height:72px"></div><div class="skeleton" style="height:300px"></div></div>`;
  }
  const scrollTop = previous.scrollTop;
  const ctx = {
    reload: (opts = {}) => navigate(Object.assign({ keepFocus: true, silent: true }, opts)),
    // Pages register their in-place data refresh here; the shell gates
    // automatic polling so no dialog/drawer ever has its underlying page
    // swapped out while it is open.
    setRefresh(fn) { pageDataRefresh = fn; },
    autoRefresh() {
      if (document.hidden || hasOpenLayers() || !pageDataRefresh) return;
      try {
        pageDataRefresh();
        window.dispatchEvent(new CustomEvent("rtflow:data-changed"));
      } catch (_) { /* next tick retries */ }
    },
    signal: pageController.signal,
    toast,
    readonly: Boolean(state.session?.readonly),
  };
  try {
    const view = await routes[route].page.render(new URLSearchParams((location.hash.split("?")[1] || "")), ctx);
    if (sequence !== navSeq) return;
    const target = document.createElement("div");
    target.id = "page-content";
    target.innerHTML = `<div data-page><div class="page-head"><div><h1>${esc(view.title)}</h1>${view.subtitle ? `<p>${esc(view.subtitle)}</p>` : ""}</div>${view.actions ? `<div class="actions">${view.actions}</div>` : ""}</div>${view.html || ""}</div>`;
    if (previous.isConnected) previous.replaceWith(target);
    else document.getElementById("content")?.appendChild(target);
    target.scrollTop = scrollTop;
    contentNode?.setAttribute("aria-busy", "false");
    if (routeChanged) {
      const announcer = document.querySelector("[data-page-announcer]");
      if (announcer) announcer.textContent = `${routes[route].label} 页面`;
    }
    const cleanup = view.mount?.(target, ctx);
    if (typeof cleanup === "function") pageCleanup = cleanup;
    if (focus?.placeholder) {
      const input = [...target.querySelectorAll("input")].find((element) => element.placeholder === focus.placeholder);
      if (input) { input.focus(); try { input.setSelectionRange(focus.start, focus.start); } catch (_) {} }
    }
  } catch (error) {
    if (sequence !== navSeq) return;
    contentNode?.setAttribute("aria-busy", "false");
    previous.innerHTML = `<div class="error-banner" role="alert">${esc(error.message)}<button class="btn small" data-retry>重试</button></div>`;
    previous.querySelector("[data-retry]").onclick = () => navigate();
  }
}

function isTyping(event) {
  const target = event.target;
  return target instanceof HTMLElement
    && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName));
}

function exportCurrentView() {
  const button = document.querySelector(
    "[data-action=export],[data-live-export],[data-vod-export],[data-rec-export],[data-proxy-export],[data-srt-export],[data-audit-export]"
  );
  if (button) { button.click(); return true; }
  toast("当前页面不支持导出", "bad");
  return false;
}

function clearCurrentFilters() {
  const reset = document.querySelector(
    "[data-path-reset],[data-key-reset],[data-srt-reset],[data-vod-reset],[data-live-reset],[data-proxy-reset],[data-rec-reset],[data-audit-reset]"
  );
  if (reset && !reset.hidden) { reset.click(); return; }
  toast("当前页面没有可清除的筛选", "bad");
}

function focusPageSearch() {
  const input = document.querySelector(
    "[data-live-search],[data-path-search],[data-key-search],[data-proxy-search],[data-srt-search],[data-vod-search],[data-rec-search],[data-audit-search]"
  );
  if (input) { input.focus(); input.select?.(); }
}

function toggleTimeDisplay() {
  localStorage.setItem("rtflow-time", localStorage.getItem("rtflow-time") === "relative" ? "absolute" : "relative");
  // Prefer the page's in-place data refresh over a full navigation so
  // scroll position, focus and expanded details survive the preference change.
  if (pageDataRefresh) pageDataRefresh();
  else navigate({ silent: true });
}
function openShortcuts() {
  const row = (keys, description) => `<div class="shortcut-row"><span>${keys.map((key) => `<kbd>${esc(key)}</kbd>`).join(" ")}</span><span>${esc(description)}</span></div>`;
  openDialog({
    title: "键盘快捷键",
    body: `<div class="shortcut-list">
      ${row(["Ctrl", "K"], "打开命令面板")}
      ${row(["/"], "聚焦当前页面搜索")}
      ${row(["↑", "↓"], "命令面板中选择")}
      ${row(["Enter"], "执行命令")}
      ${row(["Ctrl", "E"], "导出当前视图")}
      ${row(["R"], "刷新当前页面")}
      ${row(["Esc"], "关闭对话框 / 抽屉 / 侧栏")}
      ${row(["?"], "打开本帮助")}
    </div>`,
    footer: `<button class="btn" data-close-dialog>关闭</button>`,
  });
}

async function refreshHealth() {
  if (!state.session) return;
  const node = document.querySelector("[data-health]");
  if (!node) return;
  try {
    const response = await fetch("/healthz", { cache: "no-store" });
    const ok = response.ok;
    node.querySelector(".dot").className = `dot ${ok ? "ok" : "bad"}`;
    const label = node.querySelector("[data-health-label]");
    if (label) label.textContent = ok ? "运行中" : "异常";
    node.title = ok ? "服务运行正常" : "健康检查失败";
    node.setAttribute("aria-label", node.title);
  } catch (_) {
    node.querySelector(".dot").className = "dot bad";
    const label = node.querySelector("[data-health-label]");
    if (label) label.textContent = "异常";
    node.title = "无法连接服务";
    node.setAttribute("aria-label", node.title);
  }
}
window.addEventListener("online", () => { refreshHealth(); });
setInterval(() => { if (!document.hidden && state.session) refreshHealth(); }, 30000);

function savedViews() {
  try { return JSON.parse(localStorage.getItem("rtflow-views") || "[]"); } catch (_) { return []; }
}

function parseImportedViews(parsed) {
  if (!Array.isArray(parsed)) throw new Error("format");
  const clean = parsed
    .filter((view) => view && typeof view.name === "string" && view.name.trim() && typeof view.hash === "string" && view.hash.startsWith("#/"))
    .map((view) => ({ name: view.name.trim().slice(0, 40), hash: view.hash, ts: Number(view.ts) || Date.now() }))
    .filter((view, index, list) => list.findIndex((item) => item.name === view.name) === index)
    .filter((view) => {
      const route = view.hash.replace(/^#\//, "").split("?")[0];
      return route === "control" || Boolean(routes[route]);
    })
    .slice(0, 12);
  if (!clean.length) throw new Error("empty");
  return clean;
}

function exportViewsFile() {
  const views = savedViews();
  if (!views.length) { toast("还没有可导出的视图", "bad"); return; }
  const blob = new Blob([JSON.stringify(views, null, 2)], { type: "application/json" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = `rtflow-views-${new Date().toISOString().slice(0, 10)}.json`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  toast("视图已导出", "ok");
}

function importViewsFile() {
  const input = document.createElement("input");
  input.type = "file";
  input.accept = "application/json,.json";
  input.hidden = true;
  input.onchange = async () => {
    const file = input.files?.[0];
    input.remove();
    if (!file) return;
    if (file.size > 256 * 1024) { toast("导入失败：文件超过 256 KB", "bad"); return; }
    try {
      const clean = parseImportedViews(JSON.parse(await file.text()));
      const merged = [...clean, ...savedViews().filter((view) => !clean.some((item) => item.name === view.name))].slice(0, 12);
      localStorage.setItem("rtflow-views", JSON.stringify(merged));
      toast(`已导入 ${clean.length} 个视图`, "ok");
      manageViews();
    } catch (_) { toast("导入失败：文件格式不正确", "bad"); }
  };
  document.body.appendChild(input);
  input.click();
}

function manageViews() {
  closeDialog();
  const views = savedViews();
  const rows = views.map((view, index) => `<div class="view-row">
      <div><button class="link-cell" data-open-view="${index}" title="打开视图">${esc(view.name)}</button><button class="cell-sub mono view-hash" data-copy-view="${index}" title="复制链接">${esc(view.hash)}</button></div>
      <div class="row-actions"><button class="btn small ghost" data-move-view="${index}" data-dir="-1" aria-label="上移" ${index === 0 ? "disabled" : ""}>↑</button><button class="btn small ghost" data-move-view="${index}" data-dir="1" aria-label="下移" ${index === views.length - 1 ? "disabled" : ""}>↓</button><button class="btn small ghost" data-rename-view="${index}">重命名</button><button class="btn small danger" data-delete-view="${index}">删除</button></div>
    </div>`).join("");
  const body = rows ? `<div class="view-list">${rows}</div>` : `<div class="note">还没有保存的视图。在命令面板中选择“保存当前视图”。</div>`;
  const footer = `<button class="btn ghost" data-import-views>导入</button>${rows ? `<button class="btn ghost" data-export-views>导出</button><button class="btn danger ghost" data-clear-views>清空全部</button>` : ""}<button class="btn" data-close-dialog>关闭</button>`;
  openDialog({
    title: "保存的视图",
    body,
    footer,
    onMount(root) {
      root.querySelector("[data-import-views]").onclick = importViewsFile;
      root.querySelector("[data-export-views]")?.addEventListener("click", exportViewsFile);
      root.querySelectorAll("[data-copy-view]").forEach((button) => button.onclick = async () => {
        const view = savedViews()[Number(button.dataset.copyView)];
        if (!view) return;
        try { await copyText(`${location.origin}${location.pathname}${view.hash}`); toast("视图链接已复制", "ok"); }
        catch (_) { toast("复制失败", "bad"); }
      });
      root.querySelectorAll("[data-open-view]").forEach((button) => button.onclick = () => {
        const view = savedViews()[Number(button.dataset.openView)];
        if (!view) return;
        closeDialog();
        location.hash = view.hash;
      });
      root.querySelectorAll("[data-move-view]").forEach((button) => button.onclick = () => {
        const list = savedViews();
        const index = Number(button.dataset.moveView);
        const target = index + Number(button.dataset.dir);
        if (!list[index] || !list[target]) return;
        [list[index], list[target]] = [list[target], list[index]];
        localStorage.setItem("rtflow-views", JSON.stringify(list));
        manageViews();
      });
      root.querySelectorAll("[data-rename-view]").forEach((button) => button.onclick = () => {
        const list = savedViews();
        const index = Number(button.dataset.renameView);
        const current = list[index];
        if (!current) return;
        openDialog({
          title: "重命名视图",
          body: `<div class="field"><label for="view-rename">视图名称</label><input class="input" id="view-rename" maxlength="40" value="${esc(current.name)}" autofocus></div>`,
          footer: `<button class="btn" data-close-dialog>取消</button><button class="btn primary" data-rename-save>保存</button>`,
          onMount(dialog) {
            const input = dialog.querySelector("#view-rename");
            const save = () => {
              const name = input.value.trim();
              if (!name) { toast("请输入视图名称", "bad"); return; }
              if (savedViews().some((view, i) => i !== index && view.name === name)) { toast("视图名称已存在", "bad"); return; }
              const next = savedViews();
              next[index] = { ...next[index], name };
              localStorage.setItem("rtflow-views", JSON.stringify(next));
              closeDialog();
              toast("视图已重命名", "ok");
              manageViews();
            };
            dialog.querySelector("[data-rename-save]").onclick = save;
            input.addEventListener("keydown", (event) => { if (event.key === "Enter") { event.preventDefault(); save(); } });
            requestAnimationFrame(() => { input.focus(); input.select(); });
          },
        });
      });
      root.querySelectorAll("[data-delete-view]").forEach((button) => button.onclick = () => {
        const next = savedViews();
        next.splice(Number(button.dataset.deleteView), 1);
        localStorage.setItem("rtflow-views", JSON.stringify(next));
        toast("视图已删除", "ok");
        manageViews();
      });
      root.querySelector("[data-clear-views]")?.addEventListener("click", async () => {
        if (!await confirmDialog({ title: "清空视图", message: "删除全部保存的视图？", confirmLabel: "清空", danger: true })) return;
        localStorage.removeItem("rtflow-views");
        toast("视图已清空", "ok");
        manageViews();
      });
    },
  });
}

function saveCurrentView() {
  const route = currentRoute();
  const hash = location.hash || `#/${route}`;
  const suggested = `${routes[route]?.label || route} 视图`;
  openDialog({
    title: "保存当前视图",
    body: `<div class="field"><label for="view-name">视图名称</label><input class="input" id="view-name" maxlength="40" value="${esc(suggested)}" autofocus></div>
      <div class="note">保存当前页面与筛选条件：<span class="mono">${esc(hash)}</span></div>`,
    footer: `<button class="btn" data-close-dialog>取消</button><button class="btn primary" data-view-save>保存</button>`,
    onMount(root) {
      const input = root.querySelector("#view-name");
      const save = () => {
        const name = input.value.trim();
        if (!name) { toast("请输入视图名称", "bad"); input.focus(); return; }
        const views = savedViews().filter((view) => view.name !== name);
        views.unshift({ name, hash, route, ts: Date.now() });
        localStorage.setItem("rtflow-views", JSON.stringify(views.slice(0, 12)));
        closeDialog();
        toast(`视图“${name}”已保存`, "ok");
      };
      root.querySelector("[data-view-save]").onclick = save;
      input.addEventListener("keydown", (event) => { if (event.key === "Enter") { event.preventDefault(); save(); } });
      requestAnimationFrame(() => { input.focus(); input.select(); });
    },
  });
}

function openPalette() {
  // Resolve current-page controls at invocation time: silent data refreshes
  // may rebuild the toolbar while the palette is open.
  const filters = [...document.querySelectorAll(".toolbar .seg button")].map((button, index) => ({
    label: `筛选 · ${button.textContent.trim()}`, hint: "当前页面", icon: "filter", group: "筛选", keywords: "filter",
    run: () => document.querySelectorAll(".toolbar .seg button")[index]?.click(),
  }));
  const sorts = [...document.querySelectorAll(".panel [data-sort]")].map((button, index) => ({
    label: `排序 · ${button.textContent.replace(/[↕↑↓]/g, "").trim()}`, hint: "当前页面", icon: "sort", group: "排序", keywords: "sort",
    run: () => document.querySelectorAll(".panel [data-sort]")[index]?.click(),
  }));
  const paging = [];
  if (document.querySelector("[data-audit-prev]") && !document.querySelector("[data-audit-prev]").disabled)
    paging.push({ label: "分页 · 上一页", hint: "审计日志", icon: "prev", group: "分页", run: () => document.querySelector("[data-audit-prev]")?.click() });
  if (document.querySelector("[data-audit-next]") && !document.querySelector("[data-audit-next]").disabled)
    paging.push({ label: "分页 · 下一页", hint: "审计日志", icon: "next", group: "分页", run: () => document.querySelector("[data-audit-next]")?.click() });
  const views = savedViews().map((view) => ({
    label: `视图 · ${view.name}`, hint: view.hash, icon: "star", group: "视图", keywords: "saved view 收藏",
    run: () => { location.hash = view.hash; },
  }));
  const pages = Object.entries(routes).map(([route, info]) => ({
    label: info.label, hint: `${info.group} / ${info.label}`, icon: "chevron", group: "页面",
    keywords: route,
    run: () => { location.hash = `#/${route}`; },
  }));
  const actions = [
    { label: "刷新当前页面", hint: "重新加载当前数据", icon: "refresh", shortcut: "R", group: "操作", run: () => navigate({ silent: true }) },
    { label: "保存当前视图", hint: "保存页面与筛选条件到本地", icon: "star", group: "操作", run: () => saveCurrentView() },
    { label: "清除当前筛选", hint: "搜索与状态恢复默认", icon: "close", group: "操作", run: () => clearCurrentFilters() },
    { label: "管理保存的视图", hint: "查看或删除本地视图", icon: "bookmark", group: "操作", run: () => manageViews() },
    { label: "导入视图", hint: "从 JSON 合并筛选视图", icon: "import", group: "操作", run: () => importViewsFile() },
    { label: "导出视图", hint: "下载 JSON 备份", icon: "export", group: "操作", run: () => exportViewsFile() },
    { label: "导出当前视图", hint: "CSV（当前页面支持时）", icon: "export", group: "操作", run: () => exportCurrentView() },
    { label: "切换深浅主题", hint: "深色 / 浅色 / 跟随系统", icon: "theme", group: "操作", run: () => applyTheme(theme() === "dark" ? "light" : theme() === "light" ? "system" : "dark") },
    { label: "主题跟随系统", hint: "随操作系统浅色/深色切换", icon: "theme", group: "操作", run: () => applyTheme("system") },
    { label: "切换表格密度", hint: "舒适 / 紧凑", icon: "density", group: "操作", run: () => applyDensity(document.documentElement.dataset.density === "compact" ? "comfortable" : "compact") },
    { label: "切换时间显示", hint: localStorage.getItem("rtflow-time") === "relative" ? "当前：相对时间" : "当前：绝对时间", icon: "time", group: "操作", run: () => toggleTimeDisplay() },
    { label: "键盘快捷键", hint: "查看可用快捷键", icon: "help", shortcut: "?", group: "操作", run: () => openShortcuts() },
    { label: "复制当前页面地址", hint: "复制带 hash 的链接", icon: "copy", group: "操作", run: async () => {
      try { await copyText(location.href); toast("链接已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
    } },
    { label: "退出登录", hint: "结束当前管理员会话", icon: "logout", group: "操作", run: async () => {
      try { await apiV1("/logout", { method: "POST" }); } catch (_) {}
      state.session = null; renderLogin();
    } },
  ];
  const compose = (resources) => [...pages, ...views, ...(resources || []), ...actions, ...filters, ...sorts, ...paging];
  const palette = openCommandPalette(compose(paletteResources));
  if (paletteResources && Date.now() - paletteFetchedAt < PALETTE_TTL_MS) return;
  (async () => {
    try {
      paletteResources = await loadPaletteResources();
      paletteFetchedAt = Date.now();
      palette.setCommands(compose(paletteResources));
    } catch (_) { /* static commands remain available */ }
  })();
}

const PALETTE_TTL_MS = 10000;
let paletteResources = null;
let paletteFetchedAt = 0;
window.addEventListener("rtflow:data-changed", () => { paletteFetchedAt = 0; });

async function loadPaletteResources() {
  const [streams, vods, paths] = await Promise.all([
    apiV1("/streams").then((payload) => payload.items || payload || []),
    apiV1("/vods").then((payload) => payload.items || payload || []),
    apiV1("/paths/config").then((payload) => Array.isArray(payload) ? payload : payload.items || []),
  ]);
  return [
    ...streams.slice(0, 8).map((stream) => ({
      label: `流 · ${stream.name}`, hint: `${stream.path} · ${stream.video?.codec || "媒体"}`, icon: "live", group: "直播流", keywords: "live stream",
      run: () => { location.hash = `#/live?q=${encodeURIComponent(stream.path)}`; },
    })),
    ...paths.slice(0, 6).map((path) => ({
      label: `路径 · /${path.name}`, hint: "配置 / 路径", icon: "paths", group: "路径", keywords: "path config",
      run: () => { location.hash = `#/config/paths?q=${encodeURIComponent(path.name)}`; },
    })),
    ...vods.slice(0, 6).map((vod) => ({
      label: `点播 · ${vod.title}`, hint: "运行 / 点播", icon: "vod", group: "点播", keywords: "vod recording",
      run: () => { location.hash = `#/vod?q=${encodeURIComponent(vod.title)}`; },
    })),
  ];
}
window.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
    event.preventDefault();
    if (state.session && !hasOpenLayers()) openPalette();
    return;
  }
  if (!state.session || hasOpenLayers()) return;
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "e") {
    event.preventDefault();
    exportCurrentView();
    return;
  }
  if (isTyping(event) || event.ctrlKey || event.metaKey || event.altKey) return;
  if (event.key === "?") { event.preventDefault(); openShortcuts(); }
  else if (event.key === "/") { event.preventDefault(); focusPageSearch(); }
  else if (event.key.toLowerCase() === "r") { event.preventDefault(); navigate({ silent: true }); }
});
window.addEventListener("hashchange", () => navigate());
window.addEventListener("popstate", () => navigate());
setInterval(() => { if (state.session && !document.hidden) refreshCounts(); }, 10000);
window.addEventListener("beforeprint", () => {
  const contentEl = document.getElementById("content");
  if (contentEl) contentEl.dataset.printTime = new Date().toLocaleString("zh-CN", { hour12: false });
});
window.addEventListener("offline", () => { if (state.session) toast("网络连接已断开", "bad"); });
window.addEventListener("online", () => { if (state.session) toast("网络连接已恢复", "ok"); });
document.addEventListener("visibilitychange", () => { if (!document.hidden && state.session) refreshCounts(); });
function renderBootError(message) {
  const app = document.getElementById("app");
  if (!app || app.childElementCount) return;
  app.innerHTML = `<div class="boot-error"><div class="panel"><h1>控制台加载失败</h1><p class="note">页面脚本未能完成初始化，请刷新重试。若持续出现，请检查浏览器控制台或服务日志。</p><pre class="code wrap">${esc(message || "未知错误")}</pre><button class="btn primary" onclick="location.reload()">重新加载</button></div></div>`;
}
window.addEventListener("error", (event) => renderBootError(event.message));
window.addEventListener("unhandledrejection", (event) => renderBootError(String(event.reason)));
window.addEventListener("rtflow:unauthorized", () => { state.session = null; renderLogin("登录已过期"); });
boot();
