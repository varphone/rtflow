import { apiV1 } from "../api.js";
import { esc } from "../format.js";
import { confirmDialog, copyText, toast } from "../ui.js";

const badge = (on) =>
  on ? '<span class="badge ok">active</span>' : '<span class="badge warn">standby</span>';

export async function render(params, ctx) {
  let status = null;
  let error = "";
  try {
    status = await apiV1("/ha/status");
  } catch (e) {
    error = e?.message || "状态加载失败";
  }
  const members = status?.members || [];
  const rows = members
    .map(
      (m) =>
        "<tr><td>" + esc(m.node_id || "—") + '<div class="cell-sub">term ' + esc(m.term ?? "—") + "</div></td>" +
        "<td>" + esc(m.host || "—") + ":" + esc(m.rtsp_port ?? "—") + "</td>" +
        "<td>" + badge(!!m.active) + "</td>" +
        "<td>" + esc(m.sessions_active ?? 0) + "</td>" +
        "<td>" + esc(m.version ?? "—") + "</td>" +
        "<td>" + esc((m.mounts || []).length) + "</td>" +
        "<td>" + (m.last_seen_secs_ago === undefined ? "—" : esc(m.last_seen_secs_ago) + " 秒前") + "</td>" +
        '<td class="mono">' + esc(m.base_url || "—") + (m.base_url ? ' <button class="btn small ghost" data-ha-copy-base="' + esc(m.base_url) + '" aria-label="复制基址">复制</button>' : "") + "</td></tr>"
    )
    .join("");
  const quorumText =
    status?.quorum === null || status?.quorum === undefined
      ? "自动（3+ 节点）"
      : status.quorum
        ? "强制开启"
        : "关闭";
  return {
    title: "高可用集群",
    subtitle: "主备状态、成员表与手动切换；切换顺序：先在旧主降级，再提升新机。",
    actions: '<span class="meta" data-ha-updated></span><button class="btn small" data-ha-refresh>刷新</button>',
    html: error
      ? '<div class="error-banner">HA 状态不可用：' + esc(error) + "（确认 [ha] 已启用且管理接口可达）</div>"
      : '<section class="panel">' +
        '<div class="detail-grid">' +
        '<div class="detail-item"><span>本机 node_id</span><strong>' + esc(status.node_id || "—") + "</strong></div>" +
        '<div class="detail-item"><span>本机角色</span><strong>' + esc(status.ha_role || "—") + "</strong></div>" +
        '<div class="detail-item"><span>发布门禁</span><strong>' + (status.publish_active ? "开启（active）" : "关闭（standby）") + "</strong></div>" +
        '<div class="detail-item"><span>quorum</span><strong>' + esc(quorumText) + "</strong></div>" +
        '<div class="detail-item"><span>部署模式</span><strong>' + esc(status.mode || "—") + "</strong></div>" +
        '<div class="detail-item"><span>心跳协议版本</span><strong>' + esc(status.heartbeat_version ?? "—") + "</strong></div>" +
        '<div class="detail-item"><span>已知成员</span><strong>' + members.length + " 个对端</strong></div>" +
        "</div>" +
        '<div class="actions" style="margin-top:12px">' +
        '<button class="btn small" data-ha-promote' + (status.publish_active || ctx.readonly ? " disabled" : "") + ">提升本机</button>" +
        '<button class="btn small danger" data-ha-demote' + (status.publish_active && !ctx.readonly && status.mode !== "sharded" ? "" : " disabled") + ">降级本机</button>" +
        "</div>" +
        '<p class="meta" style="margin-top:8px">提升本机前先降级旧主：若更高序对端仍 active，接口会以 409 拒绝越级提升。降级将关闭发布门禁并在 10 秒后排空本机发布者。成员经心跳 gossip 自动学习（种子配置见各节点 [ha]）。</p>' +
        "</section>" +
        '<section class="panel"><div class="table-wrap" tabindex="0" role="region" aria-label="集群成员表"><table class="data" aria-label="集群成员"><thead><tr><th>node_id</th><th>地址</th><th>状态</th><th>活跃会话</th><th>心跳版本</th><th>挂载数</th><th>最后心跳</th><th>基址</th></tr></thead><tbody>' +
        (rows || '<tr><td colspan="8">暂无对端信息（等待心跳学习）</td></tr>') +
        "</tbody></table></div></section>",
    mount(root, actx) {
      const refresh = root.querySelector("[data-ha-refresh]");
      if (refresh) refresh.onclick = () => actx.reload();
      const updatedNode = root.querySelector("[data-ha-updated]");
      if (updatedNode) updatedNode.textContent = "更新于 " + new Date().toLocaleTimeString("zh-CN", { hour12: false });
      root.addEventListener("click", async (event) => {
        const copyBase = event.target.closest("[data-ha-copy-base]");
        if (!copyBase) return;
        try { await copyText(copyBase.dataset.haCopyBase); toast("基址已复制", "ok"); } catch (_) { toast("复制失败", "bad"); }
      });
      const activeNames = members.filter((member) => member.active).map((member) => member.node_id || member.base_url).filter(Boolean);
      const promote = root.querySelector("[data-ha-promote]");
      if (promote)
        promote.onclick = async () => {
          const facts = `本机 ${status?.node_id || "—"}（term ${status?.term ?? "—"}）；当前 active 对端：${activeNames.length ? activeNames.join("、") : "无"}；quorum：${quorumText}。`;
          if (
            !(await confirmDialog({
              title: "提升本机",
              message: facts + " 将本机提升为 active 节点并开放发布注册。旧主仍 active 且排序更高时会返回 409，请先到旧主降级。",
              confirmLabel: "提升",
            }))
          )
            return;
          promote.disabled = true;
          promote.classList.add("loading");
          try {
            await apiV1("/ha/promote", { method: "POST" });
            toast("已提升本机", "ok");
            actx.reload();
          } catch (e) {
            toast("提升失败" + (e?.status ? "（" + e.status + "）" : "") + "：" + (e?.body?.detail || e?.body?.error || e?.message || "未知错误"), "bad");
            promote.disabled = false;
            promote.classList.remove("loading");
          }
        };
      const demote = root.querySelector("[data-ha-demote]");
      if (demote)
        demote.onclick = async () => {
          if (
            !(await confirmDialog({
              title: "降级本机",
              message: `将本机 ${status?.node_id || ""} 降级：关闭发布门禁并在 10 秒后排空本机发布者（发布端将重连到新主）。降级前请确认新主已提升。`,
              confirmLabel: "降级",
              danger: true,
            }))
          )
            return;
          demote.disabled = true;
          demote.classList.add("loading");
          try {
            await apiV1("/ha/demote", { method: "POST" });
            toast("已降级本机", "ok");
            actx.reload();
          } catch (e) {
            toast("降级失败" + (e?.status ? "（" + e.status + "）" : "") + "：" + (e?.body?.detail || e?.body?.error || e?.message || "未知错误"), "bad");
            demote.disabled = false;
            demote.classList.remove("loading");
          }
        };
      const timer = setInterval(() => {
        if (document.hidden) return;
        // Never destroy an open dialog/drawer or steal focus with
        // the periodic reload; the next tick after closing catches up.
        if ((document.getElementById("modal-root")?.childElementCount || 0) > 0) return;
        actx.reload();
      }, 15000);
      return () => clearInterval(timer);
    },
  };
}
