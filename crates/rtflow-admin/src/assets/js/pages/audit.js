import { errorBanner,  apiV1 } from "../api.js";
import { errorBanner,  dateTime, empty, esc, iconSvg } from "../format.js";
import { errorBanner,  copyText, openDrawer, toast } from "../ui.js";

const PAGE_SIZE = 25;
const AUDIT_LIMIT = 1000;
const labels = {
  "path.create": "创建路径", "path.update": "更新路径", "path.delete": "删除路径", "path.kick": "断开路径",
  "key.issue": "签发密钥", "key.revoke": "吊销密钥",
  "proxy.upsert": "保存代理", "proxy.delete": "删除代理", "proxy.restart": "重启代理",
  "srt.upsert": "保存 SRT", "srt.delete": "删除 SRT",
  "vod.refresh": "刷新点播缓存",
  "record.start": "开始录制", "record.stop": "停止录制",
  "config.write": "保存配置", "ha.promote": "提升本机", "ha.demote": "降级本机", "testing.stop": "停止测试推流",
  "auth.deny": "认证拒绝", "auth.allow": "认证通过",
};
const detail = (value) => value == null || value === "" ? "—" : String(value);
const resultBadge = (result) => {
  const cls = result === "ok" ? "ok" : result === "denied" || result === "failed" ? "bad" : "warn";
  return `<span class="badge ${cls}">${esc(result || "—")}</span>`;
};

export async function render(params) {
  const initialQuery = params?.get("q") || "";
  const initialKind = ["all", "change", "auth"].includes(params?.get("kind")) ? params.get("kind") : "all";
  const initialCategory = ["all", "path", "key", "proxy", "srt", "record", "auth"].includes(params?.get("type")) ? params.get("type") : "all";
  const initialPage = Math.max(1, Number(params?.get("page") || 1) || 1);
  const initialQs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((initialPage - 1) * PAGE_SIZE) });
  if (initialQuery.trim()) initialQs.set("q", initialQuery.trim());
  if (initialKind !== "all") initialQs.set("kind", initialKind);
  if (initialCategory !== "all") initialQs.set("type", initialCategory);
  const payload = await apiV1(`/audit?${initialQs}`);
  const events = payload.events || [];
  const initialTotal = payload.total ?? events.length;
  return {
    title: "审计日志",
    subtitle: "谁在何时改了什么；配置变更、流控制与认证拒绝。",
    actions: `<button class="btn small ghost" data-audit-auto>自动刷新：开</button><button class="btn small" data-audit-export>导出 CSV</button><button class="btn small" data-audit-refresh>刷新</button>`,
    html: `<div class="toolbar"><div class="search">${iconSvg("search")}<input class="input" type="search" data-audit-search aria-label="搜索审计事件" value="${esc(initialQuery)}" placeholder="搜索动作、路径、操作者或详情"></div>
      <div class="seg"><button data-audit-kind="all" aria-pressed="${initialKind === "all"}" class="${initialKind === "all" ? "active" : ""}">全部</button><button data-audit-kind="change" aria-pressed="${initialKind === "change"}" class="${initialKind === "change" ? "active" : ""}">变更</button><button data-audit-kind="auth" aria-pressed="${initialKind === "auth"}" class="${initialKind === "auth" ? "active" : ""}">认证</button></div>
      <select class="input" data-audit-category aria-label="事件类型" style="width:auto"><option value="all" ${initialCategory === "all" ? "selected" : ""}>全部类型</option><option value="path" ${initialCategory === "path" ? "selected" : ""}>路径</option><option value="key" ${initialCategory === "key" ? "selected" : ""}>密钥</option><option value="proxy" ${initialCategory === "proxy" ? "selected" : ""}>代理</option><option value="srt" ${initialCategory === "srt" ? "selected" : ""}>SRT</option><option value="record" ${initialCategory === "record" ? "selected" : ""}>录制</option><option value="auth" ${initialCategory === "auth" ? "selected" : ""}>认证</option></select>
      <span class="meta" data-audit-count>${initialTotal} 条</span><span class="meta" data-audit-updated style="margin-left:0"></span>
      <button class="btn small ghost" data-audit-reset ${initialQuery.trim() || initialKind !== "all" || initialCategory !== "all" ? "" : "hidden"}>重置</button>
      <button class="btn small ghost" data-audit-new hidden></button></div>
      ${payload.enabled === false ? `${errorBanner("审计日志未启用：在服务配置中设置审计路径后重启。")}` : ""}
      <section class="panel"><div class="table-wrap audit-table" tabindex="0" role="region" aria-label="审计数据表，可横向滚动"><table class="data audit-table" aria-label="审计事件列表"><thead><tr><th>时间</th><th>动作</th><th>结果</th><th>对象</th><th>操作者</th><th>详情</th><th></th></tr></thead><tbody data-audit-rows></tbody></table></div>
        <div class="pager"><span class="meta" data-audit-range></span><div class="pager-buttons"><button class="btn small ghost" data-audit-prev>上一页</button><span class="meta" data-audit-page></span><button class="btn small ghost" data-audit-next>下一页</button></div></div>
      </section>`,
    mount(root, ctx) {
      const search = root.querySelector("[data-audit-search]");
      const tbody = root.querySelector("[data-audit-rows]");
      const count = root.querySelector("[data-audit-count]");
      const updatedLabel = root.querySelector("[data-audit-updated]");
      const markUpdated = () => { if (updatedLabel) updatedLabel.textContent = `更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`; };
      const range = root.querySelector("[data-audit-range]");
      const pageLabel = root.querySelector("[data-audit-page]");
      const prev = root.querySelector("[data-audit-prev]");
      const next = root.querySelector("[data-audit-next]");
      const auto = root.querySelector("[data-audit-auto]");
      const newButton = root.querySelector("[data-audit-new]");
      const reset = root.querySelector("[data-audit-reset]");
      const categorySelect = root.querySelector("[data-audit-category]");
      let current = events;
      let totalEvents = initialTotal;
      let lastTotal = initialTotal;
      let newCount = 0;
      let kind = initialKind;
      let category = initialCategory;
      let page = initialPage;
      let automatic = localStorage.getItem("rtflow-auto-audit") !== "off";
      let hovered = false;
      const auditPanel = root.querySelector(".panel");
      let timer = null;
      const fetchWindow = async () => {
        const qs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((page - 1) * PAGE_SIZE) });
        const q = search.value.trim();
        if (q) qs.set("q", q);
        if (kind !== "all") qs.set("kind", kind);
        if (category !== "all") qs.set("type", category);
        const payload = await apiV1(`/audit?${qs}`);
        return { events: payload.events || [], total: payload.total ?? (payload.events || []).length };
      };
      const paint = () => {
        const pages = Math.max(1, Math.ceil(totalEvents / PAGE_SIZE));
        page = Math.min(Math.max(1, page), pages);
        const start = (page - 1) * PAGE_SIZE;
        count.textContent = `${totalEvents} 条`;
        markUpdated();
        range.textContent = totalEvents ? `${start + 1}–${Math.min(start + current.length, totalEvents)} / ${totalEvents}` : "0 条";
        pageLabel.textContent = `${page} / ${pages}`;
        reset.hidden = !(search.value.trim() || kind !== "all" || category !== "all" || page > 1);
        prev.disabled = page <= 1;
        next.disabled = page >= pages;
        tbody.innerHTML = current.length ? rows(current) : `<tr><td colspan="7">${empty("没有匹配的审计事件", "调整搜索条件或等待新的操作", "audit")}</td></tr>`;
        tbody.querySelectorAll("[data-audit-detail]").forEach((button, index) => {
          button.onclick = () => openAuditEvent(current[index]);
        });
      };
      const showNew = () => {
        newButton.hidden = newCount === 0;
        newButton.textContent = `${newCount} 条新事件`;
      };
      const applyWindow = (result) => {
        current = result.events;
        totalEvents = result.total;
        lastTotal = result.total;
        newCount = 0;
        showNew();
        paint();
      };
      const reloadFirstPage = async () => {
        page = 1;
        try { applyWindow(await fetchWindow()); } catch (_) { /* keep current window */ }
      };
      let refreshing = false;
      const refresh = async () => {
        if (refreshing) return;
        refreshing = true;
        try {
          let result;
          try { result = await fetchWindow(); } catch (_) { return; }
          if (page > 1) {
            if (result.total > lastTotal) newCount += result.total - lastTotal;
            lastTotal = result.total;
            totalEvents = result.total;
            count.textContent = `${totalEvents} 条`;
            showNew();
            return;
          }
          applyWindow(result);
        } finally {
          refreshing = false;
        }
      };
      const setAuto = (enabled) => {
        automatic = enabled;
        localStorage.setItem("rtflow-auto-audit", enabled ? "on" : "off");
        auto.textContent = enabled ? "自动刷新：开" : "自动刷新：关";
        auto.classList.toggle("active", enabled);
        auto.setAttribute("aria-pressed", String(enabled));
        if (timer) { clearInterval(timer); timer = null; }
        if (enabled) timer = setInterval(() => { if (!hovered && !focused) ctx.autoRefresh(); }, 5000);
      };
      newButton.onclick = () => { reloadFirstPage(); syncUrl(true); };
      const syncUrl = (push = false) => {
        const params = new URLSearchParams();
        if (search.value.trim()) params.set("q", search.value.trim());
        if (kind !== "all") params.set("kind", kind);
        if (category !== "all") params.set("type", category);
        if (page > 1) params.set("page", String(page));
        const query = params.toString();
        (push ? history.pushState : history.replaceState).call(history, null, "", `#/audit${query ? `?${query}` : ""}`);
      };
      let searchTimer = null;
      search.oninput = () => {
        syncUrl();
        clearTimeout(searchTimer);
        searchTimer = setTimeout(() => { reloadFirstPage(); }, 250);
      };
      categorySelect.onchange = (event) => {
        category = event.target.value;
        // kind=auth combined with a non-auth category can only
        // produce an empty set; reset the kind instead.
        if (kind === "auth" && category !== "all" && category !== "auth") {
          kind = "all";
          root.querySelectorAll("[data-audit-kind]").forEach((item) => { item.classList.toggle("active", item.dataset.auditKind === "all"); item.setAttribute("aria-pressed", String(item.dataset.auditKind === "all")); });
        }
        reloadFirstPage();
        syncUrl(true);
      };
      root.querySelectorAll("[data-audit-kind]").forEach((button) => button.onclick = () => {
        kind = button.dataset.auditKind;
        if (kind === "auth" && category !== "all" && category !== "auth") { category = "all"; categorySelect.value = "all"; }
        root.querySelectorAll("[data-audit-kind]").forEach((item) => { item.classList.toggle("active", item === button); item.setAttribute("aria-pressed", String(item === button)); });
        reloadFirstPage();
        syncUrl(true);
      });
      reset.onclick = () => {
        search.value = ""; kind = "all"; category = "all"; page = 1;
        categorySelect.value = "all";
        root.querySelectorAll("[data-audit-kind]").forEach((item) => { item.classList.toggle("active", item.dataset.auditKind === "all"); item.setAttribute("aria-pressed", String(item.dataset.auditKind === "all")); });
        reloadFirstPage(); syncUrl(true);
      };
      const gotoPage = async (delta) => {
        const before = page;
        page += delta;
        try {
          const result = await fetchWindow();
          current = result.events;
          totalEvents = result.total;
          lastTotal = result.total;
          paint();
          syncUrl(true);
        } catch (_) { page = before; }
      };
      prev.onclick = () => gotoPage(-1);
      next.onclick = () => gotoPage(1);
      auto.onclick = () => setAuto(!automatic);
      root.querySelector("[data-audit-refresh]").onclick = () => refresh();
      root.querySelector("[data-audit-export]").onclick = async () => {
        const collected = [];
        let total = Number.POSITIVE_INFINITY;
        while (collected.length < total) {
          const qs = new URLSearchParams({ limit: String(AUDIT_LIMIT), offset: String(collected.length) });
          const q = search.value.trim();
          if (q) qs.set("q", q);
          if (kind !== "all") qs.set("kind", kind);
          if (category !== "all") qs.set("type", category);
          let payload;
          try { payload = await apiV1(`/audit?${qs}`); } catch (error) { toast("导出失败：" + error.message, "bad"); return; }
          const batch = payload.events || [];
          total = payload.total ?? batch.length;
          collected.push(...batch);
          if (!batch.length) break;
        }
        exportCsv(collected);
      };
      let focused = false;
      auditPanel.addEventListener("mouseenter", () => { hovered = true; });
      auditPanel.addEventListener("mouseleave", () => { hovered = false; });
      auditPanel.addEventListener("focusin", () => { focused = true; });
      auditPanel.addEventListener("focusout", (event) => { if (!auditPanel.contains(event.relatedTarget)) focused = false; });
      paint();
      ctx.setRefresh(refresh);
      setAuto(automatic);
      return () => { if (timer) clearInterval(timer); };
    },
  };
}

function timeCell(ts) {
  const stamp = dateTime(ts);
  const match = stamp.match(/^(\d{4}\/\d{1,2}\/\d{1,2})\s+(.+)$/);
  if (!match) return `<td class="mono time-cell">${esc(stamp)}</td>`;
  return `<td class="mono time-cell"><div>${esc(match[1])}</div><div class="cell-sub">${esc(match[2])}</div></td>`;
}

function rows(events) {
  return events.map((event) => `<tr>
    ${timeCell(event.ts)}
    <td><div class="cell-main"><span class="audit-dot ${esc(String(event.action).split(".")[0])}"></span>${esc(labels[event.action] || event.action)}</div><div class="cell-sub mono">${esc(event.action)}</div></td>
    <td>${resultBadge(event.result)}</td>
    <td title="${esc(event.path || event.key_id || event.detail || "—")}"><div class="cell-main mono">${esc(detail(event.path || event.key_id || event.detail))}</div><div class="cell-sub">${esc(event.protocol || "")}</div></td>
    <td title="${esc(event.user || event.role || "—")}"><div class="cell-main">${esc(detail(event.user || event.role))}</div><div class="cell-sub mono">${esc(event.peer || "")}</div></td>
    <td class="cell-sub" title="${esc(event.detail || "—")}">${esc(detail(event.detail))}</td>
    <td><button class="btn small ghost" data-audit-detail>详情</button></td>
  </tr>`).join("");
}


function openAuditEvent(event) {
  const links = [];
  if (event.path) {
    links.push([`查看路径`, `#/config/paths?q=${encodeURIComponent(event.path)}`]);
    links.push([`查看直播`, `#/live?q=${encodeURIComponent(event.path)}`]);
  }
  if (String(event.action).startsWith("proxy.") && event.path) links.push([`查看代理`, `#/config/proxies?q=${encodeURIComponent(event.path)}`]);
  if (String(event.action).startsWith("record.") && event.path) links.push([`查看录制`, `#/config/recordings?q=${encodeURIComponent(event.path)}`]);
  if (String(event.action).startsWith("srt.") && event.detail) links.push([`查看 SRT`, `#/config/srt?q=${encodeURIComponent(event.detail)}`]);
  const fields = [
    ["时间", dateTime(event.ts)],
    ["动作", `${labels[event.action] || event.action} (${event.action})`],
    ["结果", event.result || "—"],
    ["用户", event.user || event.role || "—"],
    ["协议", event.protocol || "—"],
    ["路径", event.path || "—"],
    ["Key ID", event.key_id || "—"],
    ["来源", event.peer || "—"],
    ["详情", event.detail || "—"],
  ];
  openDrawer({
    title: "审计事件",
    description: `${labels[event.action] || event.action} · ${dateTime(event.ts)}`,
    showSubmit: false,
    body: `<div class="stack">
      <div class="detail-grid">${fields.map(([label, value]) => `<div class="detail-item"><span>${esc(label)}</span><strong>${esc(value)}</strong></div>`).join("")}</div>
      ${links.length ? `<section class="drawer-section"><h3>关联资源</h3><div class="actions">${links.map(([label, href]) => `<a class="btn small" href="${href}" data-event-goto>${esc(label)}</a>`).join("")}</div></section>` : ""}
      <section class="drawer-section"><div style="display:flex;align-items:center;gap:8px"><h3 style="margin:0">原始记录</h3><button class="btn small ghost" data-audit-copy style="margin-left:auto">复制 JSON</button></div><pre class="code">${esc(JSON.stringify(event, null, 2))}</pre></section>
    </div>`,
    onMount(root) {
      root.querySelectorAll("[data-event-goto]").forEach((link) => link.onclick = () => {
        root.querySelector("[data-close-drawer]")?.click();
      });
      root.querySelector("[data-audit-copy]").onclick = async () => {
        try { await copyText(JSON.stringify(event, null, 2)); toast("JSON 已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      };
    },
  });
}


function exportCsv(events) {
  if (!events.length) { toast("没有可导出的审计事件", "bad"); return; }
  const quote = (value) => {
    let text = String(value ?? "");
    if (typeof value === "string" && /^[=+\-@|]/.test(text.replace(/^[\t\r\n ]+/, ""))) text = `'${text}`;
    return `"${text.replace(/"/g, '""')}"`;
  };
  const header = ["time", "action", "result", "user", "role", "protocol", "path", "key_id", "peer", "detail"];
  const lines = [header.join(",")];
  for (const event of events) {
    const time = event.ts ? new Date(Number(event.ts) * 1000).toISOString() : "";
    lines.push([time, event.action, event.result, event.user, event.role, event.protocol, event.path, event.key_id, event.peer, event.detail].map(quote).join(","));
  }
  const blob = new Blob(["\uFEFF" + lines.join("\r\n")], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = `audit-${new Date().toISOString().slice(0, 10)}.csv`;
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
  toast(`已导出 ${events.length} 条`, "ok");
}
