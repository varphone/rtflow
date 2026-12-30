import { useCallback, useEffect, useState } from "react";
import { apiV1 } from "../lib/api";
import { copyText } from "../lib/format";
import type { HaStatus } from "../lib/types";
import { useApp, useAutoRefresh } from "../store/AppContext";
import { useOverlays } from "../components/Overlays";
import { Button, DetailGrid, ErrorBanner, Panel } from "../components/Primitives";

export default function HaPage() {
  const { readonly, toast, bumpData } = useApp();
  const overlays = useOverlays();
  const [status, setStatus] = useState<HaStatus | null>(null);
  const [error, setError] = useState("");
  const [updated, setUpdated] = useState("");
  const reload = useCallback(async () => {
    try { setStatus(await apiV1<HaStatus>("/ha/status")); setError(""); setUpdated(`更新于 ${new Date().toLocaleTimeString("zh-CN", { hour12: false })}`); }
    catch (err) { setError(err instanceof Error ? err.message : String(err)); }
  }, []);
  useEffect(() => { void reload(); }, [reload]);
  useAutoRefresh(() => reload(), 15000);
  const switchover = async (action: "promote" | "demote") => {
    const name = action === "promote" ? "提升本机" : "降级本机";
    if (!await overlays.confirm({
      title: name,
      message: action === "promote"
        ? `本机 ${status?.node_id || "—"}（term ${status?.term ?? "—"}）将提升为 active 节点并开放发布注册。旧主仍 active 且排序更高时会返回 409，请先到旧主降级。`
        : `将本机 ${status?.node_id || ""} 降级：关闭发布门禁并在 10 秒后排空本机发布者（发布端将重连到新主）。降级前请确认新主已提升。`,
      confirmLabel: name, danger: action === "demote", requireText: status?.node_id || "",
    })) return;
    try { await apiV1(`/ha/${action}`, { method: "POST" }); toast(action === "promote" ? "已提升本机" : "已降级本机", "ok"); bumpData(); void reload(); }
    catch (err) { toast(`操作失败：${err instanceof Error ? err.message : String(err)}`, "bad"); }
  };
  const quorumText = status?.quorum == null ? "自动（3+ 节点）" : status.quorum ? "强制开启" : "关闭";
  const activeNames = (status?.members || []).filter((m) => m.active).map((m) => m.node_id || m.base_url);
  return <div className="stack">
    <div className="page-head"><div><h1>高可用集群</h1><p>主备状态、成员表与手动切换；切换顺序：先在旧主降级，再提升新机。{updated && <> · <span>{updated}</span></>}</p></div>
      <div className="actions"><Button onClick={() => void reload()}>刷新</Button></div></div>
    {error && <ErrorBanner>HA 状态不可用：{error}（确认 [ha] 已启用且管理接口可达）</ErrorBanner>}
    {status && status.ha_enabled === false && <Panel title="高可用未启用"><div className="panel-body"><p className="note">当前配置未开启 [ha]，单实例运行；如需主备切换，请在 rtflow.toml 中配置 [ha] 并重启服务。</p></div></Panel>}
    {status && status.ha_enabled !== false && <><Panel><div className="panel-body">
      <DetailGrid items={[{ label: "本机 node_id", value: status.node_id || "—", mono: true }, { label: "本机角色", value: status.ha_role || "—" },
        { label: "发布门禁", value: status.publish_active ? "开启（active）" : "关闭（standby）" }, { label: "部署模式", value: status.mode || "—" },
        { label: "quorum", value: quorumText }, { label: "心跳协议版本", value: status.heartbeat_version ?? "—" },
        { label: "集群任期 term", value: status.term ?? 0, mono: true }, { label: "已知成员", value: `${status.members.length} 个对端` }]} />
      <div className="actions" style={{ marginTop: 12 }}><Button variant="primary" disabled={status.publish_active || readonly} onClick={() => void switchover("promote")}>提升本机</Button>
        <Button variant="danger" strong disabled={!status.publish_active || readonly || status.mode === "sharded"} onClick={() => void switchover("demote")}>降级本机</Button></div>
      <p className="meta" style={{ marginTop: 8 }}>当前 active 对端：{activeNames.length ? activeNames.join("、") : "无"}。提升本机前先降级旧主：若更高序对端仍 active，接口会以 409 拒绝越级提升。降级将关闭发布门禁并在 10 秒后排空本机发布者。成员经心跳 gossip 自动学习（种子配置见各节点 [ha]）。</p>
    </div></Panel>
    <Panel><div className="table-wrap" tabIndex={0} role="region" aria-label="集群成员表"><table className="data"><caption className="sr-only">集群成员</caption><thead><tr>
      <th>node_id</th><th>地址</th><th>状态</th><th>活跃会话</th><th>心跳版本</th><th>挂载数</th><th>最后心跳</th><th>基址</th></tr></thead><tbody>
      {status.members.length ? status.members.map((m) => <tr key={m.node_id}><td>{m.node_id || "—"}<div className="cell-sub">term {m.term ?? "—"}</div></td>
        <td>{m.host || "—"}:{m.rtsp_port ?? "—"}</td><td><span className={`badge ${m.active ? "ok" : "warn"}`}>{m.active ? "active" : "standby"}</span></td>
        <td>{m.sessions_active ?? 0}</td><td>{m.version ?? "—"}</td><td>{(m.mounts || []).length}</td>
        <td>{m.last_seen_secs_ago === undefined ? "—" : `${m.last_seen_secs_ago} 秒前`}</td>
        <td className="mono">{m.base_url || "—"}{m.base_url && <Button variant="ghost" onClick={() => void copyText(m.base_url)}>复制</Button>}</td></tr>)
        : <tr><td colSpan={8} className="empty-cell">暂无对端信息（等待心跳学习）</td></tr>}
    </tbody></table></div></Panel></>}</div>;
}
