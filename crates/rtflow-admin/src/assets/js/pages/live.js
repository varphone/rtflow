import { api } from "../api.js";
import { audioLabel, bytes, empty, esc, exportCsv, fps, iconSvg, num, resolution, statusBadge } from "../format.js";
import { confirmDialog, copyText, openDrawer, syncSortAria, toast } from "../ui.js";
import { playUrl } from "../player.js";

let query = "";
let status = "all";
let sort = { field: "name", dir: 1 };
const PAGE_SIZE = 50;

export async function render(params, ctx) {
  query = params?.get("q") || "";
  const linkedStatus = params?.get("status");
  status = ["all", "live", "idle"].includes(linkedStatus) ? linkedStatus : "all";
  let page = Math.max(1, Number(params?.get("page") || 1) || 1);
  const linkedSort = params?.get("sort");
  if (["name", "status", "subscribers", "frames"].includes(linkedSort)) {
    sort = { field: linkedSort, dir: params?.get("dir") === "-1" ? -1 : 1 };
  } else {
    sort = { field: "name", dir: 1 };
  }
  const payload = await api("/streams");
  const streams = payload.items || payload;
  return {
    title: "直播流",
    subtitle: "实时发布状态、播放与流控制。",
    actions: `<button class="btn small" data-live-export>导出</button><button class="btn small ghost active" data-live-auto>自动刷新：开</button><button class="btn small" data-live-refresh>刷新</button>`,
    html: `<div class="toolbar">
      <div class="search">${iconSvg("search")}<input class="input" type="search" data-live-search aria-label="搜索直播流" value="${esc(query)}" placeholder="搜索名称、路径或编码"></div>
      <div class="seg"><button data-live-status="all" aria-pressed="true">全部</button><button data-live-status="live" aria-pressed="false">直播中</button><button data-live-status="idle" aria-pressed="false">待机</button></div>
      <span class="meta" data-live-count></span><span class="meta" data-live-updated></span>
      <button class="btn small ghost" data-live-reset ${query.trim() || status !== "all" ? "" : "hidden"}>重置</button>
      ${ctx.readonly ? "" : `<button class="btn small danger" data-bulk-kick disabled>断开所选</button>`}</div>
      <section class="panel" data-live-panel></section>
      <div class="pager"><span class="meta" data-live-range></span><div class="pager-buttons"><button class="btn small ghost" data-live-prev>上一页</button><span class="meta" data-live-page></span><button class="btn small ghost" data-live-next>下一页</button></div></div>`,
    mount(root, ctx) {
      const panel = root.querySelector("[data-live-panel]");
      const count = root.querySelector("[data-live-count]");
      const bulk = root.querySelector("[data-bulk-kick]");
      const search = root.querySelector("[data-live-search]");
      const reset = root.querySelector("[data-live-reset]");
      const selected = new Set();
      let liveStreams = streams;
      let visible = [];
      let automatic = localStorage.getItem("rtflow-auto-live") !== "off";
      let timer = null;
      const syncBulk = () => {
        bulk.disabled = selected.size === 0;
        bulk.textContent = selected.size ? `断开所选 (${selected.size})` : "断开所选";
      };
      const syncStatus = () => root.querySelectorAll("[data-live-status]").forEach((button) => { button.classList.toggle("active", button.dataset.liveStatus === status); button.setAttribute("aria-pressed", String(button.dataset.liveStatus === status)); });
      const view = () => {
        const q = query.trim().toLowerCase();
        const items = liveStreams.filter((stream) => {
          const match = !q || stream.path.toLowerCase().includes(q) || stream.name.toLowerCase().includes(q) || (stream.video?.codec || "").toLowerCase().includes(q);
          const state = status === "all" || (status === "live" ? stream.publisher : !stream.publisher);
          return match && state;
        });
        const value = (stream) => {
          if (sort.field === "status") return stream.publisher ? 0 : 1;
          if (sort.field === "subscribers") return Number(stream.subscribers || 0);
          if (sort.field === "frames") return Number(stream.accepted_frames || 0);
          return stream.name.toLowerCase();
        };
        return items.sort((left, right) => {
          const a = value(left), b = value(right);
          return (a < b ? -1 : a > b ? 1 : 0) * sort.dir;
        });
      };
      const markUpdated = (degraded = false) => { const node = root.querySelector("[data-live-updated]"); if (node) node.textContent = `更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}${degraded ? " · 刷新失败" : ""}`; };
      const range = root.querySelector("[data-live-range]");
      const pageLabel = root.querySelector("[data-live-page]");
      const prevBtn = root.querySelector("[data-live-prev]");
      const nextBtn = root.querySelector("[data-live-next]");
      const paint = () => {
        visible = view();
        const pages = Math.max(1, Math.ceil(visible.length / PAGE_SIZE));
        page = Math.min(Math.max(1, page), pages);
        const start = (page - 1) * PAGE_SIZE;
        const slice = visible.slice(start, start + PAGE_SIZE);
        markUpdated();
        count.textContent = `${visible.length} 条 · ${visible.filter((stream) => stream.publisher).length} 直播中`;
        reset.hidden = !(query.trim() || status !== "all");
        if (range) range.textContent = visible.length ? `${start + 1}–${start + slice.length} / ${visible.length}` : "0 条";
        if (pageLabel) pageLabel.textContent = `${page} / ${pages}`;
        if (prevBtn) prevBtn.disabled = page <= 1;
        if (nextBtn) nextBtn.disabled = page >= pages;
        panel.innerHTML = visible.length ? table(slice, selected, ctx.readonly) : empty("没有匹配的流", "调整筛选条件或等待推流", "live");
        syncSortAria(panel, sort);
        const all = panel.querySelector("[data-select-all]");
        if (all) {
          const picked = slice.filter((stream) => selected.has(stream.path)).length;
          all.checked = slice.length > 0 && picked === slice.length;
          all.indeterminate = picked > 0 && picked < slice.length;
        }
        syncStatus();
      };
      const syncUrl = () => {
        const params = new URLSearchParams();
        if (query.trim()) params.set("q", query.trim());
        if (status !== "all") params.set("status", status);
        if (sort.field !== "name" || sort.dir !== 1) params.set("sort", sort.field);
        if (sort.dir === -1) params.set("dir", "-1");
        if (page > 1) params.set("page", String(page));
        const qs = params.toString();
        history.replaceState(null, "", `#/live${qs ? `?${qs}` : ""}`);
      };
      search.oninput = () => { query = search.value; page = 1; paint(); syncUrl(); };
      root.querySelectorAll("[data-live-status]").forEach((button) => button.onclick = () => { status = button.dataset.liveStatus; page = 1; paint(); syncUrl(); });
      prevBtn?.addEventListener("click", () => { page -= 1; paint(); syncUrl(); });
      nextBtn?.addEventListener("click", () => { page += 1; paint(); syncUrl(); });
      reset.onclick = () => {
        query = ""; status = "all"; sort = { field: "name", dir: 1 }; page = 1; search.value = "";
        syncStatus(); paint(); syncUrl();
      };
      root.addEventListener("change", (event) => {
        const rowSelect = event.target.closest("[data-select]");
        if (rowSelect) {
          const path = rowSelect.dataset.select;
          if (rowSelect.checked) selected.add(path); else selected.delete(path);
          rowSelect.closest("tr").classList.toggle("selected", rowSelect.checked);
          const all = panel.querySelector("[data-select-all]");
          if (all) {
            const picked = visible.filter((stream) => selected.has(stream.path)).length;
            all.checked = picked === visible.length && visible.length > 0;
            all.indeterminate = picked > 0 && picked < visible.length;
          }
          syncBulk();
          return;
        }
        const all = event.target.closest("[data-select-all]");
        if (all) {
          for (const stream of visible.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE)) {
            if (all.checked) selected.add(stream.path); else selected.delete(stream.path);
          }
          paint();
          syncBulk();
        }
      });
      bulk.onclick = async () => {
        if (!selected.size) return;
        if (!await confirmDialog({ title: "批量断开", message: `断开所选 ${selected.size} 条流并关闭全部订阅？`, confirmLabel: "全部断开", danger: true })) return;
        bulk.disabled = true; bulk.classList.add("loading");
        let failed = 0;
        for (const path of [...selected]) {
          try { await api("/streams?path=" + encodeURIComponent(path), { method: "DELETE" }); }
          catch (_) { failed += 1; }
        }
        const total = selected.size;
        selected.clear();
        toast(failed ? `已断开 ${total - failed} 条，${failed} 条失败` : `已断开 ${total} 条流`, failed ? "bad" : "ok");
        ctx.reload();
      };
      let refreshing = false;
      const refresh = async () => {
        if (refreshing) return;
        refreshing = true;
        try {
          let next;
          try { next = (await api("/streams")).items || []; } catch (_) { markUpdated(true); return; }
          liveStreams = next;
          const alivePaths = new Set(next.map((stream) => stream.path));
          for (const path of [...selected]) {
            if (!alivePaths.has(path)) selected.delete(path);
          }
          syncBulk();
          const filtered = view();
          const pageSlice = filtered.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE);
          const existing = [...panel.querySelectorAll("tr[data-stream]")].map((row) => row.dataset.stream);
          if (existing.length !== pageSlice.length || existing.some((path, index) => path !== pageSlice[index].path)) {
            visible = filtered;
            if (!panel.contains(document.activeElement)) paint();
            else count.textContent = `${visible.length} 条 · ${visible.filter((stream) => stream.publisher).length} 直播中`;
            return;
          }
        for (const stream of filtered) {
          const row = panel.querySelector(`tr[data-stream="${CSS.escape(stream.path)}"]`);
          if (!row) continue;
          row.querySelector('[data-cell="status"]').innerHTML = statusBadge(stream);
          row.querySelector('[data-cell="video"]').innerHTML = `<span class="badge codec">${esc(stream.video?.codec || "—")}</span><div class="cell-sub">${esc(resolution(stream.video))} ${esc(fps(stream.video))}</div>`;
          row.querySelector('[data-cell="audio"]').textContent = audioLabel(stream.audio);
          row.querySelector('[data-cell="subscribers"]').textContent = num(stream.subscribers);
          row.querySelector('[data-cell="metrics"]').innerHTML = `<span style="color:var(--ok)">${num(stream.accepted_frames)}</span> / <span style="color:var(--bad)">${num(stream.dropped_frames)}</span>`;
        }
          visible = filtered;
          count.textContent = `${visible.length} 条 · ${visible.filter((stream) => stream.publisher).length} 直播中`;
          markUpdated();
        } finally {
          refreshing = false;
          const refreshBtn = root.querySelector("[data-live-refresh]");
          if (refreshBtn) { refreshBtn.disabled = false; refreshBtn.classList.remove("loading"); }
        }
      };
      const setAuto = (enabled) => {
        automatic = enabled;
        localStorage.setItem("rtflow-auto-live", enabled ? "on" : "off");
        const button = root.querySelector("[data-live-auto]");
        button.textContent = enabled ? "自动刷新：开" : "自动刷新：关";
        button.classList.toggle("active", enabled);
        button.setAttribute("aria-pressed", String(enabled));
        if (timer) { clearInterval(timer); timer = null; }
        if (enabled) timer = setInterval(() => { if (!document.hidden) refresh(); }, 5000);
      };
      root.querySelector("[data-live-export]").onclick = () => {
        exportCsv(`streams-${new Date().toISOString().slice(0, 10)}.csv`,
          ["path", "name", "publisher", "subscribers", "video_codec", "audio_codec", "accepted_frames", "dropped_frames", "hls", "dash", "dash_ll", "webrtc", "rtsp", "rtmp"],
          visible.map((item) => [item.path, item.name, item.publisher, item.subscribers, item.video?.codec || "", item.audio?.codec || "", item.accepted_frames, item.dropped_frames, item.hls_url, item.dash_url, item.dash_ll_url, item.webrtc_url, item.rtsp_url, item.rtmp_url]));
        ctx.toast(`已导出 ${visible.length} 条流`, "ok");
      };
      root.querySelector("[data-live-auto]").onclick = () => setAuto(!automatic);
      root.querySelector("[data-live-refresh]").onclick = (event) => {
        const button = event.currentTarget;
        button.disabled = true;
        button.classList.add("loading");
        refresh();
      };
      root.addEventListener("click", async (event) => {
        const sorter = event.target.closest("[data-sort]");
        if (sorter) {
          const field = sorter.dataset.sort;
          sort = { field, dir: sort.field === field ? -sort.dir : 1 };
          page = 1;
          paint();
          syncUrl();
          return;
        }
        const target = event.target.closest("[data-action]");
        if (!target) return;
        const action = target.dataset.action;
        const stream = visible.find((item) => item.path === target.dataset.path);
        if (!stream) return;
        if (action === "detail") openDetail(stream, ctx);
        else if (action === "play" || action === "play-ll" || action === "play-dash" || action === "play-webrtc") {
          if (action === "play-dash") {
            playUrl(stream.dash_url, `${stream.name} · DASH`, { dash: true });
          } else if (action === "play-webrtc") {
            playUrl(stream.webrtc_url, `${stream.name} · WebRTC`, { webrtc: true, iceServers: stream.ice_servers || [] });
          } else {
            playUrl(action === "play" ? stream.hls_url : stream.ll_hls_url, `${stream.name} · ${action === "play" ? "HLS" : "LL-HLS"}`);
          }
        } else if (action === "copy") {
          try { await copyText(target.dataset.url); toast("地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
        } else if (action === "kick") {
          if (!await confirmDialog({ title: "断开流", message: `断开 ${target.dataset.path} 并关闭全部订阅？`, confirmLabel: "断开", danger: true })) return;
          target.disabled = true; target.classList.add("loading");
          try { await api("/streams?path=" + encodeURIComponent(target.dataset.path), { method: "DELETE" }); selected.delete(target.dataset.path); toast("流已断开", "ok"); ctx.reload(); }
          catch (error) { toast(error.message, "bad"); target.disabled = false; target.classList.remove("loading"); }
        }
      });
      paint();
      setAuto(automatic);
      return () => { if (timer) clearInterval(timer); };
    },
  };
}

function table(items, selected, readonly = false) {
  const arrow = (field) => sort.field === field ? (sort.dir > 0 ? " ↑" : " ↓") : " ↕";
  return `<div class="table-wrap" tabindex="0" role="region" aria-label="数据表，可横向滚动"><table class="data live-table"><caption class="sr-only">共 ${items.length} 条直播流</caption><thead><tr><th class="select-col"><input type="checkbox" data-select-all aria-label="选择全部"></th>
    <th><button class="sort-btn" data-sort="name">流${arrow("name")}</button></th>
    <th><button class="sort-btn" data-sort="status">状态${arrow("status")}</button></th><th>视频</th><th>音频</th>
    <th><button class="sort-btn" data-sort="subscribers">订阅${arrow("subscribers")}</button></th>
    <th><button class="sort-btn" data-sort="frames">接收 / 丢弃${arrow("frames")}</button></th><th></th></tr></thead><tbody>
    ${items.map((stream) => `<tr data-stream="${esc(stream.path)}" class="${selected.has(stream.path) ? "selected" : ""}">
      <td class="select-col"><input type="checkbox" data-select="${esc(stream.path)}" ${selected.has(stream.path) ? "checked" : ""} aria-label="选择 ${esc(stream.name)}"></td>
      <td><button class="link-cell" data-action="detail" data-path="${esc(stream.path)}">${esc(stream.name)}</button><div class="cell-sub mono">${esc(stream.path)}</div></td>
      <td data-cell="status">${statusBadge(stream)}</td>
      <td data-cell="video"><span class="badge codec">${esc(stream.video?.codec || "—")}</span><div class="cell-sub">${esc(resolution(stream.video))} ${esc(fps(stream.video))}</div></td>
      <td class="faint" data-cell="audio">${esc(audioLabel(stream.audio))}</td>
      <td class="mono" data-cell="subscribers">${num(stream.subscribers)}</td>
      <td class="mono" data-cell="metrics"><span style="color:var(--ok)">${num(stream.accepted_frames)}</span> / <span style="color:var(--bad)">${num(stream.dropped_frames)}</span></td>
      <td><div class="row-actions"><button class="btn small ghost" data-action="detail" data-path="${esc(stream.path)}" aria-label="查看 ${esc(stream.name)} 详情">详情</button>
        <button class="btn small" data-action="play" data-path="${esc(stream.path)}" aria-label="播放 ${esc(stream.name)}（HLS）" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>HLS</button>
        <button class="btn small ghost" data-action="play-ll" data-path="${esc(stream.path)}" aria-label="播放 ${esc(stream.name)}（LL-HLS）" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>LL</button>
        <button class="btn small ghost" data-action="play-dash" data-path="${esc(stream.path)}" aria-label="播放 ${esc(stream.name)}（DASH）" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>DASH</button>
        <button class="btn small ghost" data-action="play-webrtc" data-path="${esc(stream.path)}" aria-label="播放 ${esc(stream.name)}（WebRTC）" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>WebRTC</button>
        ${readonly ? "" : `<button class="btn small danger" data-action="kick" data-path="${esc(stream.path)}" aria-label="断开 ${esc(stream.name)}" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>断开</button>`}</div></td>
    </tr>`).join("")}</tbody></table></div>`;
}

function detail(stream) {
  const endpoint = (label, url) => `<div class="endpoint"><span class="endpoint-label">${esc(label)}</span><code>${esc(url)}</code><button class="btn small ghost" data-copy="${esc(url)}">复制</button></div>`;
  return `<div class="stack">
    <div class="detail-grid">
      <div class="detail-item"><span>状态</span><strong data-detail="status">${stream.publisher ? "发布中" : "待机"}</strong></div>
      <div class="detail-item"><span>路径</span><strong class="mono">${esc(stream.path)}</strong></div>
      <div class="detail-item"><span>协议</span><strong>${esc((stream.protocols || []).join(" · ") || "—")}</strong></div>
      <div class="detail-item"><span>订阅连接</span><strong class="mono" data-detail="subscribers">${num(stream.subscribers)}</strong></div>
    </div>
    <section class="drawer-section"><h3>媒体轨道</h3><div class="detail-grid">
      <div class="detail-item"><span>视频</span><strong>${esc(stream.video?.codec || "—")} · ${esc(resolution(stream.video))}</strong><small>${esc(fps(stream.video))}</small></div>
      <div class="detail-item"><span>音频</span><strong>${esc(audioLabel(stream.audio))}</strong><small>${stream.audio?.sample_rate ? `${num(stream.audio.sample_rate)} Hz` : "—"}</small></div>
      <div class="detail-item"><span>接收帧</span><strong class="mono" data-detail="accepted">${num(stream.accepted_frames)}</strong></div>
      <div class="detail-item"><span>丢弃帧</span><strong class="mono" data-detail="dropped" style="color:${stream.dropped_frames ? "var(--bad)" : "inherit"}">${num(stream.dropped_frames)}</strong></div>
      <div class="detail-item"><span>RTP 包</span><strong class="mono" data-detail="packets">${num(stream.rtp_packets)}</strong></div>
      <div class="detail-item"><span>RTP 流量</span><strong class="mono" data-detail="octets">${bytes(stream.rtp_octets)}</strong></div>
    </div></section>
    <section class="drawer-section"><h3>播放地址</h3>${endpoint("HLS", stream.hls_url)}${endpoint("LL-HLS", stream.ll_hls_url)}${endpoint("DASH", stream.dash_url)}${endpoint("LL-DASH", stream.dash_ll_url)}${endpoint("WebRTC", stream.webrtc_url)}${endpoint("RTSP", stream.rtsp_url)}${endpoint("RTMP", stream.rtmp_url)}</section>
    <div class="actions"><button class="btn small" data-detail-play="hls" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>预览 HLS</button><button class="btn small" data-detail-play="ll" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>预览 LL-HLS</button><button class="btn small" data-detail-play="dash" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>预览 DASH</button><button class="btn small" data-detail-play="dash-ll" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>预览 LL-DASH</button><button class="btn small" data-detail-play="webrtc" ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>预览 WebRTC</button><button class="btn small ghost" data-detail-copy-all>复制全部地址</button><button class="btn small danger" data-detail-kick ${stream.publisher ? "" : "disabled title=\"暂无发布者\""}>断开此流</button></div>
  </div>`;
}

function openDetail(stream, ctx) {
  let timer = null;
  openDrawer({
    title: stream.name,
    description: stream.path,
    body: detail(stream),
    showSubmit: false,
    onClose() { if (timer) clearInterval(timer); },
    onMount(root) {
      const update = async () => {
        if (document.hidden) return;
        let current;
        try {
          const payload = await api("/streams");
          current = (payload.items || payload).find((item) => item.path === stream.path);
        } catch (_) { return; }
        const setPlayable = (enabled) => {
          root.querySelectorAll("[data-detail-play], [data-detail-kick]").forEach((button) => { button.disabled = !enabled; });
        };
        if (!current) {
          const status = root.querySelector('[data-detail="status"]');
          if (status) status.textContent = "已离线";
          setPlayable(false);
          return;
        }
        const set = (name, value) => { const node = root.querySelector(`[data-detail="${name}"]`); if (node) node.textContent = value; };
        set("status", current.publisher ? "发布中" : "待机");
        setPlayable(Boolean(current.publisher));
        set("subscribers", num(current.subscribers));
        set("accepted", num(current.accepted_frames));
        set("dropped", num(current.dropped_frames));
        const droppedNode = root.querySelector('[data-detail="dropped"]');
        if (droppedNode) droppedNode.style.color = current.dropped_frames ? "var(--bad)" : "inherit";
        set("packets", num(current.rtp_packets));
        set("octets", bytes(current.rtp_octets));
      };
      timer = setInterval(update, 3000);
      root.querySelectorAll("[data-copy]").forEach((button) => button.onclick = async () => {
        try { await copyText(button.dataset.copy); toast("地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      });
      root.querySelector("[data-detail-play=hls]").onclick = () => playUrl(stream.hls_url, `${stream.name} · HLS`);
      root.querySelector("[data-detail-play=ll]").onclick = () => playUrl(stream.ll_hls_url, `${stream.name} · LL-HLS`);
      root.querySelector("[data-detail-play=dash]").onclick = () => playUrl(stream.dash_url, `${stream.name} · DASH`, { dash: true });
      root.querySelector("[data-detail-play=dash-ll]").onclick = () => playUrl(stream.dash_ll_url, `${stream.name} · LL-DASH`, { dash: true, ll: true });
      root.querySelector("[data-detail-play=webrtc]").onclick = () => playUrl(stream.webrtc_url, `${stream.name} · WebRTC`, { webrtc: true, iceServers: stream.ice_servers || [] });
      root.querySelector("[data-detail-copy-all]").onclick = async () => {
        const urls = [stream.hls_url, stream.ll_hls_url, stream.dash_url, stream.dash_ll_url, stream.webrtc_url, stream.rtsp_url, stream.rtmp_url].filter(Boolean);
        try { await copyText(urls.join("\n")); toast("播放地址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      };
      root.querySelector("[data-detail-kick]").onclick = async () => {
        if (!await confirmDialog({ title: "断开流", message: `断开 ${stream.path} 并关闭全部订阅？`, confirmLabel: "断开", danger: true })) return;
        try {
          await api("/streams?path=" + encodeURIComponent(stream.path), { method: "DELETE" });
          toast("流已断开", "ok");
          root.querySelector("[data-close-drawer]")?.click();
          ctx.reload();
        } catch (error) { toast(error.message, "bad"); }
      };
    },
  });
}
