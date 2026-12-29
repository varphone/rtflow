import { apiV1 } from "../api.js";
import { bytes, dateTime, duration, empty, esc, exportCsv, iconSvg } from "../format.js";
import { openDrawer } from "../ui.js";
import { confirmDialog, copyText, toast } from "../ui.js";
import { playUrl } from "../player.js";

function normalizeVods(items) {
  return (items || []).map((item) => ({ ...item, duration_ms: Math.round((item.duration_seconds || 0) * 1000) }));
}

let query = "";
let sort = "recent";
let cacheFilter = "all";
const PAGE_SIZE = 24;

export async function render(params, ctx) {
  query = params?.get("q") || "";
  const linkedSort = params?.get("sort");
  sort = ["recent", "duration", "cached"].includes(linkedSort) ? linkedSort : "recent";
  let page = Math.max(1, Number(params?.get("page") || 1) || 1);
  const linkedCache = params?.get("cache");
  cacheFilter = ["cached", "uncached"].includes(linkedCache) ? linkedCache : "all";
  const payload = await apiV1("/vods");
  const vods = normalizeVods(payload.items || payload);
  const initial = filter(vods, query);
  return {
    title: "点播",
    subtitle: "录制目录与文件 VOD 资源。",
    actions: `<button class="btn small" data-vod-export>导出</button><button class="btn small" data-vod-refresh>刷新</button>`,
    html: `<div class="toolbar"><label class="checkline"><input type="checkbox" data-vod-select-all> 全选</label>
      <div class="search">${iconSvg("search")}<input class="input" type="search" data-vod-search aria-label="搜索点播" value="${esc(query)}" placeholder="搜索点播名称或 ID"></div>
      <select class="input" data-vod-sort aria-label="点播排序" style="width:auto"><option value="recent" ${sort === "recent" ? "selected" : ""}>最新录制</option><option value="duration" ${sort === "duration" ? "selected" : ""}>按时长</option><option value="cached" ${sort === "cached" ? "selected" : ""}>已缓存优先</option></select>
      <div class="seg"><button data-vod-cache-filter="all" aria-pressed="${cacheFilter === "all"}" class="${cacheFilter === "all" ? "active" : ""}">全部</button><button data-vod-cache-filter="cached" aria-pressed="${cacheFilter === "cached"}" class="${cacheFilter === "cached" ? "active" : ""}">已缓存</button><button data-vod-cache-filter="uncached" aria-pressed="${cacheFilter === "uncached"}" class="${cacheFilter === "uncached" ? "active" : ""}">未缓存</button></div>
      <span class="toolbar-end"><span class="meta" data-vod-count>${initial.length} 条 · ${initial.filter((vod) => vod.cached).length} 已缓存</span><span class="meta" data-vod-updated></span>
      <button class="btn small ghost" data-vod-reset ${query.trim() || cacheFilter !== "all" ? "" : "hidden"}>重置</button>
      <button class="btn small ghost" data-vod-copy-bulk disabled>复制所选地址</button>
      ${ctx.readonly ? "" : `<button class="btn small ghost" data-vod-bulk disabled>刷新所选缓存</button>`}</span></div>
      <div data-vod-results>${initial.length ? cards(initial.slice(0, PAGE_SIZE), new Set(), ctx.readonly) : empty("暂无可用的点播资源", "完成一次录制或配置文件 VOD 后显示", "vod", `<a class="btn small" href="#/config/recordings">查看录制任务</a>`)}</div>
      <div class="pager"><span class="meta" data-vod-range></span><div class="pager-buttons"><button class="btn small ghost" data-vod-prev>上一页</button><span class="meta" data-vod-page></span><button class="btn small ghost" data-vod-next>下一页</button></div></div>`,
    mount(root, ctx) {
      const search = root.querySelector("[data-vod-search]");
      const reset = root.querySelector("[data-vod-reset]");
      const results = root.querySelector("[data-vod-results]");
      const count = root.querySelector("[data-vod-count]");
      const updatedLabel = root.querySelector("[data-vod-updated]");
      const markUpdated = () => { if (updatedLabel) updatedLabel.textContent = `更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`; };
      markUpdated();
      const selectAll = root.querySelector("[data-vod-select-all]");
      const sorter = root.querySelector("[data-vod-sort]");
      const bulk = root.querySelector("[data-vod-bulk]");
      const copyBulk = root.querySelector("[data-vod-copy-bulk]");
      const selected = new Set();
      let allVods = vods;
      let visible = initial;
      const sync = () => {
        if (bulk) {
          bulk.disabled = selected.size === 0;
          bulk.textContent = selected.size ? `刷新所选缓存 (${selected.size})` : "刷新所选缓存";
        }
        copyBulk.disabled = selected.size === 0;
        copyBulk.textContent = selected.size ? `复制所选地址 (${selected.size})` : "复制所选地址";
        const pageItems = visible.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE);
        const picked = pageItems.filter((item) => selected.has(item.id)).length;
        selectAll.checked = pageItems.length > 0 && picked === pageItems.length;
        selectAll.indeterminate = picked > 0 && picked < pageItems.length;
      };
      const range = root.querySelector("[data-vod-range]");
      const pageLabel = root.querySelector("[data-vod-page]");
      const prevBtn = root.querySelector("[data-vod-prev]");
      const nextBtn = root.querySelector("[data-vod-next]");
      const paint = () => {
        visible = filter(allVods, search.value);
        const pages = Math.max(1, Math.ceil(visible.length / PAGE_SIZE));
        page = Math.min(Math.max(1, page), pages);
        const start = (page - 1) * PAGE_SIZE;
        const slice = visible.slice(start, start + PAGE_SIZE);
        count.textContent = `${visible.length} 条 · ${visible.filter((item) => item.cached).length} 已缓存`;
        markUpdated();
        reset.hidden = !(query.trim() || cacheFilter !== "all");
        if (range) range.textContent = visible.length ? `${start + 1}–${start + slice.length} / ${visible.length}` : "0 条";
        if (pageLabel) pageLabel.textContent = `${page} / ${pages}`;
        if (prevBtn) prevBtn.disabled = page <= 1;
        if (nextBtn) nextBtn.disabled = page >= pages;
        results.innerHTML = visible.length ? cards(slice, selected, ctx.readonly) : empty("没有匹配的点播", "调整搜索条件", "vod");
        root.querySelectorAll("[data-vod-cache-filter]").forEach((button) => { button.classList.toggle("active", button.dataset.vodCacheFilter === cacheFilter); button.setAttribute("aria-pressed", String(button.dataset.vodCacheFilter === cacheFilter)); });
        sync();
      };
      root.addEventListener("change", (event) => {
        const row = event.target.closest("[data-vod-select]");
        if (row) {
          if (row.checked) selected.add(row.dataset.vodSelect); else selected.delete(row.dataset.vodSelect);
          row.closest(".vod-card")?.classList.toggle("selected", row.checked);
          sync();
          return;
        }
        if (event.target === selectAll) {
          for (const item of visible.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE)) {
            if (selectAll.checked) selected.add(item.id); else selected.delete(item.id);
          }
          paint();
        }
      });
      copyBulk.onclick = async () => {
        if (!selected.size) return;
        const urls = allVods.filter((item) => selected.has(item.id)).map((item) => location.origin + item.playlist);
        try { await copyText(urls.join("\n")); toast(`已复制 ${urls.length} 个地址`, "ok"); }
        catch (_) { toast("复制失败", "bad"); }
      };
      if (bulk) bulk.onclick = async () => {
        if (!selected.size) return;
        if (!await confirmDialog({ title: "刷新点播缓存", message: `刷新所选 ${selected.size} 个点播的生成缓存？`, confirmLabel: "刷新", danger: false })) return;
        bulk.disabled = true; bulk.classList.add("loading");
        copyBulk.disabled = true;
        let failed = 0;
        for (const id of [...selected]) {
          try { await apiV1(`/vods/${encodeURIComponent(id)}/refresh`, { method: "POST" }); }
          catch (_) { failed += 1; }
        }
        toast(failed ? `已刷新 ${selected.size - failed} 个，${failed} 个失败` : `已刷新 ${selected.size} 个缓存`, failed ? "bad" : "ok");
        selected.clear();
        ctx.reload();
      };
      const syncUrl = () => {
        const params = new URLSearchParams();
        if (query.trim()) params.set("q", query.trim());
        if (sort !== "recent") params.set("sort", sort);
        if (cacheFilter !== "all") params.set("cache", cacheFilter);
        if (page > 1) params.set("page", String(page));
        const qs = params.toString();
        history.replaceState(null, "", `#/vod${qs ? `?${qs}` : ""}`);
      };
      search.oninput = () => { query = search.value; page = 1; paint(); syncUrl(); };
      prevBtn?.addEventListener("click", () => { page -= 1; paint(); syncUrl(); });
      nextBtn?.addEventListener("click", () => { page += 1; paint(); syncUrl(); });
      reset.onclick = () => {
        query = ""; cacheFilter = "all"; sort = "recent"; page = 1; search.value = ""; sorter.value = "recent";
        paint(); syncUrl();
      };
      sorter.onchange = () => { sort = sorter.value; page = 1; paint(); syncUrl(); };
      root.querySelectorAll("[data-vod-cache-filter]").forEach((button) => button.onclick = () => {
        cacheFilter = button.dataset.vodCacheFilter;
        page = 1;
        root.querySelectorAll("[data-vod-cache-filter]").forEach((item) => item.classList.toggle("active", item === button));
        paint(); syncUrl();
      });
      root.querySelector("[data-vod-export]").onclick = () => {
        exportCsv(`vod-${new Date().toISOString().slice(0, 10)}.csv`,
          ["id", "title", "duration_ms", "cached", "cache_bytes", "playlist"],
          visible.map((item) => [item.id, item.title, item.duration_ms, item.cached, item.cache_bytes || 0, item.playlist]));
        toast(`已导出 ${visible.length} 条点播`, "ok");
      };
      root.querySelector("[data-vod-refresh]").onclick = () => ctx.reload();
      root.addEventListener("click", async (event) => {
        const target = event.target.closest("[data-action]");
        if (!target) return;
        const vod = visible.find((item) => item.id === target.dataset.id);
        if (target.dataset.action === "detail" && vod) openVodDetail(vod, ctx);
        else if (target.dataset.action === "play" && vod) playUrl(vod.playlist, vod.title, { vod: true });
        else if (target.dataset.action === "play-dash" && vod) playUrl(vod.dash, vod.title, { vod: true, dash: true });
        else if (target.dataset.action === "copy") {
          try { await copyText(target.dataset.url); toast("地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
        } else if (target.dataset.action === "refresh-vod" && vod) {
          target.disabled = true; target.classList.add("loading");
          try { await apiV1(`/vods/${encodeURIComponent(vod.id)}/refresh`, { method: "POST" }); toast("缓存已清除，下次播放重新生成", "ok"); ctx.reload(); }
          catch (error) { toast(error.message, "bad"); target.disabled = false; target.classList.remove("loading"); }
        }
      });
      let cacheRefreshing = false;
      const cacheTimer = setInterval(async () => {
        if (document.hidden || cacheRefreshing) return;
        cacheRefreshing = true;
        try {
          let next;
          try { next = normalizeVods((await apiV1("/vods")).items || []); } catch (_) { return; }
          const before = allVods.map((item) => item.id).join("|");
          const after = next.map((item) => item.id).join("|");
          allVods = next;
          const aliveIds = new Set(next.map((item) => item.id));
          for (const id of [...selected]) {
            if (!aliveIds.has(id)) selected.delete(id);
          }
          sync();
          if (before !== after) {
            if (!results.contains(document.activeElement)) paint();
            else count.textContent = `${visible.length} 条 · ${next.filter((item) => item.cached).length} 已缓存`;
            return;
          }
          for (const item of next) {
            const card = results.querySelector(`[data-vod-card="${CSS.escape(item.id)}"]`);
            if (!card) continue;
            const badge = card.querySelector("[data-vod-cache]");
            if (badge) {
              badge.textContent = item.cached ? "已缓存" : "未缓存";
              badge.classList.toggle("ok", item.cached);
            }
            const durationNode = card.querySelector(".vod-duration");
            if (durationNode) durationNode.textContent = item.duration_ms ? duration(item.duration_ms) : "生成中";
            card.querySelectorAll('[data-action="play"], [data-action="play-dash"]').forEach((button) => { button.disabled = !item.duration_ms; });
          }
          visible = filter(allVods, search.value);
          count.textContent = `${visible.length} 条 · ${visible.filter((item) => item.cached).length} 已缓存`;
          markUpdated();
        } finally {
          cacheRefreshing = false;
        }
      }, 10000);
      return () => clearInterval(cacheTimer);
    },
  };
}

function filter(vods, value) {
  const q = String(value || "").trim().toLowerCase().replace(/^\/+/, "");
  const items = vods.filter((item) => {
    const match = !q || `${item.title} ${item.id}`.toLowerCase().includes(q);
    const cache = cacheFilter === "all" || (cacheFilter === "cached" ? item.cached : !item.cached);
    return match && cache;
  });
  const stamp = (item) => Number(String(item.id).split("@").pop()) || 0;
  if (sort === "duration") items.sort((a, b) => Number(b.duration_ms || 0) - Number(a.duration_ms || 0));
  else if (sort === "cached") items.sort((a, b) => Number(Boolean(b.cached)) - Number(Boolean(a.cached)) || stamp(b) - stamp(a));
  else items.sort((a, b) => stamp(b) - stamp(a));
  return items;
}

function cards(items, selected, readonly = false) {
  return `<div class="vod-grid">${items.map((vod) => {
    const stamp = Number(String(vod.id).split("@").pop());
    return `<article class="vod-card ${selected.has(vod.id) ? "selected" : ""}" data-vod-card="${esc(vod.id)}">
      <label class="vod-check"><input type="checkbox" data-vod-select="${esc(vod.id)}" ${selected.has(vod.id) ? "checked" : ""} aria-label="选择 ${esc(vod.title)}"></label>
      <div class="vod-thumb" style="--hue:${String(vod.id).split("").reduce((hash, char) => (hash * 31 + char.charCodeAt(0)) % 360, 200)}"><span class="vod-play">${iconSvg("play")}</span><span class="vod-duration">${vod.duration_ms ? duration(vod.duration_ms) : "生成中"}</span></div>
      <div class="vod-title"><h3><button class="link-cell" data-action="detail" data-id="${esc(vod.id)}">${esc(vod.title)}</button></h3><div class="cell-sub mono">${esc(vod.id)}</div></div>
      <div class="vod-meta"><span class="badge codec">HLS</span><span class="badge ${vod.cached ? "ok" : ""}" data-vod-cache>${vod.cached ? "已缓存" : "未缓存"}</span>${stamp > 1e12 ? `<span class="cell-sub">${esc(dateTime(stamp / 1000))}</span>` : ""}</div>
      <div class="vod-actions"><button class="btn small primary" data-action="play" data-id="${esc(vod.id)}" aria-label="播放 ${esc(vod.title)}" ${vod.duration_ms ? "" : "disabled title=\"生成中\""}>播放</button>
        <button class="btn small ghost" data-action="detail" data-id="${esc(vod.id)}" aria-label="查看 ${esc(vod.title)} 详情">详情</button>
        <button class="btn small ghost" data-action="play-dash" data-id="${esc(vod.id)}" aria-label="播放 ${esc(vod.title)}（DASH）" ${vod.duration_ms ? "" : "disabled title=\"生成中\""}>DASH</button>
        <button class="btn small" data-action="copy" data-url="${esc(location.origin + vod.playlist)}">复制地址</button>
        ${readonly ? "" : `<button class="btn small ghost" data-action="refresh-vod" data-id="${esc(vod.id)}" aria-label="刷新 ${esc(vod.title)} 缓存">刷新缓存</button>`}</div>
    </article>`;
  }).join("")}</div>`;
}


function openVodDetail(vod, ctx) {
  const stamp = Number(String(vod.id).split("@").pop());
  const recorded = stamp > 1e12 ? dateTime(stamp / 1000) : "—";
  openDrawer({
    title: vod.title,
    description: "HLS / DASH 点播资源详情。",
    showSubmit: false,
    body: `<div class="stack">
      <div class="detail-grid">
        <div class="detail-item"><span>时长</span><strong class="mono">${vod.duration_ms ? duration(vod.duration_ms) : "生成中"}</strong></div>
        <div class="detail-item"><span>录制时间</span><strong>${esc(recorded)}</strong></div>
        <div class="detail-item"><span>格式</span><strong>HLS · MPEG-TS${vod.dash ? " / DASH · fMP4" : ""}</strong></div>
        <div class="detail-item"><span>缓存</span><strong>${vod.cached ? `已生成 · ${bytes(vod.cache_bytes)}` : "未生成"}</strong></div>
        <div class="detail-item"><span>资源 ID</span><strong class="mono">${esc(vod.id)}</strong></div>
      </div>
      <section class="drawer-section"><h3>播放地址</h3>
        <div class="endpoint"><span class="endpoint-label">HLS</span><code>${esc(location.origin + vod.playlist)}</code><button class="btn small ghost" data-vod-copy>复制</button></div>
        ${vod.dash ? `<div class="endpoint"><span class="endpoint-label">DASH</span><code>${esc(location.origin + vod.dash)}</code><button class="btn small ghost" data-vod-copy-dash>复制</button></div>` : ""}
      </section>
      <div class="actions"><button class="btn small primary" data-vod-play ${vod.duration_ms ? "" : "disabled title=\"生成中\""}>播放</button><button class="btn small" data-vod-play-dash ${vod.duration_ms ? "" : "disabled title=\"生成中\""}>预览 DASH</button><button class="btn small ghost" data-vod-refresh ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>刷新生成缓存</button><button class="btn small ghost" data-vod-recording>查看录制</button></div>
    </div>`,
    onMount(root) {
      const close = () => root.querySelector("[data-close-drawer]")?.click();
      root.querySelector("[data-vod-copy]").onclick = async () => {
        try { await copyText(location.origin + vod.playlist); toast("地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      };
      root.querySelector("[data-vod-copy-dash]")?.addEventListener("click", async () => {
        try { await copyText(location.origin + vod.dash); toast("DASH 地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      });
      root.querySelector("[data-vod-play]").onclick = () => { close(); playUrl(vod.playlist, vod.title, { vod: true }); };
      root.querySelector("[data-vod-play-dash]").onclick = () => { close(); playUrl(vod.dash, vod.title, { vod: true, dash: true }); };
      root.querySelector("[data-vod-refresh]").onclick = async (event) => {
        const button = event.currentTarget;
        button.disabled = true; button.classList.add("loading");
        try { await apiV1(`/vods/${encodeURIComponent(vod.id)}/refresh`, { method: "POST" }); toast("缓存已清除，下次播放重新生成", "ok"); close(); ctx.reload(); }
        catch (error) { toast(error.message, "bad"); button.disabled = false; button.classList.remove("loading"); }
      };
      root.querySelector("[data-vod-recording]").onclick = () => {
        const path = String(vod.title).split("/").slice(0, -1).join("/");
        close();
        location.hash = `#/config/recordings?q=${encodeURIComponent(path)}`;
      };
    },
  });
}
