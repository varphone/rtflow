import { apiV1 } from "../api.js";
import { dateTime, empty, esc, exportCsv, iconSvg, isoTime } from "../format.js";
import { confirmDialog, copyText, openDrawer, syncSegmented, syncSortAria, toast } from "../ui.js";
import { openPathDrawer } from "../forms/path.js";

let query = "";
let sort = { field: "name", dir: 1 };
let stateFilter = "all";

export async function render(params, ctx) {
  query = params?.get("q") || "";
  const linkedState = params?.get("state");
  stateFilter = ["enabled", "disabled"].includes(linkedState) ? linkedState : "all";
  const field = params?.get("sort");
  if (["name", "source", "max_readers", "updated_at"].includes(field)) {
    sort = { field, dir: params?.get("dir") === "-1" ? -1 : 1 };
  } else {
    sort = { field: "name", dir: 1 };
  }
  const [paths, system] = await Promise.all([apiV1("/paths/config"), apiV1("/system")]);
  const all = Array.isArray(paths) ? paths : paths.items || [];
  const initial = view(all);
  return {
    title: "路径",
    subtitle: "路径策略、发布/观看开关与录制。",
    actions: `<button class="btn small" data-action="export">导出</button>${ctx.readonly ? "" : `<button class="btn small primary" data-action="create">新建路径</button>`}<button class="btn small" data-action="refresh">刷新</button>`,
    html: `<div class="toolbar"><div class="search">${iconSvg("search")}<input class="input" type="search" data-path-search aria-label="搜索路径" value="${esc(query)}" placeholder="搜索路径"></div><div class="seg"><button data-path-state="all" aria-pressed="${stateFilter === "all"}" class="${stateFilter === "all" ? "active" : ""}">全部</button><button data-path-state="enabled" aria-pressed="${stateFilter === "enabled"}" class="${stateFilter === "enabled" ? "active" : ""}">启用</button><button data-path-state="disabled" aria-pressed="${stateFilter === "disabled"}" class="${stateFilter === "disabled" ? "active" : ""}">停用</button></div><span class="meta" data-path-count>${initial.length} 条 · ${initial.filter((item) => item.enabled).length} 启用</span><button class="btn small ghost" data-path-reset ${query.trim() || stateFilter !== "all" ? "" : "hidden"}>重置</button></div>
      <section class="panel" data-path-panel>${initial.length ? table(initial, ctx.readonly) : empty("暂无路径记录", ctx.readonly ? "当前为只读模式，路径由服务端配置提供" : "新建路径或通过配置提供 glob 规则", "paths", ctx.readonly ? "" : `<a class="btn small" href="#/config/paths?new=1">新建路径</a>`)}</section>`,
    mount(root, ctx) {
      ctx.setRefresh(() => ctx.reload({ silent: true }));
      const panel = root.querySelector("[data-path-panel]");
      const count = root.querySelector("[data-path-count]");
      const search = root.querySelector("[data-path-search]");
      const reset = root.querySelector("[data-path-reset]");
      syncSortAria(root.querySelector(".panel"), sort);
      let visible = initial;
      const syncState = () => syncSegmented(root, "[data-key-state]", (item) => item.dataset.keyState === stateFilter);
      const paint = () => {
        visible = view(all);
        count.textContent = `${visible.length} 条 · ${visible.filter((item) => item.enabled).length} 启用`;
        reset.hidden = !(query.trim() || stateFilter !== "all");
        panel.innerHTML = visible.length ? table(visible, ctx.readonly) : empty("没有匹配的路径", "调整搜索条件或新建路径", "paths");
        syncSortAria(panel, sort);
      };
      const syncUrl = (push = false) => {
        const params = new URLSearchParams();
        if (query.trim()) params.set("q", query.trim());
        if (stateFilter !== "all") params.set("state", stateFilter);
        if (sort.field !== "name" || sort.dir !== 1) params.set("sort", sort.field);
        if (sort.dir === -1) params.set("dir", "-1");
        const qs = params.toString();
        (push ? history.pushState : history.replaceState).call(history, null, "", `#/config/paths${qs ? `?${qs}` : ""}`);
      };
      search.oninput = () => { query = search.value; paint(); syncUrl(); };
      reset.onclick = () => {
        query = ""; stateFilter = "all"; search.value = "";
        syncState();
        paint(); syncUrl(true);
      };
      root.querySelectorAll("[data-path-state]").forEach((button) => button.onclick = () => {
        stateFilter = button.dataset.pathState;
        syncState();
        paint(); syncUrl(true);
      });
      root.querySelector("[data-action=refresh]").onclick = () => ctx.reload();
      root.querySelector("[data-action=export]").onclick = () => {
        exportCsv(`paths-${new Date().toISOString().slice(0, 10)}.csv`,
          ["name", "source", "enabled", "publish", "read", "record", "max_readers", "tenant", "updated_at"],
          visible.map((item) => [item.name, item.source, item.enabled, item.publish, item.read, item.record, item.max_readers || 0, item.tenant || "", isoTime(item.updated_at)]));
        toast(`已导出 ${visible.length} 条路径`, "ok");
      };
      root.querySelector("[data-action=create]")?.addEventListener("click", () => openPathDrawer(null, () => ctx.reload()));
      if (!ctx.readonly && params?.get("new") === "1") {
        history.replaceState(null, "", "#/config/paths");
        openPathDrawer(null, () => ctx.reload());
      }
      root.addEventListener("click", async (event) => {
        const sorter = event.target.closest("[data-sort]");
        if (sorter) {
          const field = sorter.dataset.sort;
          sort = { field, dir: sort.field === field ? -sort.dir : 1 };
          paint();
          syncUrl(true);
          return;
        }
        const target = event.target.closest("[data-action]");
        if (!target || !["detail", "edit", "toggle", "kick", "delete"].includes(target.dataset.action)) return;
        const item = visible.find((entry) => entry.name === target.dataset.name);
        if (!item) return;
        if (target.dataset.action === "detail") return openPathDetail(item, system, ctx, all.map((entry) => entry.name));
        if (target.dataset.action === "edit") return openPathDrawer(item, () => ctx.reload());
        if (target.dataset.action === "toggle") {
          target.disabled = true; target.classList.add("loading");
          try { await apiV1("/paths/" + encodeURIComponent(item.name), { method: "PATCH", body: { enabled: !item.enabled }, headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast(item.enabled ? "路径已停用" : "路径已启用", "ok"); ctx.reload(); }
          catch (error) { toast(error.message, "bad"); target.disabled = false; target.classList.remove("loading"); }
          return;
        }
        if (target.dataset.action === "kick") {
          if (!await confirmDialog({ title: "断开连接", message: `断开路径 ${item.name} 的全部发布者与观看者？`, confirmLabel: "断开", danger: true })) return;
          target.disabled = true; target.classList.add("loading");
          try { await apiV1("/kick?path=" + encodeURIComponent(item.name), { method: "POST" }); toast("已断开", "ok"); ctx.reload(); }
          catch (error) { toast(error.message, "bad"); target.disabled = false; target.classList.remove("loading"); }
        }
        if (target.dataset.action === "delete") {
          if (!await confirmDialog({ title: "删除路径", message: `删除 ${item.name}？`, confirmLabel: "删除", danger: true, requireText: item.name })) return;
          target.disabled = true; target.classList.add("loading");
          try { await apiV1("/paths/" + encodeURIComponent(item.name), { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast("路径已删除", "ok"); ctx.reload(); }
          catch (error) { toast(error.message, "bad"); target.disabled = false; target.classList.remove("loading"); }
        }
      });
    },
  };
}

function view(all) {
  const q = query.trim().toLowerCase();
  const items = all.filter((item) => {
    const match = !q || item.name.toLowerCase().includes(q);
    const state = stateFilter === "all" || (stateFilter === "enabled" ? item.enabled : !item.enabled);
    return match && state;
  });
  const value = (item) => {
    if (sort.field === "name") return item.name.toLowerCase();
    if (sort.field === "updated_at") return Number(item.updated_at || 0);
    if (sort.field === "max_readers") return Number(item.max_readers || Number.MAX_SAFE_INTEGER);
    return String(item.source || "");
  };
  return items.sort((left, right) => {
    const a = value(left), b = value(right);
    return (a < b ? -1 : a > b ? 1 : 0) * sort.dir;
  });
}

function sourceLabel(item) {
  if (item.source === "config") return "配置（只读）";
  if (item.source === "dynamic") return "动态";
  return item.source || "—";
}

function pathWritable(item) {
  return item.source !== "config" && item.metadata?.managed_by !== "rtsp-pull";
}

function table(items, readonly = false) {
  const arrow = (field) => sort.field === field ? (sort.dir > 0 ? " ↑" : " ↓") : " ↕";
  return `<div class="table-wrap" tabindex="0" role="region" aria-label="数据表，可横向滚动"><table class="data paths-table"><caption class="sr-only">共 ${items.length} 条路径</caption><thead><tr>
    <th><button class="sort-btn" data-sort="name">路径${arrow("name")}</button></th>
    <th><button class="sort-btn" data-sort="source">来源${arrow("source")}</button></th>
    <th>发布 / 观看</th><th>录制</th>
    <th><button class="sort-btn" data-sort="max_readers">最大读者${arrow("max_readers")}</button></th>
    <th><button class="sort-btn" data-sort="updated_at">更新时间${arrow("updated_at")}</button></th><th></th></tr></thead><tbody>
    ${items.map((item) => `<tr><td><button class="link-cell mono" data-action="detail" data-name="${esc(item.name)}" title="/${esc(item.name)}">/${esc(item.name)}</button><div class="cell-sub">${item.enabled ? "启用" : "停用"}</div></td>
      <td><span class="badge">${esc(sourceLabel(item))}</span>${item.metadata?.managed_by === "rtsp-pull" ? '<span class="badge codec" style="margin-left:4px">拉流托管</span>' : ""}</td><td>${item.publish ? '<span class="badge ok">发布</span>' : ""} ${item.read ? '<span class="badge ok">观看</span>' : '<span class="badge bad">不可读</span>'}</td>
      <td>${item.record ? '<span class="badge ok">开启</span>' : "—"}</td><td class="mono">${item.max_readers || "∞"}</td><td>${dateTime(item.updated_at)}</td>
      <td><div class="row-actions">${!readonly && pathWritable(item) ? `<button class="btn small" data-action="edit" data-name="${esc(item.name)}">编辑</button><button class="btn small ghost" data-action="toggle" data-name="${esc(item.name)}">${item.enabled ? "停用" : "启用"}</button>` : ""}${readonly ? "" : `<button class="btn small ghost" data-action="kick" data-name="${esc(item.name)}">断开</button>`}${!readonly && pathWritable(item) ? `<button class="btn small danger strong" data-action="delete" data-name="${esc(item.name)}">删除</button>` : ""}</div></td></tr>`).join("")}
  </tbody></table></div>`;
}


function openPathDetail(item, system, ctx, taken = []) {
  const base = String(system.rtmp_base || `rtmp://${location.hostname}:1935`).replace(/\/$/, "");
  const rtsp = String(system.rtsp_base || `rtsp://${location.hostname}:8554`).replace(/\/$/, "");
  const hls = `${location.origin}${system.hls_prefix || "/hls"}/${item.name}/index.m3u8`;
  const dash = `${location.origin}/dash/${item.name}/manifest.mpd`;
  const endpoint = (label, url) => `<div class="endpoint"><span class="endpoint-label">${label}</span><code>${esc(url)}</code><button class="btn small ghost" data-copy="${esc(url)}">复制</button></div>`;
  const flags = [item.publish && "发布", item.read && "观看", item.record && "录制"].filter(Boolean).join(" · ") || "无";
  const protocols = [item.hls && "HLS", item.dash && "DASH", item.flv && "HTTP-FLV", item.webrtc && "WebRTC"].filter(Boolean).join(" · ") || "未开启输出";
  openDrawer({
    title: `/${item.name}`,
    description: "路径策略、输出协议与关联资源。",
    showSubmit: false,
    body: `<div class="stack">
      <div class="detail-grid">
        <div class="detail-item"><span>状态</span><strong>${item.enabled ? "启用" : "停用"}</strong></div>
        <div class="detail-item"><span>来源</span><strong>${esc(sourceLabel(item))}${item.metadata?.managed_by === "rtsp-pull" ? " · 拉流托管" : ""}</strong></div>
        <div class="detail-item"><span>允许操作</span><strong>${esc(flags)}</strong></div>
        <div class="detail-item"><span>最大读者</span><strong class="mono">${item.max_readers || "∞"}</strong></div>
        <div class="detail-item"><span>租户</span><strong>${esc(item.tenant || "—")}</strong></div>
        <div class="detail-item"><span>修订</span><strong class="mono">${esc(item.revision || 1)}</strong></div>
      </div>
      <section class="drawer-section"><h3>输出协议</h3><div class="feature-list">${protocols.split(" · ").map((value) => `<span class="badge">${esc(value)}</span>`).join("")}</div></section>
      <section class="drawer-section"><h3>时间信息</h3><div class="detail-grid">
        <div class="detail-item"><span>创建</span><strong>${esc(dateTime(item.created_at))}</strong></div>
        <div class="detail-item"><span>更新</span><strong>${esc(dateTime(item.updated_at))}</strong></div>
      </div></section>
      <section class="drawer-section"><h3>标签与有效期</h3><div class="detail-grid">
        <div class="detail-item"><span>标签</span><strong class="mono">${esc(Object.entries(item.labels || {}).map(([key, value]) => `${key}=${value}`).join(" · ") || "—")}</strong></div>
        <div class="detail-item"><span>元数据</span><strong class="mono">${esc(item.metadata == null ? "—" : JSON.stringify(item.metadata))}</strong></div>
        <div class="detail-item"><span>过期时间</span><strong>${item.expires_at ? esc(dateTime(item.expires_at)) : "不过期"}</strong></div>
      </div></section>
      <section class="drawer-section"><h3>访问地址</h3>${endpoint("HLS", hls)}${item.dash ? endpoint("DASH", dash) : ""}${endpoint("RTSP", `${rtsp}/${item.name}`)}${endpoint("RTMP", `${base}/${item.name}`)}</section>
      <section class="drawer-section"><h3>关联资源</h3><div class="actions">
        <button class="btn small" data-goto="#/live?q=${encodeURIComponent(item.name)}">查看直播</button>
        <button class="btn small" data-goto="#/vod?q=${encodeURIComponent(item.name)}">查看点播</button>
        <button class="btn small" data-goto="#/config/recordings?q=${encodeURIComponent(item.name)}">查看录制</button>
      </div></section>
      <div class="actions"><button class="btn small" data-detail-edit ${!pathWritable(item) || ctx.readonly ? "disabled title=\"只读\u200b来源不可写\"" : ""}>编辑策略</button><button class="btn small ghost" data-detail-clone ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>复制路径</button><button class="btn small danger" data-detail-kick ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>断开该路径</button></div>
    </div>`,
    onMount(root) {
      root.querySelectorAll("[data-copy]").forEach((button) => button.onclick = async () => {
        try { await copyText(button.dataset.copy); toast("地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      });
      root.querySelectorAll("[data-goto]").forEach((button) => button.onclick = () => {
        root.querySelector("[data-close-drawer]")?.click();
        location.hash = button.dataset.goto;
      });
      root.querySelector("[data-detail-edit]").onclick = () => {
        root.querySelector("[data-close-drawer]")?.click();
        openPathDrawer(item, () => ctx.reload());
      };
      root.querySelector("[data-detail-clone]").onclick = () => {
        root.querySelector("[data-close-drawer]")?.click();
        openPathDrawer(item, () => ctx.reload(), { clone: true, taken });
      };
      root.querySelector("[data-detail-kick]").onclick = async (event) => {
        if (!await confirmDialog({ title: "断开连接", message: `断开路径 ${item.name} 的全部发布者与观看者？`, confirmLabel: "断开", danger: true })) return;
        const button = event.currentTarget;
        button.disabled = true; button.classList.add("loading");
        try { await apiV1("/kick?path=" + encodeURIComponent(item.name), { method: "POST" }); toast("已断开", "ok"); root.querySelector("[data-close-drawer]")?.click(); ctx.reload(); }
        catch (error) { toast(error.message, "bad"); button.disabled = false; button.classList.remove("loading"); }
      };
    },
  });
}
