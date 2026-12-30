import { esc, iconSvg } from "./format.js";
import { icon } from "./icons.js";

const modalRoot = () => document.getElementById("modal-root");
const toastRoot = () => document.getElementById("toast-root");

export function toast(message, kind = "") {
  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.innerHTML = `<span class="toast-icon" aria-hidden="true">${kind === "bad" ? "✕" : kind === "ok" ? "✓" : "ℹ"}</span><span class="toast-msg"></span><button type="button" class="toast-close" aria-label="关闭通知">×</button>`;
  el.querySelector(".toast-msg").textContent = message;
  const root = toastRoot();
  while (root.children.length >= 3) root.firstElementChild.remove();
  root.appendChild(el);
  const dismiss = () => el.remove();
  let timer = setTimeout(dismiss, 3600);
  const pause = () => clearTimeout(timer);
  const resume = () => { clearTimeout(timer); timer = setTimeout(dismiss, 2000); };
  el.addEventListener("mouseenter", pause);
  el.addEventListener("focusin", pause);
  el.addEventListener("mouseleave", resume);
  el.addEventListener("focusout", (event) => {
    if (!el.contains(event.relatedTarget)) resume();
  });
  el.addEventListener("click", dismiss);
}

export async function copyText(text) {
  const value = String(text ?? "");
  if (navigator.clipboard?.writeText && window.isSecureContext) {
    try { await navigator.clipboard.writeText(value); return; } catch (_) {}
  }
  const active = document.activeElement;
  const area = document.createElement("textarea");
  area.value = value;
  area.setAttribute("readonly", "");
  area.style.position = "fixed";
  area.style.top = "-1000px";
  area.style.opacity = "0";
  document.body.appendChild(area);
  area.focus();
  area.select();
  let ok = false;
  try { ok = document.execCommand("copy"); } catch (_) { ok = false; }
  area.remove();
  if (active instanceof HTMLElement) active.focus();
  if (!ok) throw new Error("复制失败");
}

function focusFirst(root) {
  const target = root.querySelector("[autofocus]") || root.querySelector("input, select, textarea")
    || root.querySelector(".drawer-body, .modal-body")
    || root.querySelector("button, [tabindex]");
  if (target) {
    if (!target.hasAttribute("tabindex")) target.tabIndex = -1;
    target.focus();
  }
}

// Layered modal stack: dialogs, drawers and the command palette
// are appended as sibling layers over #modal-root instead of
// replacing each other, so a confirm dialog opened from a drawer
// no longer destroys the drawer underneath. A single global
// Escape dispatcher routes Escape to the topmost layer only.
const layerStack = [];
let escDispatcherInstalled = false;

// Compensate for the scrollbar hidden by body.modal-open so opening a
// dialog does not shift the page content sideways.
function syncScrollLock() {
  const gap = layerStack.length ? window.innerWidth - document.documentElement.clientWidth : 0;
  document.body.style.setProperty("--scrollbar-gap", gap > 0 ? `${gap}px` : "0px");
}

function ensureEscDispatcher() {
  if (escDispatcherInstalled) return;
  escDispatcherInstalled = true;
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || !layerStack.length) return;
    const top = layerStack[layerStack.length - 1];
    event.preventDefault();
    top.onEscape?.();
  });
}

function pushLayer(el, kind, onEscape) {
  const layer = {
    el,
    kind,
    onEscape,
    closed: false,
    restoreFocus:
      document.activeElement instanceof HTMLElement ? document.activeElement : null,
  };
  layerStack.push(layer);
  modalRoot().appendChild(el);
  if (layerStack.length === 1) document.body.classList.add("modal-open");
  syncScrollLock();
  return layer;
}

function removeLayer(layer) {
  const index = layerStack.indexOf(layer);
  if (index >= 0) layerStack.splice(index, 1);
  if (layer.closed) return;
  layer.closed = true;
  layer.el.remove();
  if (!layerStack.length) document.body.classList.remove("modal-open");
  syncScrollLock();
  if (layer.restoreFocus?.isConnected) layer.restoreFocus.focus();
}

export const hasOpenLayers = () => layerStack.length > 0;

function isTopLayer(layer) {
  return layerStack[layerStack.length - 1] === layer;
}

function trapOnTab(layer, event) {
  if (isTopLayer(layer)) trapFocus(layer.el, event);
}

function mountAndFocus(el, onMount) {
  const before = document.activeElement;
  onMount?.(el);
  if (document.activeElement === before) focusFirst(el);
}

function openDialogLayer({ title, body, footer = "", onMount, onClose }) {
  ensureEscDispatcher();
  const el = document.createElement("div");
  el.innerHTML = `<div class="modal-backdrop" data-dialog-backdrop>
    <div class="modal" role="dialog" aria-modal="true" aria-label="${esc(title)}">
      <div class="modal-head"><h2>${esc(title)}</h2><button class="btn ghost small" data-close-dialog aria-label="关闭">${icon("close")}</button></div>
      <div class="modal-body">${body}</div>
      ${footer ? `<div class="modal-foot">${footer}</div>` : ""}
    </div></div>`;
  let layer;
  const close = () => {
    if (layer.closed) return;
    removeLayer(layer);
    try { onClose?.(); } catch (_) {}
  };
  layer = pushLayer(el, "dialog", () => close());
  el.querySelectorAll("[data-close-dialog]").forEach((button) => button.addEventListener("click", close));
  el.querySelector("[data-dialog-backdrop]")?.addEventListener("click", (event) => {
    if (event.target === event.currentTarget) close();
  });
  el.addEventListener("keydown", (event) => trapOnTab(layer, event));
  mountAndFocus(el, onMount);
  return { el, close, layer };
}

export function openDialog(options) {
  openDialogLayer(options);
}

export function closeDialog() {
  for (let i = layerStack.length - 1; i >= 0; i--) {
    if (layerStack[i].kind === "dialog") {
      layerStack[i].onEscape?.();
      return;
    }
  }
}

/// Force-close every open layer (used when the session ends:
/// logout or expiry must not leave drawers/dialogs floating over
/// the login screen, and dirty-check confirms must not trap the
/// user there). Drawers register their forceClose on the layer.
export function closeAllLayers() {
  while (layerStack.length) {
    const top = layerStack[layerStack.length - 1];
    if (top.forceClose) top.forceClose();
    else top.onEscape?.();
    if (layerStack[layerStack.length - 1] === top) break;
  }
}

export function confirmDialog({ title, message, confirmLabel = "确认", danger = false, level = "normal", requireText = "" }) {
  return new Promise((resolve) => {
    let settled = false;
    const settle = (value) => {
      if (!settled) {
        settled = true;
        resolve(value);
      }
    };
    // Consequences are graded: reversible actions use a standard dialog,
    // irreversible ones require typing the target identifier explicitly.
    const high = level === "high" || Boolean(requireText);
    const body = `<p class="note">${esc(message)}</p>` + (requireText
      ? `<div class="field"><label for="confirm-typed">输入 <code>${esc(requireText)}</code> 以确认</label><input class="input" id="confirm-typed" autocomplete="off" spellcheck="false" placeholder="${esc(requireText)}" autofocus></div>`
      : "");
    const { close } = openDialogLayer({
      title,
      body,
      footer: `<button class="btn" data-cancel${requireText ? "" : " autofocus"}>取消</button><button class="btn ${high ? "danger strong" : danger ? "danger" : "primary"}" data-confirm${requireText ? " disabled" : ""}>${esc(confirmLabel)}</button>`,
      onClose: () => settle(false),
      onMount(root) {
        const input = root.querySelector("#confirm-typed");
        const button = root.querySelector("[data-confirm]");
        if (input && button) input.oninput = () => { button.disabled = input.value.trim() !== requireText; };
        root.querySelector("[data-cancel]").onclick = () => { close(); settle(false); };
        button.onclick = () => { settle(true); close(); };
      },
    });
  });
}
export function secretDialog(title, secret) {
  openDialog({
    title,
    body: `<p class="note">请立即保存，关闭后无法再次查看。</p><pre class="code" id="secret-value">${esc(secret)}</pre><p class="form-error" data-secret-error role="alert" hidden>自动复制失败，密钥不会被丢弃：请手动选中上方文本复制，或点“我已保存”再关闭。</p>`,
    footer: `<button class="btn" data-secret-keep>我已保存，关闭</button><button class="btn primary" data-copy-secret>复制并关闭</button>`,
    onMount(root) {
      root.querySelector("[data-copy-secret]").onclick = async () => {
        try {
          await copyText(secret);
          toast("密钥已复制，请妥善保存", "ok");
          closeDialog();
        } catch (_) {
          const error = root.querySelector("[data-secret-error]");
          if (error) error.hidden = false;
          const pre = root.querySelector("#secret-value");
          if (pre) {
            const range = document.createRange();
            range.selectNodeContents(pre);
            const selection = window.getSelection();
            selection?.removeAllRanges();
            selection?.addRange(range);
          }
        }
      };
      root.querySelector("[data-secret-keep]").onclick = () => closeDialog();
    },
  });
}

export function openCommandPalette(commands) {
  ensureEscDispatcher();
  const el = document.createElement("div");
  el.innerHTML = `<div class="modal-backdrop" data-palette-backdrop>
    <div class="command-palette" role="dialog" aria-modal="true" aria-label="命令面板">
      <div class="command-input"><span class="icon"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><circle cx="11" cy="11" r="7"/><path d="M20 20l-3.5-3.5"/></svg></span>
        <input id="command-search" class="input" placeholder="搜索页面、流、点播或路径…" autocomplete="off" spellcheck="false" aria-label="搜索命令" aria-expanded="true" aria-controls="command-list"></div>
      <div class="command-list" id="command-list" role="listbox" aria-label="命令"></div>
      <div class="command-foot"><span>↑↓ 选择</span><span>Enter 打开</span><span>Esc 关闭</span></div>
    </div></div>`;
  let layer;
  const close = () => {
    if (layer.closed) return;
    removeLayer(layer);
  };
  layer = pushLayer(el, "palette", () => close());
  const root = el;
  const input = root.querySelector("#command-search");
  const list = root.querySelector("#command-list");
  let all = commands;
  let filtered = commands;
  let selected = 0;
  const run = (command) => { close(); command.run?.(); };
  const paint = () => {
    if (!filtered.length) {
      list.innerHTML = `<div class="command-empty">没有匹配项</div>`;
      input.removeAttribute("aria-activedescendant");
      return;
    }
    selected = Math.max(0, Math.min(selected, filtered.length - 1));
    let group = "";
    list.innerHTML = filtered.map((command, index) => {
      const heading = command.group && command.group !== group ? `<div class="command-group">${esc(command.group)}</div>` : "";
      group = command.group || group;
      return `${heading}<button type="button" role="option" id="command-item-${index}" aria-selected="${index === selected}" tabindex="-1" class="command-item ${index === selected ? "active" : ""}" data-command="${index}">
        <span class="command-icon">${iconSvg(command.icon || "chevron")}</span>
        <span><strong>${esc(command.label)}</strong>${command.hint ? `<small>${esc(command.hint)}</small>` : ""}</span>
        ${command.shortcut ? `<span class="command-shortcut">${esc(command.shortcut)}</span>` : ""}
      </button>`;
    }).join("");
    input.setAttribute("aria-activedescendant", `command-item-${selected}`);
    list.querySelectorAll("[data-command]").forEach((button) => {
      button.onmouseenter = () => { selected = Number(button.dataset.command); paint(); };
      button.onclick = () => run(filtered[Number(button.dataset.command)]);
    });
  };
  const filter = () => {
    const query = input.value.trim().toLowerCase();
    filtered = !query ? all : all.filter((command) =>
      `${command.label} ${command.hint || ""} ${command.keywords || ""}`.toLowerCase().includes(query));
    selected = 0; paint();
  };
  input.oninput = filter;
  input.onkeydown = (event) => {
    if (event.key === "ArrowDown") { event.preventDefault(); selected = Math.min(selected + 1, filtered.length - 1); paint(); }
    else if (event.key === "ArrowUp") { event.preventDefault(); selected = Math.max(selected - 1, 0); paint(); }
    else if (event.key === "Enter" && filtered[selected]) { event.preventDefault(); run(filtered[selected]); }
  };
  el.addEventListener("keydown", (event) => trapOnTab(layer, event));
  root.querySelector("[data-palette-backdrop]").addEventListener("click", (event) => {
    if (event.target === event.currentTarget) close();
  });
  filter(); input.focus();
  return { setCommands(next) { if (layer.closed) return; all = next; filter(); } };
}
export function openDrawer({ title, description = "", body, submitLabel = "保存", onSubmit, onMount, onClose, showSubmit = true }) {
  ensureEscDispatcher();
  const el = document.createElement("div");
  el.innerHTML = `<div class="drawer-backdrop" data-drawer-backdrop>
    <aside class="drawer" role="dialog" aria-modal="true" aria-label="${esc(title)}">
      <div class="drawer-head"><div><h2>${esc(title)}</h2>${description ? `<p>${esc(description)}</p>` : ""}</div>
        <button class="btn ghost small" data-close-drawer aria-label="关闭" style="margin-left:auto">${icon("close")}</button></div>
      <form class="drawer-form" id="drawer-form" style="display:contents">
        <div class="drawer-body">${body}</div>
        <div class="drawer-foot"><button type="button" class="btn" data-close-drawer>${showSubmit ? "取消" : "关闭"}</button>${showSubmit ? `<button type="submit" class="btn primary">${esc(submitLabel)}</button>` : ""}</div>
      </form>
    </aside></div>`;
  let dirty = false;
  let layer;
  const forceClose = () => {
    if (layer.closed) return;
    removeLayer(layer);
    onClose?.();
  };
  const close = async () => {
    if (layer.closed) return;
    if (dirty && !(await confirmDialog({ title: "放弃修改？", message: "有未保存的修改，确定放弃？", confirmLabel: "放弃", danger: true }))) return;
    forceClose();
  };
  layer = pushLayer(el, "drawer", () => { close(); });
  layer.forceClose = forceClose;
  const root = el;
  const form = root.querySelector("#drawer-form");
  form.addEventListener("input", () => { dirty = true; });
  root.querySelectorAll("[data-close-drawer]").forEach((button) => button.onclick = () => { close(); });
  root.querySelector("[data-drawer-backdrop]").addEventListener("click", (event) => {
    if (event.target === event.currentTarget) close();
  });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const button = form.querySelector("button[type=submit]");
    button.disabled = true;
    button.classList.add("loading");
    button.setAttribute("aria-busy", "true");
    try {
      await onSubmit(new FormData(form), { close: forceClose });
    } catch (error) {
      let box = form.querySelector(".form-error");
      if (!box) { box = document.createElement("div"); box.className = "form-error"; box.setAttribute("role", "alert"); form.querySelector(".drawer-body").prepend(box); }
      box.textContent = error.message;
    } finally {
      button.disabled = false;
      button.classList.remove("loading");
      button.removeAttribute("aria-busy");
    }
  });
  el.addEventListener("keydown", (event) => trapOnTab(layer, event));
  mountAndFocus(el, onMount);
  return { close };
}
export function trapFocus(root, event) {
  if (event.key !== "Tab") return;
  const nodes = [...root.querySelectorAll("button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex='-1'])")]
    .filter((node) => node.offsetParent !== null || node.getClientRects().length > 0);
  if (!nodes.length) return;
  const first = nodes[0], last = nodes[nodes.length - 1];
  if (event.shiftKey && document.activeElement === first) { event.preventDefault(); last.focus(); }
  else if (!event.shiftKey && document.activeElement === last) { event.preventDefault(); first.focus(); }
}

/// Keep the visual `.active` state and `aria-pressed` of a segmented
/// control in sync (initial render, filter changes and resets).
export function syncSegmented(root, selector, predicate) {
  root.querySelectorAll(selector).forEach((button) => {
    const active = Boolean(predicate(button));
    button.classList.toggle("active", active);
    button.setAttribute("aria-pressed", String(active));
  });
}

export function syncSortAria(root, sort) {
  root.querySelectorAll("[data-sort]").forEach((button) => {
    const th = button.closest("th");
    if (!th) return;
    const active = sort.field === button.dataset.sort;
    th.setAttribute("aria-sort", active ? (sort.dir > 0 ? "ascending" : "descending") : "none");
    const label = button.textContent.replace(/[↕↑↓]/g, "").trim();
    button.setAttribute("aria-label", `按${label}排序${active ? (sort.dir > 0 ? "（升序）" : "（降序）") : ""}`);
  });
}

let fieldSequence = 0;
export function field(label, input, { hint = "", className = "" } = {}) {
  const id = `field-${++fieldSequence}`;
  const hintId = hint ? `${id}-hint` : "";
  const tagged = input.replace(/^<(input|select|textarea)\b/, `<$1 id="${id}"${hintId ? ` aria-describedby="${hintId}"` : ""}`);
  return `<div class="field ${className}"><label for="${id}">${esc(label)}</label>${tagged}${hint ? `<span class="hint" id="${hintId}">${esc(hint)}</span>` : ""}</div>`;
}

export function bulkResultDialog(title, okCount, failures, retry = null) {
  const rows = failures.map((item) =>
    `<div class="detail-item"><span class="mono">${esc(item.name)}</span><strong class="cell-sub">${esc(item.message)}</strong></div>`).join("");
  openDialog({
    title,
    body: `<p class="note">成功 ${okCount} 项，失败 ${failures.length} 项。</p><div class="stack">${rows}</div>`,
    footer: `<button class="btn" data-close-dialog>关闭</button>${retry ? `<button class="btn primary" data-retry-failed>重试失败项</button>` : ""}`,
    onMount(root) {
      root.querySelector("[data-retry-failed]")?.addEventListener("click", async (event) => {
        const button = event.currentTarget;
        button.disabled = true;
        try { await retry(failures); closeDialog(); }
        catch (error) { toast("重试失败：" + (error?.message || error), "bad"); button.disabled = false; }
      });
    },
  });
}

export const checkbox = (name, label, checked = false) =>
  `<label class="checkline"><input type="checkbox" name="${name}" ${checked ? "checked" : ""}> ${esc(label)}</label>`;

export const textInput = (name, value = "", attrs = "") =>
  `<input class="input" name="${name}" value="${esc(value)}" autocomplete="off" autocapitalize="off" spellcheck="false" ${attrs}>`;
