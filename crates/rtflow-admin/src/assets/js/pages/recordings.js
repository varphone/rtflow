import { apiV1 } from "../api.js";
import { bytes, dateTime, empty, esc, exportCsv, iconSvg, isoTime, num } from "../format.js";
import { copyText, openDrawer, syncSortAria, toast } from "../ui.js";

let query = "";
let status = "all";
let sort = { field: "path", dir: 1 };
let all = [];
const PAGE_SIZE = 50;

function row(item, readonly = false) {
  return `<tr data-recording="${esc(item.path)}">
    <td><button class="link-cell mono" data-action="detail" data-path="${esc(item.path)}" title="${esc(item.path)}">${esc(item.path)}</button></td>
    <td data-cell="status">${item.active ? '<span class="badge ok">录制中</span>' : '<span class="badge">已停止</span>'}</td>
    <td class="mono" data-cell="segments">${num(item.segments)}</td>
    <td class="mono" data-cell="bytes">${bytes(item.bytes)}</td>
    <td class="cell-sub" data-cell="error" title="${esc(item.last_error || "—")}">${esc(item.last_error || "—")}</td>
    <td><div class="row-actions"><button class="btn small ghost" data-action="vod" data-path="${esc(item.path)}" aria-label="查看 ${esc(item.path)} 点播">点播</button>${readonly ? "" : `<button class="btn small" data-action="${item.active ? "stop" : "start"}" data-path="${esc(item.path)}" data-cell="action" aria-label="${item.active ? "停止" : "开始"} ${esc(item.path)} 录制">${item.active ? "停止" : "开始"}</button>`}</div></td>
  </tr>`;
}

function table(items, readonly = false) {
  const arrow = (field) => sort.field === field ? (sort.dir > 0 ? " ↑" : " ↓") : " ↕";
  return `<div class="table-wrap" tabindex="0" role="region" aria-label="数据表，可横向滚动"><table class="data recordings-table"><caption class="sr-only">共 ${items.length} 条录制任务</caption>
    <thead><tr><th><button class="sort-btn" data-sort="path">路径${arrow("path")}</button></th><th>状态</th>
      <th><button class="sort-btn" data-sort="segments">分段${arrow("segments")}</button></th>
      <th><button class="sort-btn" data-sort="bytes">大小${arrow("bytes")}</button></th><th>错误</th><th></th></tr></thead>
    <tbody id="recording-rows">${items.length ? items.map((item) => row(item, readonly)).join("") : `<tr><td colspan="6" class="empty-cell">没有匹配的录制任务</td></tr>`}</tbody></table></div>`;
}

export async function render(params, ctx) {
  let page = Math.max(1, Number(params?.get("page") || 1) || 1);
  query = params?.get("q") || "";
  const linkedStatus = params?.get("status");
  status = ["all", "active", "inactive"].includes(linkedStatus) ? linkedStatus : "all";
  const field = params?.get("sort");
  if (["path", "segments", "bytes"].includes(field)) {
    sort = { field, dir: params?.get("dir") === "-1" ? -1 : 1 };
  } else {
    sort = { field: "path", dir: 1 };
  }
  const initialQs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((page - 1) * PAGE_SIZE), sort: sort.field, dir: String(sort.dir) });
  if (query.trim()) initialQs.set("q", query.trim());
  if (status !== "all") initialQs.set("status", status);
  const payload = await apiV1(`/recordings?${initialQs}`);
  const initial = payload.items || [];
  const initialTotal = payload.total ?? initial.length;
  all = initial;
  return {
    title: "录制",
    subtitle: "当前录制任务，数据每 2 秒原地刷新；按路径的录制开关在“路径”中设置。",
    actions: `<button class="btn small" data-rec-export>导出</button><button class="btn small" data-action="refresh">刷新</button>`,
    html: `<div class="toolbar"><div class="search">${iconSvg("search")}<input class="input" type="search" data-rec-search aria-label="搜索录制任务" value="${esc(query)}" placeholder="搜索录制路径"></div>
      <div class="seg"><button data-rec-status="all" class="${status === "all" ? "active" : ""}">全部</button><button data-rec-status="active" class="${status === "active" ? "active" : ""}">录制中</button><button data-rec-status="inactive" class="${status === "inactive" ? "active" : ""}">已停止</button></div>
      <span class="meta" data-rec-count>${initialTotal} 条</span><span class="meta" data-rec-updated style="margin-left:0"></span><button class="btn small ghost" data-rec-reset ${query.trim() || status !== "all" ? "" : "hidden"}>重置</button></div>
      <section class="panel">${initial.length ? table(initial, ctx.readonly) : empty("暂无录制任务", "在路径中开启录制，或等待发布者上线", "record", `<a class="btn small" href="#/config/paths">前往路径配置</a>`)}</section>
      <div class="pager"><span class="meta" data-rec-range></span><div class="pager-buttons"><button class="btn small ghost" data-rec-prev>上一页</button><span class="meta" data-rec-page></span><button class="btn small ghost" data-rec-next>下一页</button></div></div>`,
    mount(root, ctx) {
      const search = root.querySelector("[data-rec-search]");
      const reset = root.querySelector("[data-rec-reset]");
      syncSortAria(root.querySelector(".panel"), sort);
      const count = root.querySelector("[data-rec-count]");
      const updatedLabel = root.querySelector("[data-rec-updated]");
      const markUpdated = (degraded = false) => { if (updatedLabel) updatedLabel.textContent = `更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}${degraded ? " · 刷新失败" : ""}`; };
      markUpdated();
      const panel = root.querySelector("section.panel");
      let visible = initial;
      let totalRecs = initialTotal;
      let hovered = false;
      let focused = false;
      const sync = () => root.querySelectorAll("[data-rec-status]").forEach((button) => { button.classList.toggle("active", button.dataset.recStatus === status); button.setAttribute("aria-pressed", String(button.dataset.recStatus === status)); });
      const range = root.querySelector("[data-rec-range]");
      const pageLabel = root.querySelector("[data-rec-page]");
      const prevBtn = root.querySelector("[data-rec-prev]");
      const nextBtn = root.querySelector("[data-rec-next]");
      const fetchWindow = async () => {
        const qs = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String((page - 1) * PAGE_SIZE), sort: sort.field, dir: String(sort.dir) });
        const q = search.value.trim();
        if (q) qs.set("q", q);
        if (status !== "all") qs.set("status", status);
        const result = await apiV1(`/recordings?${qs}`);
        return { items: result.items || [], total: result.total ?? (result.items || []).length };
      };
      const reloadWindow = async () => {
        try {
          const result = await fetchWindow();
          all = result.items;
          totalRecs = result.total;
          paint();
        } catch (_) { /* keep current window */ }
      };
      const paint = () => {
        visible = all;
        const pages = Math.max(1, Math.ceil(totalRecs / PAGE_SIZE));
        page = Math.min(Math.max(1, page), pages);
        const start = (page - 1) * PAGE_SIZE;
        const slice = visible;
        count.textContent = `${totalRecs} 条`;
        reset.hidden = !(query.trim() || status !== "all");
        if (range) range.textContent = totalRecs ? `${start + 1}–${start + slice.length} / ${totalRecs}` : "0 条";
        if (pageLabel) pageLabel.textContent = `${page} / ${pages}`;
        if (prevBtn) prevBtn.disabled = page <= 1;
        if (nextBtn) nextBtn.disabled = page >= pages;
        panel.innerHTML = visible.length ? table(slice, ctx.readonly) : empty("没有匹配的录制任务", "调整搜索或状态筛选", "record", (!query && status === "all") ? `<a class="btn small" href="#/config/paths">前往路径配置</a>` : "");
        markUpdated();
        syncSortAria(panel, sort);
        sync();
      };
      let refreshing = false;
      let failStreak = 0;
      const refresh = async () => {
        if (refreshing) return;
        refreshing = true;
        try {
          let windowResult;
          try { windowResult = await fetchWindow(); all = windowResult.items; totalRecs = windowResult.total; failStreak = 0; } catch (error) {
            failStreak += 1;
            markUpdated(true);
            if (failStreak === 1) toast("录制状态刷新失败，将自动重试：" + error.message, "bad");
            return;
          }
          const tbody = panel.querySelector("#recording-rows");
          const next = all;
          const pageSlice = next;
          const existing = tbody ? [...tbody.querySelectorAll("tr[data-recording]")].map((item) => item.dataset.recording) : [];
          const nextPaths = pageSlice.map((item) => item.path);
          if (!tbody || existing.length !== nextPaths.length || existing.some((path, index) => path !== nextPaths[index])) {
            visible = next;
            count.textContent = `${totalRecs} 条`;
            reset.hidden = !(query.trim() || status !== "all");
            if (!panel.contains(document.activeElement)) {
              panel.innerHTML = visible.length ? table(pageSlice, ctx.readonly) : empty("没有匹配的录制任务", "调整搜索或状态筛选", "record");
              syncSortAria(panel, sort);
              sync();
            }
            markUpdated();
            return;
          }
        for (const item of next) {
          const row = tbody.querySelector(`tr[data-recording="${CSS.escape(item.path)}"]`);
          if (!row) continue;
          row.querySelector('[data-cell="status"]').innerHTML = item.active ? '<span class="badge ok">录制中</span>' : '<span class="badge">已停止</span>';
          row.querySelector('[data-cell="segments"]').textContent = num(item.segments);
          row.querySelector('[data-cell="bytes"]').textContent = bytes(item.bytes);
          row.querySelector('[data-cell="error"]').textContent = item.last_error || "—";
          const action = row.querySelector('[data-cell="action"]');
          action.dataset.action = item.active ? "stop" : "start";
          action.textContent = item.active ? "停止" : "开始";
        }
          visible = next;
          count.textContent = `${totalRecs} 条`;
          markUpdated();
        } finally {
          refreshing = false;
          const refreshBtn = root.querySelector("[data-action=refresh]");
          if (refreshBtn) { refreshBtn.disabled = false; refreshBtn.classList.remove("loading"); }
        }
      };
      const syncUrl = (push = false) => {
        const params = new URLSearchParams();
        if (query.trim()) params.set("q", query.trim());
        if (status !== "all") params.set("status", status);
        if (sort.field !== "path" || sort.dir !== 1) params.set("sort", sort.field);
        if (sort.dir === -1) params.set("dir", "-1");
        if (page > 1) params.set("page", String(page));
        const qs = params.toString();
        (push ? history.pushState : history.replaceState).call(history, null, "", `#/config/recordings${qs ? `?${qs}` : ""}`);
      };
      let searchTimer = null;
      search.oninput = () => {
        query = search.value;
        syncUrl();
        clearTimeout(searchTimer);
        searchTimer = setTimeout(() => { page = 1; reloadWindow(); }, 250);
      };
      const gotoPage = async (delta) => {
        const before = page;
        page += delta;
        try {
          const result = await fetchWindow();
          all = result.items;
          totalRecs = result.total;
          paint();
          syncUrl(true);
        } catch (_) { page = before; }
      };
      prevBtn?.addEventListener("click", () => gotoPage(-1));
      nextBtn?.addEventListener("click", () => gotoPage(1));
      reset.onclick = () => {
        query = ""; status = "all"; sort = { field: "path", dir: 1 }; page = 1; search.value = "";
        sync(); reloadWindow(); syncUrl(true);
      };
      root.querySelectorAll("[data-rec-status]").forEach((button) => button.onclick = () => { status = button.dataset.recStatus; page = 1; reloadWindow(); syncUrl(true); });
      root.addEventListener("click", async (event) => {
        const sorter = event.target.closest("[data-sort]");
        if (sorter) {
          const field = sorter.dataset.sort;
sort = { field, dir: sort.field === field ? -sort.dir : 1 };
          page = 1;
          reloadWindow();
          syncUrl(true);
          return;
        }
        const target = event.target.closest("[data-action]");
        if (!target) return;
        if (target.dataset.action === "detail") {
          const item = all.find((entry) => entry.path === target.dataset.path);
          if (item) openRecordingDetail(item, ctx);
          return;
        }
        if (target.dataset.action === "vod") { location.hash = `#/vod?q=${encodeURIComponent(target.dataset.path)}`; return; }
        if (!["start", "stop"].includes(target.dataset.action)) return;
        target.disabled = true; target.classList.add("loading");
        try {
          await apiV1(`/recordings/${target.dataset.action}?path=${encodeURIComponent(target.dataset.path)}`, { method: "POST" });
          toast("操作已提交", "ok");
          await refresh();
        } catch (error) { toast(error.message, "bad"); }
        finally { target.disabled = false; target.classList.remove("loading"); }
      });
      root.querySelector("[data-action=refresh]").onclick = (event) => {
        const button = event.currentTarget;
        button.disabled = true;
        button.classList.add("loading");
        refresh();
      };
      root.querySelector("[data-rec-export]").onclick = async () => {
        const collected = [];
        let total = Number.POSITIVE_INFINITY;
        while (collected.length < total) {
          const qs = new URLSearchParams({ limit: "1000", offset: String(collected.length), sort: sort.field, dir: String(sort.dir) });
          const q = search.value.trim();
          if (q) qs.set("q", q);
          if (status !== "all") qs.set("status", status);
          let payload;
          try { payload = await apiV1(`/recordings?${qs}`); } catch (error) { toast("导出失败：" + error.message, "bad"); return; }
          const batch = payload.items || [];
          total = payload.total ?? batch.length;
          collected.push(...batch);
          if (!batch.length) break;
        }
        exportCsv(`recordings-${new Date().toISOString().slice(0, 10)}.csv`,
          ["path", "active", "started_at", "segments", "bytes", "dropped", "last_error", "directory"],
          collected.map((item) => [item.path, item.active, isoTime(item.started_at), item.segments, item.bytes, item.dropped, item.last_error || "", item.directory || ""]));
        toast(`已导出 ${collected.length} 条录制任务`, "ok");
      };
      panel.addEventListener("mouseenter", () => { hovered = true; });
      panel.addEventListener("mouseleave", () => { hovered = false; });
      panel.addEventListener("focusin", () => { focused = true; });
      panel.addEventListener("focusout", (event) => { if (!panel.contains(event.relatedTarget)) focused = false; });
      ctx.setRefresh(refresh);
      const timer = setInterval(() => { if (!hovered && !focused) ctx.autoRefresh(); }, 2000);
      return () => clearInterval(timer);
    },
  };
}


function openRecordingDetail(item, ctx) {
  let timer = null;
  openDrawer({
    title: item.path,
    description: item.active ? "录制中的任务" : "已停止的录制任务",
    showSubmit: false,
    body: `<div class="stack">
      <div class="detail-grid">
        <div class="detail-item"><span>状态</span><strong data-rec-detail="status">${item.active ? "录制中" : "已停止"}</strong></div>
        <div class="detail-item"><span>开始时间</span><strong data-rec-detail="started">${esc(dateTime(item.started_at))}</strong></div>
        <div class="detail-item"><span>分段</span><strong class="mono" data-rec-detail="segments">${num(item.segments)}</strong></div>
        <div class="detail-item"><span>已写入</span><strong class="mono" data-rec-detail="bytes">${bytes(item.bytes)}</strong></div>
        <div class="detail-item"><span>丢弃</span><strong class="mono" data-rec-detail="dropped">${num(item.dropped)}</strong></div>
        <div class="detail-item"><span>错误</span><strong class="cell-sub" data-rec-detail="error">${esc(item.last_error || "—")}</strong></div>
      </div>
      <section class="drawer-section"><div style="display:flex;align-items:center;gap:8px"><h3 style="margin:0">录制目录</h3><button class="btn small ghost" data-rec-copy style="margin-left:auto">复制</button></div><pre class="code wrap">${esc(item.directory || "—")}</pre></section>
      <div class="actions"><button class="btn small" data-rec-detail-toggle ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>${item.active ? "停止录制" : "开始录制"}</button>
        <button class="btn small ghost" data-rec-detail-vod>查看点播</button></div>
    </div>`,
    onClose() { if (timer) clearInterval(timer); },
    onMount(root) {
      let active = item.active;
      const update = async () => {
        if (document.hidden) return;
        let current;
        try { current = ((await apiV1(`/recordings?path=${encodeURIComponent(item.path)}&limit=1`)).items || []).find((entry) => entry.path === item.path); } catch (_) { return; }
        const set = (name, value) => { const node = root.querySelector(`[data-rec-detail="${name}"]`); if (node) node.textContent = value; };
        if (!current) {
          set("status", "已结束");
          active = false;
          const toggle = root.querySelector("[data-rec-detail-toggle]");
          if (toggle) toggle.textContent = "开始录制";
          return;
        }
        active = current.active;
        set("status", active ? "录制中" : "已停止");
        set("started", dateTime(current.started_at));
        set("segments", num(current.segments));
        set("bytes", bytes(current.bytes));
        set("dropped", num(current.dropped));
        set("error", current.last_error || "—");
        const toggle = root.querySelector("[data-rec-detail-toggle]");
        if (toggle) toggle.textContent = active ? "停止录制" : "开始录制";
      };
      timer = setInterval(update, 2000);
      const close = () => root.querySelector("[data-close-drawer]")?.click();
      root.querySelector("[data-rec-copy]").onclick = async () => {
        try { await copyText(item.directory || ""); toast("目录已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      };
      root.querySelector("[data-rec-detail-toggle]").onclick = async (event) => {
        const button = event.currentTarget;
        const action = active ? "stop" : "start";
        button.disabled = true; button.classList.add("loading");
        try { await apiV1(`/recordings/${action}?path=${encodeURIComponent(item.path)}`, { method: "POST" }); toast("操作已提交", "ok"); close(); ctx.reload(); }
        catch (error) { toast(error.message, "bad"); button.disabled = false; button.classList.remove("loading"); }
      };
      root.querySelector("[data-rec-detail-vod]").onclick = () => {
        close();
        location.hash = `#/vod?q=${encodeURIComponent(item.path)}`;
      };
    },
  });
}
