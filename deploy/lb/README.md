# 统一入口（VIP/LB）部署

摄像头固定推流地址指向 VIP 即可：故障切换时地址不变，连接在新
active 节点上重建。rtflow 不内置入口网关，选下列一种落地。

## 方案 A：keepalived VIP 直绑 rtflow 节点（双机/同网段最简）

文件：keepalived-rtflow-master.conf（primary 节点）、
keepalived-rtflow-backup.conf（其余节点）、check-publish-active.sh。

- 同一 L2 网段内 VRRP 漂移一个 VIP（如 10.0.0.100）；摄像头与播放器
  固定连 VIP。
- track_script 调 check-publish-active.sh，通过 /readyz 响应体的
  publish_active=true 给持有节点 +50 权重：rtflow 提升谁，VIP 就跟谁走；
  旧主恢复并重新提升后 VIP 自动回切。
- 优点：零额外转发层，延迟最低，SRT(UDP) 也适用（L3 漂移）。
- 注意：eth0、VIP 段、router_id 按现场改；仅同网段（VRRP 不跨路由）。

## 方案 B：HAProxy 前置 + keepalived VIP 保护 HAProxy 对（标准生产）

文件：haproxy.cfg、keepalived-lb-master.conf、keepalived-lb-backup.conf。

- 两台 LB 主机各跑 HAProxy，keepalived 在其间漂移 VIP；摄像头连 VIP。
- RTSP/RTMP 前端只转发到 publish_active=true 的节点（健康检查读
  /readyz 响应体，不是只看 HTTP 200）；HTTP 前端所有节点可落
  （播放靠集群中继在任意节点可播）。
- SRT(UDP) 无法经 HAProxy：实测 HAProxy 2.8 不支持通用 UDP 转发
  （无 `mode udp` / `bind ... udp`），落到 standby 的 SRT 发布会被拒、
  靠摄像头重连；SRT 占比高时优先选方案 A（keepalived VIP）或云 UDP LB。
- 调参：HAProxy 检查 fall 2 x inter 2s 约 4s 摘除，与 rtflow
  failover_timeout（默认 10s）叠加决定总恢复时间；过渡期连接
  可能短暂收到 503/拒绝，摄像头退避重试即可。

## 方案 C：云 LB / K8s Service

- 云 NLB/CLB、K8s LoadBalancer Service 都是同一模型：四层透传 +
  健康检查。注意云健康检查通常只能做 TCP/HTTP 200 判断，
  publish_active 门禁做不了时，靠 rtflow 的 RTSP 302 重定向与
  摄像头重连兜底；SRT 需要 UDP 型 LB。
- K8s 集群内可用 deploy/helm/rtflow-ha 的 StatefulSet 自带模板，
  对外再加一层 LoadBalancer Service/Ingress。

## DNS 轮询为什么不行

多 A 记录 + 短 TTL 对 HTTP 客户端勉强可用，但 RTSP/RTMP 长连接
不重查 DNS、很多摄像头缓存解析结果，切换不可靠，不推荐。

注：RTSP 摄像头经 VIP/LB 时须用 TCP interleaved 传输（媒体走
RTSP 的 TCP 连接内）。UDP RTP 模式下媒体走会话协商出的独立
UDP 端口，四层转发/L3 漂移（VIP 落到另一节点后）都无法把这段
媒体送回原会话所在节点，会表现为控制通、媒体黑；如摄像头只
支持 UDP 模式，需让它与节点直连（独立地址），不要经 VIP/LB。
RTMP(TCP)、SRT(UDP 单端口整会话）不受此限制。

## 两种方案的共同前提

- 摄像头（及播放器 SDK）开启断线自动重连到同一固定地址；
- LB 自身必须双实例（keepalived 对或云双可用区），否则 LB 是新的单点；
- 节点间网络要满足心跳时延要求，failover_timeout 按时延抖动放大。
