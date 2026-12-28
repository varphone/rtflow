# rtflow 运维：Prometheus 与告警

服务端在开启 http.metrics 后于 HTTP 监听端口暴露 /metrics（Prometheus 文本格式，版本 0.0.4）。
禁止公网直曝该端点：用内网抓取、反向代理鉴权或前置防火墙限制来源。

## 抓取配置示例（prometheus.yml）

    scrape_configs:
      - job_name: rtflow
        scrape_interval: 15s
        static_configs:
          - targets: ["127.0.0.1:13080"]
        metrics_path: /metrics

## 告警规则

prometheus-alerts.yml 含 9 条规则（无发布者、进程失联、鉴权失败突增、hook 失败、丢帧、SRT 握手失败、RTCP 丢包、TLS 证书过期、代理故障转移），在 Prometheus 的 rule_files 中引入即可。

## Grafana 仪表盘

grafana-dashboard.json 可直接导入（数据源需选择 Prometheus 类型），含路径在线数、会话数、帧丢弃率、SRT RTT、RTCP 丢包 p95、鉴权失败率、证书剩余天数与运行时长六个面板。

## 证书续期

HTTP/RTSP/RTMPS 的 TLS 证书文件支持热重载：certbot 或 acme.sh 原地续期后，服务在下一次连接检查（至多 5 秒节流）后自动加载新证书，失败时保留旧配置并告警日志。rtflow_tls_cert_expiry_days 指标 < 14 时应触发告警规则 RtflowTlsCertExpiring。

## 内置 TURN 的运维注意

[webrtc] 配置 turn_listen 后，服务在该 UDP 端口提供 TURN 中继，turn: URL 会自动注入给客户端（ice_username/ice_credential 需与 turn_username/turn_password 一致）。turn_listen 为通配地址时必须用 turn_public_addr 声明对外地址，否则 relay 地址不可达。

## 双实例 HA（主备）

两个实例用相同的 [ha] 配置互为 peer：主实例 role = "primary"，备实例 role = "standby"，peer_url 指向对方的 HTTP 基址。备实例监听照常绑定，但 Publisher 注册被门禁拒绝（Conflict），其余静态/代理/VOD 挂载不受影响。看门狗每 heartbeat_interval 向对方 GET /ha/heartbeat；连续不可达累计超过 failover_timeout 后备实例自动提升为主实例放开注册；恢复的主实例若发现对端也 active 会自动降级，避免双主。已连接的会话不迁移，发布端靠各自重连恢复；浏览器播放会话断开后重新 WHEP 即可。

    [ha]
    enabled = true
    role = "standby"
    peer_url = "http://10.0.0.1:13080"
    heartbeat_interval = "2s"
    failover_timeout = "10s"

rtflow_ha_active 指标反映当前是否接受发布注册，应急时可用它确认故障转移是否发生。

## 集群：成员表与回程同步（backhaul）

在主备之上，心跳 v3 额外广告 node_id、rtsp_port 与负载计数（sessions_active、mounts_active），watchdog 把每次探针结果喂入 ClusterTable 成员表（observe/alive/prune）。当前仍是成对部署：每实例只探一个 peer_url，多节点 mesh/gossip 成员发现未做，成员表实际只含该 peer；自身状态由心跳端点直接读本机注册表，不查成员表。

ClusterTable 提供 select_for_mount（在心跳 TTL 内广告了该挂载的存活节点中取 sessions_active 最低者）与 select_active（存活且 active 的节点中取负载最低者）两个选节点 API。现状如实说明：这两个 API 目前只在服务端内部与单元测试中使用，没有对外选路端点；RTSP 发布重定向（DESCRIBE 重定向到目标节点）未实现，发布端落点仍由客户端连哪个 VIP 或地址决定。把选节点结果接进发布/播放入口是后续工作，不在当前版本的能力范围内。

回程同步（cluster_sync）解决播放侧跨节点可达：节点 A 的心跳广告了挂载 /live/cam1 而节点 B 本机无此挂载时，B 每 2 秒同步一轮，把它注册为指向 A 的按需 RTSP 代理挂载（上游为 rtsp://A地址:A的rtsp_port/live/cam1，TCP interleaved）。注册时只做一次上游 DESCRIBE 确认描述，媒体拉流仍惰性（仅当 B 上出现订阅者时才从 A 拉流，订阅消失后按代理空闲回收策略停拉）。注册失败按路径 10 秒退避重试；A 消失（心跳 TTL 过期）或不再广告该路径时，B 自动注销该代理挂载。注意回程媒体流要走节点间网络，跨机房部署需评估带宽与时延；rtsp_port 为 0 的旧对端（不支持 v3 心跳）会被跳过。

边界：HA 仍是主备门禁形态（standby 拒绝 Publisher 注册），回程同步只让已收到成员表的节点能播放对端挂载，不构成双活；会话不跨机迁移，故障转移与会话恢复契约见下文。

## 转码（外部 ffmpeg 监督器，v1）

定位：v1 不做内置转码器，用外部 ffmpeg 子进程做阶梯转码——每路源挂载被拉到本机 RTSP 环回口转码后以新挂载发布。创建 [[transcode]] 配置后，/transcoded/<name>/<height>p 即为可播放的 rendition 挂载（HLS/RTSP/WHEP 照常）。前置条件：系统 ffmpeg 含 libx264、RTSP 动态发布开启。局限：各 rendition 是独立挂载，HLS 主播放列表的自适应切换未聚合；转码 worker 退出后按 1-30s 退避自动拉起，ffmpeg 不存在则只告警一次并停工。

    [[transcode]]
    name = "cam1"
    source = "/live/camera1"
    [[transcode.renditions]]
    height = 720
    video_bitrate_kbps = 2500
    [[transcode.renditions]]
    height = 360
    video_bitrate_kbps = 800
    audio_bitrate_kbps = 96

### 故障转移与会话恢复契约

故障转移（备机提升）时，在途会话不迁移，按协议逐项保证：

- 发布端：内建 RTMP/SRT pull/push 监督器与 RTSP 拉流端带退避自动重连；外部发布端（OBS、相机）取决于其自身重连策略。旧主降级时有 10 秒排空窗口，之后发布者挂载被回收、发布端在新主重连。
- HLS/DASH 播放：客户端持续轮询播放列表，自动跟随到新主，无需重建会话（窗口内的旧分片在备机上不可见，表现为短暂卡顿后恢复）。
- RTSP 播放：session 不迁移，客户端重新 DESCRIBE/PLAY 即可。
- WebRTC：DTLS/SRTP 会话密钥不可跨机迁移（协议限制，不做密钥导出），WHEP 播放器断开后重新 POST 建连；WHIP 发布端同理重新发布。管理端播放页断线可手动重试，SDK 客户端应实现自动重建。

同机双实例联调时注意：两实例必须错开全部监听端口（http/rtsp/rtmp/srt/ws-flv），并使用独立 state/media/recordings 目录（SQLite 与录制文件不可双开）。

集群联调参数：两实例的 heartbeat_interval 与 failover_timeout 建议成对调整——联调可用 1s/3s 快速收敛，生产按机房时延与抖动放大（如默认 2s/10s），failover_timeout 过小会把短暂网络抖动误判为对端失联并触发提升。同机联调时 peer_url 用 127.0.0.1 回环地址，两实例的 state_dir、media、recordings 全部独立（各用一份 SQLite，靠心跳同步挂载清单而非共享库文件）。

节点身份与 epoch：[ha] node_id 未配置时默认 node-<启动时刻秒>，两实例在同一秒内启动会得到相同默认 node_id，联调时建议显式配置 node_id 区分。epoch 同为启动时刻秒，同秒启动或同秒重启时破平局无法区分先后，双方可能同时降级并在超时后重新提升，表现为短暂不可用；规避办法是显式配置不同 node_id 并错开启动时刻。

## 备灾：打包备份与恢复

单文件快照用既有 --db-backup；整机备灾使用 --backup-dir 打包（可在服务运行中执行，在线一致性快照，与 --db-backup 同为 VACUUM INTO）：

    rtflow-server --config /etc/rtflow/rtflow.toml --backup-dir /var/backups/rtflow/2026-06-12

包内文件：

- state.sqlite：SQLite 一致性快照（权限 0600）。库内含 stream keys、代理挂载登记、录制索引等控制面状态。
- 配置文件拷贝（若配置文件存在，权限 0600）：含管理口令与 token secret 等敏感项，须按密级保管、限制分发。
- MANIFEST.txt：打包时间（Unix 秒）、版本号、HA 是否启用与角色（primary/standby/disabled）、包内文件清单与字节数（0600）。

恢复（单机）：

1. 停掉目标实例，确认无进程占用其 state_dir。
2. 把包内 state.sqlite 复制到该实例 state_dir 下的数据库路径（默认 rtflow.db；若配置了 storage.database 则以其为准），覆盖前先备份现文件。
3. 把包内配置文件放回 --config 指向的位置，核对 [ha] 段的 peer_url 指向存活对端。
4. 启动实例并以 /readyz 与 --db-info 核对 schema 版本与库大小，再抽查 stream keys / 录制索引是否在位。

RPO 与 RTO：

- RPO 取决于备份间隔：两次打包之间新建的 stream key、代理登记变更与录制索引增量会丢失（恢复后以包内快照为准）。媒体面文件（recordings 目录本体、VOD 媒体文件）不在包内，需按 recordings 目录另行制定备份策略（例如定时快照到独立存储），未托管进包。
- RTO（单机恢复）为拷贝文件加重启，通常分钟级；双实例 HA 时对端自动提升通常在 failover_timeout 内完成（见上节），备灾包用于整机丢失后的重建，不替代 HA。

约束：

- 同一 SQLite 数据库文件不可被两个实例同时打开（文件锁/单写）；不要把同一 state_dir 挂到两台机器上共享运行。备灾恢复始终是文件级拷贝。
- 恢复到新机后如该实例仍与旧节点互为 ha peer，必须先确认旧节点已下线或网络隔离，再启动恢复实例，避免双主（epoch 破平局只兜底收敛，不替代停旧流程）。
- 建议用定时任务周期执行 --backup-dir 并落到独立于数据盘的备份存储；MANIFEST.txt 中的 version 与 ha_role 可用于恢复前核对来源节点与版本是否匹配目标二进制。
