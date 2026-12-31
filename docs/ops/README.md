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

多个实例用 [ha] 配置互为对端：主实例 role = "primary"，其余为 standby；peer_urls 列出全部对端 HTTP 基址（旧 peer_url 单点配置仍兼容，非空时以 peer_urls 为准）。备实例监听照常绑定，但 Publisher 注册被门禁拒绝（Conflict，RTSP 动态发布例外见集群章节的发布重定向），其余静态/代理/VOD 挂载不受影响。看门狗每 heartbeat_interval 向每个对端 GET /ha/heartbeat 并喂入成员表：仅当全部对端都无 active 报告且累计超过 failover_timeout 时备实例自动提升；多个 active 并存时按 (epoch, node_id) 全序由最大者保留、其余自动降级（含 10 秒排空），避免双主。已连接的会话不迁移，发布端靠各自重连恢复；浏览器播放会话断开后重新 WHEP 即可。

    [ha]
    enabled = true
    role = "standby"
    peer_url = "http://10.0.0.1:13080"
    peer_urls = ["http://10.0.0.1:13080", "http://10.0.0.3:13080"]
    heartbeat_interval = "2s"
    failover_timeout = "10s"

rtflow_ha_active 指标反映当前是否接受发布注册，应急时可用它确认故障转移是否发生。心跳端点在配置 [ha] heartbeat_token 后要求请求头 X-Rtflow-Heartbeat-Token，未配置时端点对所有能连到它的人开放（会广播挂载清单也可被伪造）——心跳跨越不可信网络时必须配 token 并在防火墙上限制来源。

## 集群：成员表与集群中继（cluster relay）

在主备之上，心跳 v3 广告 node_id、rtsp_port、负载计数（sessions_active、mounts_active）与协议 version（当前 1，缺失按 0=旧对端）。看门狗每轮探测对端集合：静态 peer_urls 与 peer_file 名单（每轮重读、合并去重）取并集，并入从对端心跳学到的成员（见下），逐个喂入 ClusterTable 成员表（observe/alive/prune）；自身状态由心跳端点直接读本机注册表，不查成员表。节点本地状态统一托管于 state_dir/ha-state.toml（程序生成勿手改）：node_id 未配置时读取或生成一次后复用，epoch 高水位保证同节点重启间严格递增（不再纯墙钟），集群任期 term 经心跳交换高水位、换主时递增并落盘，投票记录 voted_term/voted_for 同文件持久化以保证同任期只投一票。胜负全序为 (term, epoch, node_id)，不再依赖各机器墙钟的相对偏差。对端靠显式配置或文件名单播种：种子只需连通即可——心跳附带已知成员名单（members），各节点从对端心跳学习新成员并纳入探测（上限 64、仅 http(s)），增删节点改名单文件或只在种子节点登记、其余自动发现，下一轮自动互探。提升与租约纪律：全部对端无 active 才进入提升流程；quorum 未配置时成员数达 3 自动启用（也可强制 true/false）：提升确认轮先要求多数派可达、再走多数派投票（候选任期取本地 term、确认轮见证 term 与自身投票记录 term 的最大值加一，自投并落盘后向各对端 POST /ha/vote 收票，得票严格过半才提升，未过半时采纳收票中见到的更高任期以便下一轮直接越过（自身低任期票据随之失效）；未开 quorum 时保持确认探针直接提升），且 active 节点的租约每轮续验——持续一个 failover_timeout 失去多数派即自动降级（与全序降级同款 10 秒排空），少数派分区既不能提升也不能保住旧主；关闭 quorum 时分区两侧仍可能各自提升，愈合后按 (epoch, node_id) 全序收敛为单一 active。

ClusterTable 提供 select_for_mount（TTL 内广告了该挂载的存活节点中取 sessions_active 最低者）与 select_active（存活且 active 的节点中取负载最低者）。接线现状：select_active 已接进 RTSP 发布重定向——向门禁关闭的 standby 做 RTSP 动态发布 ANNOUNCE 时，本机回 302 Found + Location: rtsp://目标host:目标rtsp_port/路径（目标为成员表中负载最低的 active 节点），跟随重定向的客户端一次落点。select_for_mount 仍仅内部与单测使用。fencing 前移：同一路径已有更高 (epoch,node_id) 的 active 对端在播时，本机 Publisher 注册直接被拒（全协议门禁），RTSP ANNOUNCE 同样重定向到在播对端——双主窗口不再靠事后排空收敛。边界如实说明：并非所有发布器都跟随 RTSP 重定向（须实测你的发布端），发布端仍应配置双地址或自身重连兜底；RTMP/SRT 向 standby 发布仍本地拒绝、无重定向；WHIP 在门禁/围栏时回 302 到目标节点并清理会话，与 RTSP 共用同一 steering 目标计算。播放侧不做重定向，靠下文集群中继解决。

多活分片模式（[ha] mode = "sharded"）：全部节点门禁常开（role/quorum 不生效，看门狗只维护成员表不翻门禁），每条路径按 rendezvous 哈希归属在存活成员中唯一的 owner 节点——落到非 owner 的发布经 fence 在注册表层拒绝，RTSP ANNOUNCE 与 WHIP 直接 302 到 owner；成员变化只重映射新发布，已在播不受影响。RTMP/SRT 无重定向，落错节点靠发布端/LB 重试落点。promote/demote API 在该模式返回 409。从单主热点切换到分片只需改 mode 并逐台重启，存量发布在重启时随连接重建落到各自 owner。

集群中继（cluster_relay 模块）解决播放侧跨节点可达：节点 A 的心跳广告了挂载 /live/cam1 而节点 B 本机无此挂载时，B 每 2 秒同步一轮，把它注册为指向某上游节点的按需 RTSP 代理挂载（上游为 rtsp://上游地址:其rtsp_port/live/cam1，TCP interleaved）。注册时只做一次上游 DESCRIBE 确认描述，媒体拉流仍惰性（仅当 B 上出现订阅者时才向上传拉流，订阅消失后按代理空闲回收策略停拉）。注册失败按路径 10 秒退避重试；上游节点消失（心跳 TTL 过期）或不再广告该路径时，B 自动注销并改选上游。注意中继媒体流要走节点间网络，跨机房部署需评估带宽与时延；rtsp_port 为 0 的旧对端（不支持 v3 心跳）会被跳过。

链式拉流与源站保护：心跳另广告 origins（本地有已连接 Publisher 的挂载与 Local/Vod 挂载，Proxy 挂载永不为源）与 pulling（path@depth 列表，本节点中继拉流的深度）。选上游时，有活源站则优先从正在拉流的浅层节点链式拉取（深度上限 3 且严格递增防环），无可用链时从负载最低的源站直拉（深度 1）；全集群无该路径活源站时不注册。热门路径因此不在源站汇聚成扇入风暴，而是由浅层节点分摊；源站死亡后纯中继环必然解散（无活源站即注销），不会留下黑洞代理挂载。

边界：HA 仍是主备门禁形态（standby 拒绝 Publisher 注册，RTSP 动态发布按上段重定向），集群中继只让已收到成员表的节点能播放对端挂载，不构成双活；分区双主的收敛靠 (epoch, node_id) 全序降级，开启 quorum（含未配置时 3+ 节点自动启用）后多数派不可达不能提升、投票未过半也不能提升，存量 active 也会因租约过期自动降级；会话不跨机迁移，故障转移与会话恢复契约见下文。集群级回归演练见 cargo xtask test ha（三节点进程内 chaos：中继传播、keys 同步、故障接管、少数派租约降级，默认忽略、手动运行）。

控制面同步（覆盖 stream keys、API 路径规则与代理挂载）：各节点每 10 秒从存活对端拉取 /ha/keys 与 /ha/paths 快照（与心跳同一 token 门禁，keys 含 Argon2 哈希无明文），按 kid/路径名以 revision 做 last-write-wins 合并入本机 SQLite——任意节点新建/更新/吊销的 key 与 API 路径至多一个周期后全员可见，故障提升后新主立即可验签与按路规则鉴权。删除以墓碑传播（disabled+revision 递增的记录），陈旧快照无法复活已删路径；重新创建同名路径以更高 revision 复活。路径规则中 config 来源的以各节点配置文件为准不参与同步。代理挂载登记含上游凭据，改走加密载荷同步：拉取方发送临时 X25519 公钥，源端以派生会话密钥 AES-256-GCM 封存快照后回传（凭据永不以明文上网线，落盘时按本机主密钥 reseal），端点强制要求 heartbeat_token（未配置 token 时拒绝服务且本地不拉取）；代理挂载的删除同样以墓碑（deleted+revision 递增，墓碑本身不携凭据）传播，应用端镜像管理 API 的运行时注册/注销。录制索引仍本地存储（整机恢复走备灾包）。

手动切换与状态查询走管理 API（与其它管理接口同一鉴权，[ha] 启用时注册）：GET /admin/api/v1/ha/status 返回本机角色、发布门禁状态与成员表快照；POST /admin/api/v1/ha/demote 先在旧主执行（关门禁并 10 秒后排空 publisher），再 POST /admin/api/v1/ha/promote 在新机执行（开门禁）。顺序不可反：对端仍在 active 且全序占优时，看门狗会在下一轮把手动提升再降回去，这是保护不是故障。提升接口有安全门：更高序对端仍 active 时返回 409 并提示先对该对端降级（低序 active 可被合法高序接管）。节点收到 SIGTERM/Ctrl-C 时先降级并排空 publisher 再退出，对端可更快接管。/readyz 响应带 ha_role 与 publish_active，LB/K8s 可据此把发布流量摘离 standby；只需要纯状态码门禁时用 GET /readyz/publish（可发布时 200、门禁时 503；播放流量在 standby 仍可 serving，靠集群中继）；/healthz 保持纯存活语义不变。

Kubernetes 部署见 deploy/helm/rtflow-ha/：StatefulSet 三副本（0 号 primary）、无头服务按 Pod DNS 互探、peer_file 名单由副本数自动生成、各自独立 PVC；对外仍需在端口前放 LB/Ingress。values.storage.sharedRecordings=true 时录制目录改用 ReadWriteMany 共享卷（需支持 RWX 的存储类），各节点 VOD 扫描可达彼此录制文件（录制索引仍以各节点本地 DB 为准）。

### 共识机制（多数派投票 + 租约，不引入外部共识服务）

谁是 active 的决定由 rtflow-ha 内置机制完成（决策记录 ADR-0007）：候选任期取本地 term、确认轮见证 term 与自身投票记录 term 的最大值加一；投票一任期一票，票据（voted_term / voted_for）与 term/epoch 高水位持久化在 state_dir/ha-state.toml（进程内锁串行写、tmp+rename 原子替换）；互异选民严格过半才提升，失败时采纳见证到的更高任期。active 每轮续验多数派可达，持续一个 failover_timeout 失去多数派即自动降级。边界：quorum 关闭的双节点部署在网络分区时可短暂双主、愈合后按 (term, epoch, node_id) 全序收敛为单一 active；票据只存本机磁盘，状态目录整体丢失会忘掉已投票（不产生双主，但浪费一轮任期），恢复节点必须还原 ha-state.toml（备灾包已包含），不要从空状态目录加入集群。控制面同步（keys/paths/proxy 快照）是 revision last-write-wins 复制，不是共识：它允许短时不一致，只负责让新主尽快可验签。完整机制、边界与重新评估触发条件见 [ADR-0007](../architecture/decisions/0007-ha-consensus.md)。

## 统一入口：VIP/LB 部署

固定推流地址指向 VIP/LB（rtflow 不内置入口网关），现成配置见 deploy/lb/：同网段双机用 keepalived VIP 直绑 rtflow 节点（track_script 读 /readyz 的 publish_active 给持有者动态 +50 权重，VIP 跟随 active 节点，SRT/UDP 也适用）；标准生产用 HAProxy 双机 + keepalived VIP——RTSP/RTMP 前端以响应体门禁只送 active 节点，HTTP 前端任意节点可落（播放靠集群中继），SRT(UDP) 无健康响应协议只能无门禁转发、靠摄像头重连。云 LB/K8s Service 同为四层透传模型，健康检查做不到 publish_active 门禁时靠 RTSP 重定向与摄像头重连兜底。LB 自身必须双实例，否则是新的单点；DNS 轮询对 RTSP 长连接不可靠，不推荐。详见 deploy/lb/README.md。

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

- 发布端：内建 RTMP/SRT pull/push 监督器与 RTSP 拉流端带退避自动重连；外部发布端（OBS、相机）取决于其自身重连策略。向 standby 的 RTSP 动态发布若客户端跟随 302 重定向会一次落到 active 节点（见集群章节），不跟随者仍靠双地址重连。旧主降级时有 10 秒排空窗口，之后发布者挂载被回收、发布端在新主重连。
- HLS/DASH 播放：客户端持续轮询播放列表，自动跟随到新主，无需重建会话（窗口内的旧分片在备机上不可见，表现为短暂卡顿后恢复）。
- RTSP 播放：session 不迁移，客户端重新 DESCRIBE/PLAY 即可。
- WebRTC：DTLS/SRTP 会话密钥不可跨机迁移（协议限制，不做密钥导出），WHEP 播放器断开后重新 POST 建连；WHIP 发布端同理重新发布。管理端播放页断线可手动重试，SDK 客户端应实现自动重建。

同机双实例联调时注意：两实例必须错开全部监听端口（http/rtsp/rtmp/srt/ws-flv），并使用独立 state/media/recordings 目录（SQLite 与录制文件不可双开）。

集群联调参数：各实例的 heartbeat_interval 与 failover_timeout 建议成对调整——联调可用 1s/3s 快速收敛，生产按机房时延与抖动放大（如默认 2s/10s），failover_timeout 过小会把短暂网络抖动误判为对端失联并触发提升。peer_urls 与 peer_file 可混用（取并集去重），扩缩容时只改文件名单、节点无需重启；quorum 未配置时 3+ 节点自动启用（强制 true 时少于 2 个对端且无 peer_file 会被配置校验拒绝），两节点维持超时故障转移。心跳 token 必须全节点一致（不一致时互相 401、全体误判失联），同机联调时对端地址用 127.0.0.1 回环，各实例的 state_dir、media、recordings 全部独立（各用一份 SQLite，靠心跳同步挂载清单而非共享库文件）。

节点身份与 epoch：[ha] node_id 未配置时由 rtflow-ha 持久生成并写入 state_dir/ha-state.toml（启动秒+随机后缀）跨重启复用；epoch 与 term 也是该文件中的单调高水位（重启严格递增），不再纯依赖墙钟，同节点重启不会再出现 epoch 相同——跨节点同秒启动由 node_id 字典序定胜负，仅 epoch 与 node_id 全同（多台误配相同 node_id）时全序退化。生产推荐显式配置不同的 node_id。1.0 起不再读取旧的 node-id/ha-epoch/ha-term 散文件。

## 备灾：打包备份与恢复

单文件快照用既有 --db-backup；整机备灾使用 --backup-dir 打包（可在服务运行中执行，在线一致性快照，与 --db-backup 同为 VACUUM INTO）：

    rtflow-server --config /etc/rtflow/rtflow.toml --backup-dir /var/backups/rtflow/2026-06-12

包内文件：

- state.sqlite：SQLite 一致性快照（权限 0600）。库内含 stream keys、代理挂载登记、录制索引等控制面状态。
- 配置文件拷贝（若配置文件存在，权限 0600）：含管理口令与 token secret 等敏感项，须按密级保管、限制分发。
- ha-state.toml（HA 状态文件存在时）：节点 id、epoch/term 高水位与已投投票记录，是节点共识状态的一部分，须随包还原（见上文共识机制的边界）。
- MANIFEST.txt：打包时间（Unix 秒）、版本号、HA 是否启用与角色（primary/standby/disabled）、包内文件清单与字节数（0600）。

恢复（单机）：

1. 停掉目标实例，确认无进程占用其 state_dir。
2. 把包内 state.sqlite 复制到该实例 state_dir 下的数据库路径（默认 rtflow.db；若配置了 storage.database 则以其为准），覆盖前先备份现文件。
3. 把包内配置文件放回 --config 指向的位置，核对 [ha] 段的 peer_url 指向存活对端；包内 ha-state.toml（存在时）一并复制回 state_dir（恢复任期与票据记忆；整机替换无法还原该文件时，节点以新状态加入集群，可能浪费一轮任期，但不产生双主）。
4. 启动实例并以 /readyz 与 --db-info 核对 schema 版本与库大小，再抽查 stream keys / 录制索引是否在位。

RPO 与 RTO：

- RPO 取决于备份间隔：两次打包之间新建的 stream key、代理登记变更与录制索引增量会丢失（恢复后以包内快照为准）。媒体面文件（recordings 目录本体、VOD 媒体文件）不在包内，需按 recordings 目录另行制定备份策略（例如定时快照到独立存储），未托管进包。
- RTO（单机恢复）为拷贝文件加重启，通常分钟级；双实例 HA 时对端自动提升通常在 failover_timeout 内完成（见上节），备灾包用于整机丢失后的重建，不替代 HA。

约束：

- 同一 SQLite 数据库文件不可被两个实例同时打开（文件锁/单写）；不要把同一 state_dir 挂到两台机器上共享运行。备灾恢复始终是文件级拷贝。
- state_dir 内的 ha-state.toml（node_id/epoch/term）不在备份包内（包只含 state.sqlite 与配置）：恢复到新机后身份重新生成、epoch/term 取新机文件高水位，属预期；需要保留原身份时可手动拷回该文件。
- 恢复到新机后如该实例仍与旧节点互为 ha peer，必须先确认旧节点已下线或网络隔离，再启动恢复实例，避免双主（epoch 破平局只兜底收敛，不替代停旧流程）。
- 建议用定时任务周期执行 --backup-dir 并落到独立于数据盘的备份存储；MANIFEST.txt 中的 version 与 ha_role 可用于恢复前核对来源节点与版本是否匹配目标二进制。
