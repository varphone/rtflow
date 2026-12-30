import { apiV1 } from "../api.js";
import { bytes, empty, esc, exportCsv, iconSvg, num, stateBadge, statusInfo } from "../format.js";
import { closeDialog, confirmDialog, copyText, openDialog, openDrawer, syncSegmented, syncSortAria, toast } from "../ui.js";
import { openProxyDrawer } from "../forms/proxy.js";

let query = "";
let filter = "all";
let sort = { field: "path", dir: 1 };

export async function render(params, ctx) {
  query = params?.get("q") || "";
  const linkedState = params?.get("state");
  filter = ["all", "streaming", "idle", "backoff", "describing", "scheduled", "disabled"].includes(linkedState) ? linkedState : "all";
  const field = params?.get("sort");
  if (["path", "state", "attempts"].includes(field)) {
    sort = { field, dir: params?.get("dir") === "-1" ? -1 : 1 };
  } else {
    sort = { field: "path", dir: 1 };
  }
  const [status, config] = await Promise.all([apiV1("/proxies"), apiV1("/proxies/config")]);
  let onvif = false;
  try { await apiV1("/onvif/status"); onvif = true; } catch (_) { /* feature disabled */ }
  const statuses = status.proxies || [];
  const configs = config.mounts || [];
  const all = statuses.map((entry) => Object.assign({}, configs.find((mount) => mount.path === entry.path) || {}, entry));
  // Config mounts without a runtime status (disabled mounts, or
  // registration not yet attempted) must stay visible/editable.
  const knownPaths = new Set(all.map((entry) => entry.path));
  for (const mount of configs) {
    if (!knownPaths.has(mount.path)) {
      all.push(Object.assign({}, mount, { state: mount.enabled ? "idle" : "disabled" }));
    }
  }
  const initial = view(all);
  return {
    title: "RTSP 拉流",
    subtitle: "主动拉取第三方 RTSP 设备，支持直播、录制与点播。",
    actions: `${onvif && !ctx.readonly ? '<button class="btn small" data-onvif-discover>发现设备</button>' : ""}<button class="btn small" data-proxy-export>导出</button>${ctx.readonly ? "" : `<button class="btn small primary" data-action="create">新增拉流</button>`}<button class="btn small" data-action="refresh">刷新</button>`,
    html: `<div class="toolbar"><div class="search">${iconSvg("search")}<input class="input" type="search" data-proxy-search aria-label="搜索 RTSP 拉流" value="${esc(query)}" placeholder="搜索路径或上游"></div>
      <div class="seg">${["all", "streaming", "idle", "backoff", "describing", "scheduled", "disabled"].map((state) => `<button data-proxy-filter="${state}" aria-pressed="${filter === state}" class="${filter === state ? "active" : ""}">${state === "all" ? "全部" : statusInfo(state).label}</button>`).join("")}</div>
      <span class="meta" data-proxy-count>${initial.length} 条 · ${initial.filter((item) => item.state === "streaming").length} 推流中 · ${initial.filter((item) => item.recording?.active).length} 录制中</span><button class="btn small ghost" data-proxy-reset ${query.trim() || filter !== "all" ? "" : "hidden"}>重置</button></div>
      <section class="panel" data-proxy-panel>${initial.length ? table(initial, ctx.readonly) : empty("暂无拉流源", ctx.readonly ? "当前为只读模式" : "新增一个 RTSP 上游开始主动拉流", "proxy", ctx.readonly ? "" : `<a class="btn small" href="#/config/proxies?new=1">新增拉流</a>`)}</section>`,
    mount(root, ctx) {
      ctx.setRefresh(() => ctx.reload({ silent: true }));
      const panel = root.querySelector("[data-proxy-panel]");
      const count = root.querySelector("[data-proxy-count]");
      const search = root.querySelector("[data-proxy-search]");
      const reset = root.querySelector("[data-proxy-reset]");
      syncSortAria(root.querySelector(".panel"), sort);
      let visible = initial;
      const paint = () => {
        visible = view(all);
        count.textContent = `${visible.length} 条 · ${visible.filter((item) => item.state === "streaming").length} 推流中 · ${visible.filter((item) => item.recording?.active).length} 录制中`;
        reset.hidden = !(query.trim() || filter !== "all");
        syncSegmented(root, "[data-proxy-filter]", (button) => button.dataset.proxyFilter === filter);
        panel.innerHTML = visible.length ? table(visible, ctx.readonly) : empty("没有匹配的拉流源", "调整搜索或状态筛选", "proxy");
        syncSortAria(panel, sort);
      };
      const syncUrl = (push = false) => {
        const params = new URLSearchParams();
        if (query.trim()) params.set("q", query.trim());
        if (filter !== "all") params.set("state", filter);
        if (sort.field !== "path" || sort.dir !== 1) params.set("sort", sort.field);
        if (sort.dir === -1) params.set("dir", "-1");
        const qs = params.toString();
        (push ? history.pushState : history.replaceState).call(history, null, "", `#/config/proxies${qs ? `?${qs}` : ""}`);
      };
      search.oninput = () => { query = search.value; paint(); syncUrl(); };
      reset.onclick = () => {
        query = ""; filter = "all"; search.value = "";
        paint(); syncUrl(true);
      };
      root.querySelectorAll("[data-proxy-filter]").forEach((button) => button.onclick = () => { filter = button.dataset.proxyFilter; paint(); syncUrl(true); });
      root.querySelector("[data-action=refresh]").onclick = () => ctx.reload();
      root.querySelector("[data-proxy-export]").onclick = () => {
        exportCsv(`proxies-${new Date().toISOString().slice(0, 10)}.csv`,
          ["path", "state", "mode", "outputs", "schedule", "recording", "upstreams", "subscribers", "tracks", "attempts", "bytes", "last_error"],
          visible.map((item) => [item.path, item.state || "", item.mode || "", outputsSummary(item.outputs), item.schedule ? scheduleSummary(item.schedule) : "", item.recording?.active ? "recording" : "", (item.upstreams || []).map((upstream) => maskUrl(upstream.url)).join(" "), item.subscribers || 0, item.tracks || 0, item.attempts || 0, item.bytes || 0, item.last_error || ""]));
        toast(`已导出 ${visible.length} 条拉流源`, "ok");
      };
      root.querySelector("[data-action=create]")?.addEventListener("click", () => openProxyDrawer(null, () => ctx.reload()));
      if (onvif && !ctx.readonly) root.querySelector("[data-onvif-discover]")?.addEventListener("click", () => openOnvifDiscovery(ctx, all.map((item) => item.path)));
      if (!ctx.readonly && params?.get("new") === "1") {
        history.replaceState(null, "", "#/config/proxies");
        openProxyDrawer(null, () => ctx.reload());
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
        if (!target) return;
        const path = target.dataset.path;
        const item = visible.find((entry) => entry.path === path);
        if (!item) return;
        if (target.dataset.action === "detail") {
          openProxyDetail(item, ctx, all.map((entry) => entry.path));
        } else if (target.dataset.action === "edit") {
          openProxyDrawer(item, () => ctx.reload());
        } else if (target.dataset.action === "restart") {
          try {
            const result = await apiV1("/proxies/restart?path=" + encodeURIComponent(path), { method: "POST" });
            toast(result.pending ? "重启已排队，等待当前订阅结束" : "重启已提交", "ok");
            ctx.reload();
          } catch (error) { toast(error.message, "bad"); }
        } else if (target.dataset.action === "probe") {
          await probeProxy(path);
        } else if (target.dataset.action === "delete") {
          if (!await confirmDialog({ title: "删除拉流源", message: `删除 ${path}？同时停止拉流并移除受管输出策略。`, confirmLabel: "删除", danger: true, requireText: path })) return;
          try { await apiV1("/proxies?path=" + encodeURIComponent(path), { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast("拉流源已删除", "ok"); ctx.reload(); }
          catch (error) { toast(error.message, "bad"); }
        }
      });
    },
  };
}

function view(all) {
  const q = query.trim().toLowerCase();
  const items = all.filter((item) => {
    const match = !q || item.path.toLowerCase().includes(q) || maskUrl(item.upstream || "").toLowerCase().includes(q);
    return match && (filter === "all" || item.state === filter);
  });
  const value = (item) => sort.field === "state" ? String(item.state || "") : sort.field === "attempts" ? Number(item.attempts || 0) : String(item.path || "");
  return items.sort((left, right) => {
    const a = value(left), b = value(right);
    return (a < b ? -1 : a > b ? 1 : 0) * sort.dir;
  });
}

function scheduleSummary(schedule) {
  if (!schedule) return "—";
  const names = { mon: "周一", tue: "周二", wed: "周三", thu: "周四", fri: "周五", sat: "周六", sun: "周日" };
  const days = schedule.days || [];
  const workdays = days.length === 5 && days.every((day) => ["mon", "tue", "wed", "thu", "fri"].includes(day));
  const label = days.length === 7 ? "每天" : workdays ? "工作日" : days.map((day) => names[day] || day).join("、");
  const overnight = String(schedule.start) > String(schedule.end);
  return `${label} ${schedule.start}–${overnight ? "次日 " : ""}${schedule.end}`;
}

function outputsSummary(outputs) {
  if (!outputs) return "输出由路径策略管理";
  const parts = [];
  if (outputs.hls) parts.push("HLS");
  if (outputs.flv) parts.push("FLV");
  if (outputs.dash) parts.push("DASH");
  if (outputs.webrtc) parts.push("WebRTC");
  if (outputs.record) parts.push("录制");
  return parts.length ? parts.join(" · ") : "仅拉流";
}

function protocolSummary(outputs) {
  if (!outputs) return "由路径策略管理";
  const parts = [];
  if (outputs.read) parts.push("RTSP");
  if (outputs.hls) parts.push("HLS");
  if (outputs.flv) parts.push("HTTP-FLV");
  if (outputs.dash) parts.push("DASH");
  if (outputs.webrtc) parts.push("WebRTC");
  return parts.length ? parts.join(" · ") : "—";
}

function recordingLabel(item) {
  if (item.recording?.active) return "录制中";
  if (item.outputs?.record) return "等待录制";
  return "关闭";
}

function maskUrl(url) {
  const value = String(url || "");
  const match = value.match(/^([a-z][a-z0-9+.-]*:\/\/)([^\/@]*)@/i);
  if (!match || !match[2].includes(":")) return value;
  return `${match[1]}${match[2].split(":")[0]}:***@${value.slice(match[0].length)}`;
}

function table(items, readonly = false) {
  const arrow = (field) => sort.field === field ? (sort.dir > 0 ? " ↑" : " ↓") : " ↕";
  return `<div class="table-wrap" tabindex="0" role="region" aria-label="数据表，可横向滚动"><table class="data proxies-table"><caption class="sr-only">共 ${items.length} 条拉流源</caption><thead><tr>
    <th><button class="sort-btn" data-sort="path">路径${arrow("path")}</button></th>
    <th><button class="sort-btn" data-sort="state">状态${arrow("state")}</button></th><th>上游</th><th>订阅</th><th>轨道</th>
    <th><button class="sort-btn" data-sort="attempts">重试${arrow("attempts")}</button></th><th>错误</th><th></th></tr></thead><tbody>
    ${items.map((item) => `<tr><td><button class="link-cell mono" data-action="detail" data-path="${esc(item.path)}" title="${esc(item.path)}">${esc(item.path)}</button><div class="cell-sub" title="${esc(outputsSummary(item.outputs))}">${esc(outputsSummary(item.outputs))}${item.recording?.active ? ' <span class="badge ok">录制中</span>' : ""}${item.schedule ? ` <span class="badge" title="${esc(scheduleSummary(item.schedule))}">定时</span>` : ""}</div></td><td>${stateBadge(item.state)}</td><td class="mono" title="${esc(maskUrl(item.upstream || "—"))}">${esc(maskUrl(item.upstream || "—"))}</td>
      <td class="mono">${num(item.subscribers)}</td><td class="mono">${num(item.tracks)}</td><td class="mono">${num(item.attempts)}</td><td class="cell-sub" title="${esc(item.last_error || "—")}">${esc(item.last_error || "—")}</td>
      <td><div class="row-actions">${readonly ? "" : `<button class="btn small" data-action="edit" data-path="${esc(item.path)}">编辑</button>
        <button class="btn small ghost" data-action="restart" data-path="${esc(item.path)}" ${item.state === "scheduled" ? "disabled" : ""}>重启</button>
        <button class="btn small ghost" data-action="probe" data-path="${esc(item.path)}">探测</button>
        <button class="btn small danger strong" data-action="delete" data-path="${esc(item.path)}">删除</button>`}</div></td></tr>`).join("")}
  </tbody></table></div>`;
}


async function probeProxy(path) {
  try {
    const result = await apiV1("/proxies/probe?path=" + encodeURIComponent(path), { method: "POST" });
    openDialog({ title: "上游探测", body: `<div class="note">${esc(result.session_name || "")}</div><pre class="code">${esc(JSON.stringify(result.tracks || [], null, 2))}</pre>`, footer: `<button class="btn" data-close-dialog>关闭</button>` });
  } catch (error) { toast(error.message, "bad"); }
}

function openOnvifDiscovery(ctx, taken = []) {
  const takenPaths = new Set(taken);
  const uniquePath = (host, token) => {
    const safe = String(token || "profile").replace(/[^A-Za-z0-9_.-]+/g, "-").replace(/^-+|-+$/g, "") || "profile";
    const base = `/onvif/${String(host || "device").replace(/[^A-Za-z0-9_.-]+/g, "-")}/${safe}`;
    let path = base;
    let index = 2;
    while (takenPaths.has(path)) path = `${base}-${index++}`;
    takenPaths.add(path);
    return path;
  };
  openDialog({
    title: "ONVIF 设备发现",
    body: `<div class="stack">
      <div class="note">扫描局域网中的 ONVIF 设备（WS-Discovery，约 3 秒）。选择设备后输入账号密码获取 RTSP 地址。</div>
      <div data-onvif-results><div class="skeleton" style="height:60px"></div></div>
    </div>`,
    footer: `<button class="btn" data-onvif-rescan>重新扫描</button><button class="btn" data-close-dialog>关闭</button>`,
    onMount(root) {
      const results = root.querySelector("[data-onvif-results]");
      let scanning = false;
      const scan = async () => {
        if (scanning) return;
        scanning = true;
        results.innerHTML = `<div class="note">正在扫描局域网…</div>`;
        try {
          const payload = await apiV1("/onvif/discover", { method: "POST", body: { timeout_ms: 3000 } });
          const devices = payload.devices || [];
          if (!devices.length) {
            results.innerHTML = empty("没有发现设备", "确认设备与服务器在同一网段，且已启用 ONVIF", "proxy");
            return;
          }
          results.innerHTML = `<div class="stack">${devices.map(deviceCard).join("")}</div>`;
          bindDevices();
        } catch (error) {
          results.innerHTML = `<div class="error-banner" role="alert">${esc(error.message)}</div>`;
        } finally {
          scanning = false;
        }
      };
      const deviceCard = (device, index) => `<div class="detail-item" data-onvif-device data-index="${index}" data-xaddr="${esc(device.xaddr || "")}">
        <span>${esc(device.name || "ONVIF 设备")}</span>
        <strong class="mono">${esc(device.xaddr || device.endpoint || "—")}</strong>
        <small>${esc(device.types || "")}</small>
        <div class="field-row" style="margin-top:8px">
          <input class="input" data-onvif-user placeholder="用户名" autocomplete="username">
          <input class="input" type="password" data-onvif-pass placeholder="密码" autocomplete="current-password">
        </div>
        <div class="actions" style="margin-top:8px"><button class="btn small" data-onvif-inspect>获取流地址</button></div>
        <div data-onvif-profiles></div>
      </div>`;
      const bindDevices = () => {
        root.querySelectorAll("[data-onvif-device]").forEach((card) => {
          const button = card.querySelector("[data-onvif-inspect]");
          button.onclick = async () => {
            button.disabled = true;
            button.classList.add("loading");
            const profiles = card.querySelector("[data-onvif-profiles]");
            profiles.innerHTML = `<div class="note">正在读取设备信息与流地址…</div>`;
            try {
              const details = await apiV1("/onvif/inspect", { method: "POST", body: {
                xaddr: card.dataset.xaddr,
                username: card.querySelector("[data-onvif-user]").value.trim() || null,
                password: card.querySelector("[data-onvif-pass]").value || null,
              } });
              renderProfiles(card, details);
            } catch (error) {
              profiles.innerHTML = `<div class="error-banner" role="alert">${esc(error.message)}</div>`;
            } finally {
              button.disabled = false;
              button.classList.remove("loading");
            }
          };
        });
      };
      const renderProfiles = (card, details) => {
        const info = details.device || {};
        const summary = [info.manufacturer, info.model, info.firmware_version].filter(Boolean).join(" · ");
        const profiles = details.profiles || [];
        const container = card.querySelector("[data-onvif-profiles]");
        container.innerHTML = `<div class="stack" style="margin-top:8px">
          <div class="note">${esc(summary || "已连接设备")}${details.media_xaddr ? ` · ${esc(details.media_xaddr)}` : ""}</div>
          ${profiles.length ? profiles.map((profile, index) => `<div class="detail-item">
            <span>${esc(profile.name || profile.token)}</span>
            <strong class="mono">${esc(profile.uri || profile.error || "无可用地址")}</strong>
            ${profile.uri ? `<div class="actions" style="margin-top:6px"><button class="btn small" data-onvif-use="${index}">使用此流</button></div>` : ""}
          </div>`).join("") : `<div class="note">设备未返回媒体配置。</div>`}
        </div>`;
        container.querySelectorAll("[data-onvif-use]").forEach((button) => {
          button.onclick = () => {
            const profile = profiles[Number(button.dataset.onvifUse)];
            if (!profile?.uri) return;
            const host = (() => {
              try { return new URL(card.dataset.xaddr).hostname; } catch (_) { return "onvif"; }
            })();
            const username = card.querySelector("[data-onvif-user]").value.trim() || null;
            const password = card.querySelector("[data-onvif-pass]").value || null;
            closeDialog();
            openProxyDrawer(null, () => ctx.reload(), { draft: {
              path: uniquePath(host, profile.token),
              mode: "on-demand",
              upstreams: [{ url: profile.uri, transport: "tcp", username, password }],
              outputs: { read: true, hls: true, flv: true, dash: false, webrtc: false, record: false, max_readers: 0 },
            } });
          };
        });
      };
      root.querySelector("[data-onvif-rescan]").onclick = scan;
      scan();
    },
  });
}

function openProxyDetail(item, ctx, taken = []) {
  const upstreams = item.upstreams || [];
  const recording = item.recording || null;
  let timer = null;
  openDrawer({
    title: item.path,
    description: "RTSP 拉流运行状态、输出与上游配置。",
    showSubmit: false,
    body: `<div class="stack">
      <div class="detail-grid">
        <div class="detail-item"><span>状态</span><strong data-proxy-detail="state">${esc(statusInfo(item.state).label)}</strong></div>
        <div class="detail-item"><span>模式</span><strong>${esc(item.mode || "—")}</strong></div>
        <div class="detail-item"><span>订阅连接</span><strong class="mono" data-proxy-detail="subscribers">${num(item.subscribers)}</strong></div>
        <div class="detail-item"><span>轨道</span><strong class="mono" data-proxy-detail="tracks">${num(item.tracks)}</strong></div>
        <div class="detail-item"><span>重试次数</span><strong class="mono" data-proxy-detail="attempts">${num(item.attempts)}</strong></div>
        <div class="detail-item"><span>接收流量</span><strong class="mono" data-proxy-detail="bytes">${bytes(item.bytes || 0)}</strong></div>
      </div>
      <section class="drawer-section"><h3>输出与录制</h3>
        <div class="detail-grid">
          <div class="detail-item"><span>直播协议</span><strong>${esc(protocolSummary(item.outputs))}</strong></div>
          <div class="detail-item"><span>录制</span><strong data-proxy-detail="recording">${esc(recordingLabel(item))}</strong></div>
          <div class="detail-item"><span>录制分段</span><strong class="mono" data-proxy-detail="recording-segments">${num(recording?.segments || 0)}</strong></div>
          <div class="detail-item"><span>录制大小</span><strong class="mono" data-proxy-detail="recording-bytes">${bytes(recording?.bytes || 0)}</strong></div>
          <div class="detail-item"><span>最大观看</span><strong class="mono">${item.outputs && item.outputs.max_readers ? num(item.outputs.max_readers) : "不限"}</strong></div>
          <div class="detail-item"><span>策略归属</span><strong>${item.managed ? "由拉流源管理" : "由路径页管理"}</strong></div>
        </div>
        ${recording?.directory ? `<div class="note mono" style="margin-top:8px;overflow-wrap:anywhere">${esc(recording.directory)}</div>` : ""}
      </section>
      <section class="drawer-section"><h3>定时</h3>
        ${item.schedule ? `<div class="detail-grid"><div class="detail-item"><span>窗口</span><strong>${esc(scheduleSummary(item.schedule))}</strong></div><div class="detail-item"><span>执行</span><strong>按服务器本地时间</strong></div></div>` : `<div class="note">未启用定时拉流，保持配置中的按需/常连模式。</div>`}
      </section>
      <section class="drawer-section"><h3>上游列表</h3>${upstreams.length ? upstreams.map((upstream, index) => `
        <div class="endpoint"><span class="endpoint-label">#${index + 1}</span><code>${esc(maskUrl(upstream.url || "—"))}</code><span class="cell-sub">${esc(upstream.transport || "auto")}</span></div>`).join("") : `<div class="note">未配置上游。</div>`}
        ${upstreams.length ? `<div class="actions" style="margin-top:8px"><button class="btn small ghost" data-proxy-copy-all>复制上游列表</button></div>` : ""}</section>
      <div data-proxy-error>${item.last_error ? `<div class="error-banner" role="alert">${esc(item.last_error)}</div>` : ""}</div>
      <div class="actions"><button class="btn small" data-pd-edit ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>编辑</button><button class="btn small ghost" data-pd-clone ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>复制拉流</button><button class="btn small ghost" data-pd-restart ${item.state === "scheduled" || ctx.readonly ? "disabled" : ""}>重启</button><button class="btn small ghost" data-pd-probe ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>探测上游</button><button class="btn small ghost" data-pd-live>查看直播</button><button class="btn small ghost" data-pd-vod>查看点播</button><button class="btn small danger strong" data-pd-delete ${ctx.readonly ? "disabled title=\"只读模式\"" : ""}>删除</button></div>
    </div>`,
    onClose() { if (timer) clearInterval(timer); },
    onMount(root) {
      const close = () => root.querySelector("[data-close-drawer]")?.click();
      const update = async () => {
        if (document.hidden) return;
        let current;
        try {
          const payload = await apiV1("/proxies");
          current = (payload.proxies || []).find((entry) => entry.path === item.path);
        } catch (_) { return; }
        if (!current) {
          const state = root.querySelector('[data-proxy-detail="state"]');
          if (state) state.textContent = "已移除";
          return;
        }
        const set = (name, value) => { const node = root.querySelector(`[data-proxy-detail="${name}"]`); if (node) node.textContent = value; };
        set("state", statusInfo(current.state).label);
        set("subscribers", num(current.subscribers));
        set("tracks", num(current.tracks));
        set("attempts", num(current.attempts));
        set("bytes", bytes(current.bytes || 0));
        set("recording", recordingLabel({ recording: current.recording, outputs: item.outputs }));
        set("recording-segments", num(current.recording?.segments || 0));
        set("recording-bytes", bytes(current.recording?.bytes || 0));
        root.querySelector("[data-proxy-error]").innerHTML = current.last_error ? `<div class="error-banner" role="alert">${esc(current.last_error)}</div>` : "";
      };
      timer = setInterval(update, 2000);
      root.querySelector("[data-proxy-copy-all]")?.addEventListener("click", async () => {
        try { await copyText(upstreams.map((upstream) => maskUrl(upstream.url || "")).filter(Boolean).join("\n")); toast("上游列表已复制（密码已脱敏）", "ok"); } catch (_) { toast("复制失败", "bad"); }
      });
      root.querySelector("[data-pd-edit]").onclick = () => { close(); openProxyDrawer(item, () => ctx.reload()); };
      root.querySelector("[data-pd-clone]").onclick = () => { close(); openProxyDrawer(item, () => ctx.reload(), { clone: true, taken }); };
      root.querySelector("[data-pd-restart]").onclick = async (event) => {
        const button = event.currentTarget;
        button.disabled = true; button.classList.add("loading");
        try {
          const result = await apiV1("/proxies/restart?path=" + encodeURIComponent(item.path), { method: "POST" });
          toast(result.pending ? "重启已排队，等待当前订阅结束" : "重启已提交", "ok");
          close(); ctx.reload();
        }
        catch (error) { toast(error.message, "bad"); button.disabled = false; button.classList.remove("loading"); }
      };
      root.querySelector("[data-pd-probe]").onclick = async (event) => {
        const button = event.currentTarget;
        button.disabled = true; button.classList.add("loading");
        try { await probeProxy(item.path); }
        finally { button.disabled = false; button.classList.remove("loading"); }
      };
      root.querySelector("[data-pd-live]").onclick = () => { close(); location.hash = `#/live?q=${encodeURIComponent(item.path)}`; };
      root.querySelector("[data-pd-vod]").onclick = () => { close(); location.hash = `#/vod?q=${encodeURIComponent(item.path.replace(/^\//, ""))}`; };
      root.querySelector("[data-pd-delete]").onclick = async () => {
        if (!await confirmDialog({ title: "删除拉流源", message: `删除 ${item.path}？同时停止拉流并移除受管输出策略。`, confirmLabel: "删除", danger: true, requireText: item.path })) return;
        try { await apiV1("/proxies?path=" + encodeURIComponent(item.path), { method: "DELETE", headers: item.revision ? { "If-Match": String(item.revision) } : {} }); toast("拉流源已删除", "ok"); close(); ctx.reload(); }
        catch (error) { toast(error.message, "bad"); }
      };
    },
  });
}
