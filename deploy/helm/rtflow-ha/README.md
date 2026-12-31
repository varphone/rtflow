# rtflow-ha Helm 部署（三节点高可用）

StatefulSet 三副本 + 无头服务发现 + peer_file 成员名单 + quorum 多数派提升。

    helm install rtflow-ha ./deploy/helm/rtflow-ha \
      --set adminPassword=<管理口令> --set heartbeatToken=<心跳 token>

- 0 号 Pod 为 primary，其余 standby；node_id 用 Pod 名，无需逐台配置。
- peers.txt 由副本数自动生成，扩缩容（建议奇数：3/5）后 `helm upgrade` 即可，
  各节点下一探针轮（约 2 秒）自动互探。
- 对外发布/播放请在各 Pod 的 http/rtsp 端口前再放一层 LB 或 Ingress；
  standby 的 RTSP 动态发布会 302 重定向到 active 节点。
- 手动切换：先对旧主 POST /admin/api/v1/ha/demote，再对新机
  POST /admin/api/v1/ha/promote（Basic admin 鉴权），GET /admin/api/v1/ha/status 查成员表。
- 状态（SQLite、录制索引）为各 Pod 独立 PVC，不共享；整机丢失后用
  `--backup-dir` 包恢复（见 [docs/ops/README.md](../../../docs/ops/README.md) 备灾章节）。
