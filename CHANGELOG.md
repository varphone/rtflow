# Changelog

本文件遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/)，
版本号遵循 [Semantic Versioning](https://semver.org/lang/zh-CN/)。

## [Unreleased]

## [0.5.0] — 2026-12（运行时性能与实时性）

### Added

- `rtflow_rtp::WireFrame`：整帧 wire 缓冲（一次分配 + `Bytes` 切片，帧间保留容量），UDP 与 interleaved 发送共用。
- `rtflow_mount::derived::DerivedPayloadCache`：按 `Arc<AccessUnit>` 身份共享「派生负载」，HTTP-FLV 与 RTMP 播放共用同一份 Annex-B→AVCC 转换结果。
- `Guard::admit_verification`：昂贵凭证校验（Argon2）的 per-IP 配额，`RTFLOW_AUTH_RATE_PER_IP` 可调。
- `SegmentRing::latest_sequence` / `notified`：HLS 阻塞重载的通知接口（不再轮询整窗快照）。
- `rtflow_rtmp::flv::{build_video_tag_cached, video_payload_cached}`：播放侧复用 mount 共享的 AVCC 负载。
- 基准与工具：criterion 基准 `rtp_send`/`mount_fanout`/`flv_mux`/`depacketize`/`rtmp_play`，`scripts/perf-baseline.sh`，`tests/alloc` 每帧分配预算断言，`tests/system/fanout_threads.rs` 多线程扇出测量。

### Changed

- `AccessUnit::nal_offsets` 现在由 depacketizer 填好（`[nal_start…, len]`）：代理重打包走偏移切片，不再扫描 Annex-B 起始码；不读取该字段的消费者行为不变。
- 组播与 SRT 收包缓冲改为显式 `SO_RCVBUF`（组播 4 MiB 收 / 1 MiB 发；SRT 使用 `SrtConfig::recv_buffer_size` + 4 MiB 发），超出 `net.core.rmem_max` 仍会被内核截断。
- HLS/DASH VOD 的源指纹按 id 缓存 2 s（仍在录制的目录最多 2 s 后可见变化），管理台 VOD 列表的缓存统计移出运行时。
- 认证：`$argon2id$…` 凭证的校验结果缓存 60 s（拒绝 10 s），并新增 per-IP 校验配额（默认 10 次/秒、突发 2×）。
- `[profile.release.package.rtflow-{rtp,srtp,rtcp}] opt-level = 3`，其余保持 `s`（`rtflow-server` release 体积 +0.21%）。
- `rtflow-admin` 的登录处理器拆分到 `api/login.rs`（`api/mod.rs` 894 → 846 行）。

### Fixed

- WS-FLV：`write_vectored` 单次调用返回短写时尾部字节被丢弃（慢客户端/弱网下 FLV 帧错位、播放器花屏）。改为推进 iovec 直到整帧写完，并用定时器 `interval` 取代每帧新建的 200 ms `sleep`。
- RTSP：`FrameBus` 的 `Notify` 未提前注册，`send` 落在「状态检查」与「await」之间时唤醒丢失（低帧率流多等一帧、发布端暂停时最后一帧滞留）。改为 `Notified::enable()` 后再查状态，并补竞争回归测试。
- RTSP：删除发送任务中不可达的周期 RR 分支（`last_sr_ntp` 从未赋值；接收侧 RR 由 `RtcpSession::poll_report` 发送）。
- WHEP：SDP 应答里的 H.264 `profile-level-id` 改为取自实际码流的 SPS（mount 从首个关键帧注入的 fmtp、启动缓存或静态描述），不再固定/回显媒体引擎默认的 Baseline 3.1；高层级（如 5 MP）码流在浏览器侧看到的 profile/level 与 SDP 一致。SDP 重协商（PATCH）同样应用；媒体引擎协商用的 track fmtp 保持在其支持范围内，避免 `add_track` 因未知 profile 失败。

### Performance

- RTP 发送：新增整帧 `WireFrame`（`rtflow_rtp::WireFrame`），UDP 与 interleaved 发送从「每包一个 `BytesMut` + `split().freeze()`」改为「整帧一块 arena + `Bytes` 切片」，并在帧间保留容量（26 包整帧由约 27 次分配降到 2 次）。
- `sendmmsg` 批发送在 `EWOULDBLOCK` 时按 socket 可写重试剩余包，不再退化为逐包 `send_to().await`（IDR 突发时最明显）。
- HTTP-FLV：Annex-B→AVCC 每帧只转换一次并在 mount 内共享给所有订阅者（`DerivedPayloadCache`，按 `Arc` 身份匹配），单遍「分类→尺寸→转换」取代 3~4 遍全帧扫描；60 KB 帧每订阅者编码由 102 µs 降到 0.7 µs，2 个订阅者共享同一帧时每帧分配量由线性翻倍降到 0.25 次。
- 出口码率记账去掉每次写一次的 `RwLock` 读，写侧每 64 KiB 汇总上报；`egress_total` 按 cache line 对齐。
- RTSP 写路径：`TimedWriter` 每条连接复用一个 `Sleep`，删除重复的外层 `timeout`（原先每次写一次堆分配 + 两次定时器注册）。
- NACK 重传缓存改为 `seq & mask` 定长环（O(1) 查找，原为每次最多 512 项线性扫描），并直接复用已解析的 `RtpPacket`。
- 新增 bench `rtp_send`、`mount_fanout`、`flv_mux` 与 `[profile.bench] opt-level=3`；`tests/alloc` 增加每帧分配预算断言；新增 `scripts/perf-baseline.sh`。
- 修复既有 SRTP bench：复用同一序号会被 SRTP 重排/重放检查拒绝（`unwrap` panic），改为每次递增序号；unprotect 改为 protect+unprotect 往返。
- SRTP/SRTCP：`Aes128Cm::apply` 改为栈上 16 字节块原地 XOR，认证新增分段 `tag_parts`/`verify_parts`，protect/unprotect 直接在输出缓冲内加解密。每包分配 protect 4→2、unprotect 6→1（`tests/alloc` 断言）。
- JitterBuffer：`BTreeMap` 改为 `sequence & mask` 定长环，去掉每包一次节点分配/释放与释放最早包的全表重扫（行为由既有重排/去重/回绕/超时用例锁定）。
- 组播与 SRT 收包缓冲：此前用内核默认 `SO_RCVBUF`（约 208 KiB，20 Mbit/s 下不足 80 ms），IDR 突发直接丢包；现设 4 MiB 接收（`SrtConfig::recv_buffer_size` 此前无读者）与 1 MiB/4 MiB 发送。
- 管理服务：录制目录 `VodCatalog::refresh`（每 2 s）与 `prune` 从 tokio worker 移到 `spawn_blocking`，大目录不再卡住数据面。
- 小项：`MountId: Borrow<str>`（注册表查找不再每次分配 `Arc<str>`）、管线 `One` 输出零分配迭代、SDES CNAME 的 `HOSTNAME` 缓存为进程内 `OnceLock`。
- 构建：`[profile.release.package.rtflow-{rtp,srtp,rtcp}] opt-level = 3`，其余保持 `s`（`rtflow-server` release 体积 +0.21%）。
- RTMP 解块：每个 chunk 的 `to_vec` + `extend_from_slice` 双拷贝改为 `split_to` 零拷贝挂接（单 chunk 消息完全不拷贝，多 chunk 消息完成时合并一次），并补上此前只声明未使用的 `MAX_REASSEMBLY_BYTES` 重组预算检查。
- HLS：`_HLS_msn` 阻塞重载改为「`SegmentRing` push 通知 + 先注册再复查」，不再每 50 ms 克隆整窗轮询；LL-HLS 只在实际产出 part/segment 时 `notify_waiters`（原为每帧），阻塞重载由 100 ms 轮询改为一次等待剩余预算，flush 路径补通知。
- `/metrics`：计数器/仪表/直方图渲染改用 `writeln!` 直写，去掉每指标 3 次 `format!` 临时分配。
- RTP 接收：H.264/H.265/opaque 视频的访问单元改为直接在单块 `BytesMut` 内按 Annex-B 组装并在标记包处 `freeze` 交付，每 AU 的整帧拷贝由 2 遍降为 1 遍；`AccessUnit::nal_offsets` 由 depacketizer 填好，代理重打包不再扫描起始码。新增 `depacketize` bench 与每 AU 分配预算断言。
- RTMP 播放：Annex-B→AVCC 转换结果按 `Arc` 身份缓存在 mount 的 `DerivedPayloadCache` 上（与 HTTP-FLV 共用），同一 mount 的第 2 个及以后播放者不再重复转换；新增 `rtmp_play` bench 与缓存命中用例。
- HLS/DASH VOD：`ensure()` 此前每次请求（含每个分片请求）都在运行时线程上遍历录制目录计算指纹（一天 10 s 分片约 8600 次 `stat`）；改为按 id 缓存 2 s 并在 `spawn_blocking` 计算，管理台 VOD 列表的缓存目录统计同样移出运行时。
- 认证：`$argon2id$…` 用户口令/流密钥的 Argon2 校验此前在每次认证请求上执行（release 实测约 30 ms/次，HTTP/HLS 每个分片一次）；新增短 TTL 校验缓存（接受 60 s / 拒绝 10 s，键为身份+口令摘要，不存明文），管理员登录的校验改到 `spawn_blocking`。
- 认证：新增 `Guard::admit_verification` per-IP 令牌桶（默认 10 次/秒、突发 2×，`RTFLOW_AUTH_RATE_PER_IP` 可调），只对 Argon2 缓存未命中计费，已接入 RTSP/RTMP/SRT/HTTP/管理台登录，防止轮换凭证耗尽 CPU；管理台登录处理器拆到 `api/login.rs`（`api/mod.rs` 894→846 行）。

## [0.4.0] — 2026-11（浏览器分发、实验协议与依赖基线）

### Added

- 管理台：新增“测试体验”页，可启动受控的 RTMP/RTSP/SRT 测试推流（ffmpeg testsrc2），查看任务/ stderr/播放地址并停止；默认关闭，固定参数、本机目标、并发/时长/分辨率限制，shutdown 回收子进程。

- 控制台内置 dash.js：直播/点播按 URL 自动选择 HLS 或 DASH 播放，路径/详情/卡片提供 DASH 播放与地址复制。

- LL-DASH：新增 `/dash-ll/*`，按轨 `LlSegmenter` + HTTP chunked transfer，MPD 标 `availabilityTimeComplete=false`、`availabilityTimeOffset`、`ServiceDescription/Latency` 和 `UTCTiming`；控制台直播详情可预览。

- DASH UTCTiming：服务端新增 `/api/v1/time`，MPD 使用 `http-iso` 时间源；库默认回退 `direct`。

- DASH ABR-ready：直播/VOD 多视频轨生成同一 AdaptationSet 下多个 Representation（独立 init/segment、codecs、宽高、frameRate）；直播/VOD 多音轨生成独立 AdaptationSet/Representation。

- DASH VOD：录制目录通过独立 fMP4 缓存生成 static MPD（`/dash-vod/{id}/...`），支持 token、缓存失效和点播页地址；H.265 codec 改从 hvcC 提取；frameRate 从 fMP4 trun 样本时长估算。

- DASH 直播完善：参考 SRS 的按轨独立 fMP4 布局（`video-init.mp4`/`audio-init.mp4` 与 `video-N.m4s`/`audio-N.m4s`），服务端 MPD/init/segment 路由修正为相对 URL，token query 透传到 init/分片，新增 `[dash]` 分片/窗口/缓冲配置、`UTCTiming`、按实际分片估算带宽，发布者重连时保持 AST 并接续时间轴；新增 MPD/服务端端到端测试与 DASH 指南。

- RTSP 拉流定时窗口：`schedule` 支持按周几和本地时间启停拉流，跨天窗口、窗口外状态 `scheduled`，停止时自动结束录制；控制台提供定时表单与列表标记。

- ONVIF 设备发现（`onvif` feature，默认关闭）：新增独立 crate `rtflow-onvif`（WS-Discovery、设备信息/GetProfiles/GetStreamUri、HTTP Basic/Digest），`rtflow` 门面导出为 `rtflow::onvif`；控制台“发现设备”可预填 RTSP 拉流。

- RTSP 拉流输出：`outputs` 支持 RTSP/HLS/DASH/HTTP-FLV/WebRTC 直播、录制与最大观看数；创建/修改拉流源时自动创建受管路径策略，删除时清理，重启后自动恢复。

- 拉流录制闭环：录制器识别代理 streaming 状态，拉流源可按路径自动录制，录制分段进入点播目录。

- 管理台“RTSP 代理”更名为“RTSP 拉流”，列表展示输出与录制状态，详情提供直播/点播入口；路径页标识拉流受管策略。

- SQLite schema v2：`proxy_mounts` 增加 `outputs` 列，旧数据库自动迁移。

- SRT 端点详情抽屉（连接、远端、延迟、加密、流量、错误）与编辑/启停/删除入口。

- 概览新增接收帧速率曲线（近 2 分钟、当前/峰值），随自动刷新更新。

- 管理台新增审计日志页（`/audit`），读取最近 300 条控制面/认证事件，支持搜索、
  变更/认证分类与结果标记。

- 业务数据改用 SQLite（`state/rtflow.db`，WAL）：路径、推流密钥、RTSP 代理、
  SRT pull/push、幂等键；TOML 服务配置保持不变，旧 JSON/TOML 业务数据首次启动
  一次性导入。秘密字段 AES-256-GCM 加密，DB/主密钥 0600。

- 管理台新增代理/SRT 列表与创建/删除/重启操作，业务 CRUD 走
  `/admin/api/v1`；代理/SRT 端点支持 revision + If-Match，SRT 单端点热更新。

- RTSP 拉流代理：`[proxy]`/`[[proxy.mounts]]` 配置、按需/常连、失败退避重试、
  per-mount `idle_grace`、SIGHUP 增删改、上游 host/CIDR/私网策略、DNS 固定、
  重定向策略、并发/数量上限、运行时持久化、缓存 SDP 快速重连、媒体空闲看门狗、
  周期描述刷新、RTCP SR 多轨 A/V 对齐。

- 代理管理 API：`GET/POST/PATCH/DELETE /admin/api/v1/proxies`、restart、probe，
  状态含 attempts/retry/last_error/bytes；代理 configured/streaming 指标与管理页
  只读表格。

- 代理传输矩阵测试：UDP/TCP/461 回退/multicast/SRTP/RTSPS/跨源 redirect，
  下游 Basic 鉴权、GStreamer/ffmpeg 互操作、10 代理自动化与 50 代理/200 路 HLS
  短时冒烟。

- SRT 新增连接统计（监听端、caller、sender），通过 `/api/v1/srt`、
  `/admin/api/v1/srt` 暴露 peer、mount、RTT、丢包/跳包、加解密与推拉流状态。

- SRT 新增 sender（推流）角色与 `SrtSender`：数据分包、重传窗口、ACK/NAK、
  ACKACK、keepalive、加密发送与密钥刷新（可配置包数间隔）；`rtflow-server` 支持 `[[srt.push]]`，将 mount
  复用为 MPEG-TS 后推送到远端 listener（指数退避重连）。

- SRT 新增 caller（拉流）角色与 `SrtCaller` API；`rtflow-server` 支持
  `[[srt.pull]]` 主动拉取 SRT 源并注册为可播放/可录制 mount（断线指数退避）。

- SRT 支持 HaiCrypt AES-CTR 加密（passphrase/pbkeylen/enforced_encryption），
  监听端解包 KMREQ、回显 KMRSP、解密数据并处理运行中密钥刷新；错误口令与
  明文对端按规范拒绝。

- SRT 协议与 libsrt 系工具（ffmpeg/OBS）互通：修正握手类型/字段、HSREQ/HSRSP、
  Stream ID（含字节序与 `#!::` 解析）、完整 ACK/ACKACK/RTT、NAK、keepalive、
  shutdown、DROPREQ；TSBPD 使用协商延迟并支持 TLPKTDROP 跳包与 fake ACK；
  被拒绝的连接返回 `1000+reason` 而非静默超时；新增 SRT RTT/丢包/跳包/
  握手失败指标；fuzz 修复并新增 SRT 目标。

- SRT 推流支持 HMAC token/流密钥校验；HTTP 内置 HTTPS；RTSP 会话结束触发
  `on_play_done` 钩子；RTMP 流密钥 `max_connections` 生效；控制 API 支持
  会话 cookie、Basic 与 Bearer token 三种认证。

- `rtflow-server` 增加审计日志（JSONL 轮转）、SIGHUP 热加载、RTSP TLS、
  路径观看配额、RTMP 异步认证钩子、应用级 Prometheus 指标，以及管理台
  “路径与密钥”控制页。

- 新增官方应用 `rtflow-server`：TOML 配置、RTSP/RTMP/SRT/WebRTC/HLS/LL-HLS/DASH/FLV、
  自动录制、VOD catalog、路径注册/发现、API 流密钥与 HTTP 钩子，以及
  systemd/Docker 部署资产。

- 统一结构化日志：新增 `rtflow::logging`（可选 `logging` feature，`full`
  默认包含）、`DEBUG_FILTER` 与 `docs/guides/logging.md`；覆盖 RTSP
  服务端/客户端、mount、HLS、HTTP、RTMP、WebRTC、admin 与会话 span。

- RTSP 发布增强：`ServerConfig::dynamic_publishers`（opt-in）允许 ANNOUNCE
  为未知路径创建 Publisher mount，断线且无订阅者时自动清理；

- UDP 发布端接收 RTCP SR 并回送 RR/SDES，支持独立端口与 `rtcp-mux`；
  发布端 SR 统计新增 `rtcp_publisher_sender_reports`；

- TCP interleaved 发布端同样回送 RR/SDES；

- SETUP 校验 transport mode 与 mount 角色；RECORD 必须先 ANNOUNCE；

- UDP 发布来源按 Peer IP 锁定、首个合法包学习源端口，容忍 NAT 端口变化；

- `live_vod_gateway` 开启动态 RTSP Publisher，ffmpeg 可直接推流。

- RTMP：`onMetaData` 宽高/帧率进入动态 `MediaDescription`，AVC/HEVC/AAC
  sequence header 自动建立 track；`RtmpSessionConfig::token` 支持 OBS
  stream key `name?token=...`（HMAC，日志脱敏）。

- HLS：注册表驱动的 `/hls/{mount}/index.m3u8` 直播端点，动态 RTMP mount
  无需预注册 handler；`/vod/{id}` 从录制目录或 MP4/MKV/TS 文件生成磁盘
  缓存的 VOD playlist/segment。

- 管理前端：独立 `admin` feature（`rtflow::admin::{Admin,AdminConfig}`，
  自包含登录页/仪表盘/直播管理/点播管理/系统状态；HttpOnly 会话 Cookie、
  Argon2id 口令、CSRF 校验、写操作只读开关）。默认 `full` 不编译该模块。

- `FileVodSource`；`live_vod_gateway` 示例（RTMP + HLS + admin 控制台）。

### Changed

- WebRTC：增加会话/track/frame/candidate/生命周期上限，失败/关闭的 ICE 会话可回收；修复 WHEP/WHIP 浏览器 SDP、鉴权路径和响应 Content-Length；按浏览器 offer 过滤 codec；新增 STUN/TURN 配置、PATCH trickle ICE/ICE restart、ETag/CORS；WHEP 启动裁剪到最近 150 ms 关键帧窗口并请求源端 IDR；接入 WebRTC 会话指标；转发浏览器 PLI/FIR 为源端 IDR 请求，声明/处理 NACK 并缓存最近 256 个 RTP 包重传，每秒发送 RTCP Sender Report；本机基线约 46 MB（RTMP/HLS），第 1 路 WHEP +3 MB、4 路 +3.5 MB；release 构建本机 640×360/720p/1080p 视频-only 软件源基准 p95 约 78–125ms（debug 构建会显著更高） p50≈30–70 ms、p95≈50–170 ms（含 x264 编码，硬件 VENC 不计此队列）。

- 依赖升级到当前最新版本：`tokio` 1.54、`bytes` 1.12、`clap` 4.6、`toml` 1.2、`getrandom` 0.4、`aes-gcm` 0.11、`argon2` 0.6、`quick-xml` 0.42、`reqwest` 0.13、`rusqlite` 0.43、`nix` 0.32、`broadcast-common` 15、`transmux` 0.34、`rtc`/`webrtc` 0.21、`mp4box` 0.14 等，并迁移对应 API（`getrandom::fill`、`PasswordHasher::hash_password_with_salt`、`aes-gcm` 的 nonce、`quick-xml` 0.42 的文本/实体引用事件）。`transmux` 0.34 把容器管线改成 Stage（`feed`/`poll`）：TS-HLS 与 LL-DASH 分段器按其 `MuxInput`/`MuxOutput` 驱动，`TsMuxStage` 取代 `StreamingTsMux`，LL-DASH 分片按 `styp` 切分；`Timescale`/`TrackId` 移到 `broadcast-core`，AVC/HEVC/esds box 移到 `isobmff`，未产出同步样本时的缓冲上限由调用方给出（7200 样本 / 32 MiB）。`reqwest` 改用 `rustls-no-provider` 以保持全工程单一 TLS 后端（ring），创建客户端前安装进程级 crypto provider。最低 Rust 版本随 `transmux`/`broadcast-common` 15 提升到 1.95（CI 的 MSRV 任务同步到 1.95.0）。

- 桌面数据表按页设定列宽并统一截断，分页条贴合表格面板，长内容不再挤压操作列。

- 桌面侧栏开关改为顶栏左侧的菜单按钮：桌面端点击收起/展开侧栏，移动端沿用同一按钮打开抽屉；侧栏品牌行恢复简洁，状态持久化与 aria-expanded 同步保留。

- 表单抽屉改为自上而下自然排布：分区标题、字段标签/提示与双列字段不再被纵向拉伸，输入框与下拉框统一高度；分区与字段间距收紧。抽屉和对话框标题栏的关闭按钮与标题对齐。

- 审计日志时间列拆为日期/时间两行，桌面宽度下不再截断；点播工具栏的统计与批量操作收拢为一组，窄窗口整组换行；系统页基地址/命令的复制按钮与值首行对齐。

- 代理/SRT 密码字段声明 new-password 并关闭拼写检查。

- 表单文本输入默认关闭自动大写、自动填充与拼写检查，适合路径/URL/ID。

- 侧栏与面包屑补充导航 landmark/aria-label。

- 移动端侧栏打开聚焦首个导航项，Esc/遮罩关闭后焦点回到菜单按钮，侧栏内 Tab 循环。

- 顶栏健康状态标签使用 aria-live=polite 播报变化。

- 命令面板按钮补充 dialog/键盘快捷键语义；侧栏折叠按钮同步 aria-expanded。

- 管理页增加 robots noindex,nofollow，避免被搜索引擎索引。

- 顶栏运行状态每 30 秒检查 /healthz，异常显示红点与“异常”。

- 排序按钮补充“按字段排序（升/降序）”aria-label。

- 各列表搜索框补充 aria-label，辅助技术可识别搜索对象。

- 点播页工具栏显示最近刷新时间。

- 审计页工具栏显示最近刷新时间。

- 录制页工具栏显示最近刷新时间。

- 宽表格容器增加 tabindex/role=region，键盘可聚焦并横向滚动。

- 统一细滚动条样式，颜色跟随主题。

- 管理页增加 nosniff、DENY、no-referrer 与 frame-ancestors 安全响应头。

- 管理视图点击 hash 复制完整分享链接。

- 管理端静态资源增加 ETag 与 304 协商缓存，减少重复下载。

- 打印页脚显示 rtflow 与页码（counter(page)/counter(pages)）。

- toast 悬停暂停消失、移出后 1.2 秒关闭，点击立即关闭。

- 系统页支持下载诊断信息为带时间戳的文本文件。

- 系统页增加“复制诊断信息”，汇总版本/运行时长/存储/地址/UA。

- 打印表格跨页重复表头，行不跨页拆分。

- 打印时隐藏表格最后一列操作列，避免空白列。

- 打印样式设置 12mm 页边距并加大页眉间距。

- 审计/录制表格悬停或聚焦时暂停自动刷新，离开后恢复。

- 页面错误条与表单错误增加 role=alert，屏幕阅读器立即播报。

- 打印页眉显示 rtflow、页面名称与打印时间。

- `Mount` 的描述可动态更新（sequence headers/metadata）；`MountHandle::description()`
  返回当前快照，旧的 `description` 字段保留为初始快照。

- HLS VOD playlist 的 segment URI 与 VOD 目录一致，`EXT-X-ENDLIST` 语义
  由持久化段保证；不再用滑动窗口冒充 VOD。

### Fixed

- LL-HLS：修复 hls.js 播放失败——H.264/H.265 TrackSpec 使用 SPS 尺寸（不再写 0x0 init）、限制滑动窗口、完成段后移除对应 part、`_HLS_*` 阻塞查询不再透传到媒体 URI、首个 playlist 等待媒体就绪。

- 修复 RTSP 拉流在缓存 SDP 或重启后常连模式不再重连：缓存注册沿用 always，重启使用新的取消令牌与代理状态，旧运行时不会覆盖新实例。

- 录制器识别代理 `streaming` 状态，拉流 mount 不再因为 `publisher_connected=false` 而跳过录制。

- 剪贴板 API 不可用或拒绝时回退 execCommand，局域网 HTTP 管理端也可复制。

- 增加启动失败兜底页，脚本初始化异常时显示错误与重新加载按钮，避免白屏。

- 移动端命令面板按钮不再被 `span` 隐藏规则清空，放大镜图标正常显示。

- 全局 `[hidden] { display:none !important }`，修复重置/重试/新事件按钮在无内容时仍显示的问题。

- 未知 hash 路由回退到概览并规范化为 `#/overview`。

- CSV 导出对以 = + - @ 开头的字符串加前缀，防止 Excel 公式注入。

- HTTP 路由匹配后解码请求路径，修复名称含 `/` 的路径无法保存（%2F 未解码）。

- 路径表单支持启用/停用，不再强制 enabled=true。

- 点播 HLS 默认生成 MPEG-TS（fMP4 不可用时回退），修复 Firefox MSE
  `bufferAppendError`；兼容 Edge/Chrome。

- HLS/VOD 转换跳过连续 Annex-B 起始码产生的空 NAL，避免 fMP4 样本写入 0 长度，
  修复 RTSP 录制点播 `bufferAppendError`/“不支持的视频格式”。

- 录制状态接口实时返回分段数与字节数（已落盘段 + 当前段），录制页面每 2 秒
  刷新，不再在录制期间始终显示 0。

- 断开直播流现在同时取消 mount 并关闭发布连接：RTMP/RTSP 会话监听 mount
  取消令牌，SRT 维护循环清理已取消 mount 的连接，不再只从列表移除。

- SRT MPEG-TS demux 按 ADTS 拆分音频帧、剥离 ADTS 头并从 ADTS 解析采样率/声道，
  修复 HLS 直播 AAC DTS 非单调与 48kHz 源被标成 44.1kHz。

- 录制从首个视频关键帧开始，HLS segmenter 在切段前提取 SPS/PPS，修复中途开始录制
  时 VOD init 的 avcC 为空、首段无法解码。

- VOD 目录在录制过程中持续刷新 `duration_seconds`，不再停留在首次扫描的短时长。

- RTMP chunk 解析器在 payload 未完整时提前提交 timestamp delta，TCP 分段会重复
  累加，导致音频时间戳/录像时长膨胀（10s 录成 14.5s）。改为整块到齐后再提交，
  并补充逐字节 feed 回归测试。

- 修复路由导航中局部变量遮蔽 `content()` 导致内容区不渲染的问题。

- 增加深/浅色 theme-color，移动端浏览器界面与主题匹配。

- 增加内联 SVG favicon（蓝底 R），无需额外静态资源。

- 增加打印样式，隐藏导航/工具栏/行操作并使用白底。

- 路径/代理/SRT 复制时自动避让已有名称（-copy、-copy-2…）。

- 路径/代理/SRT 复制表单增加名称/路径冲突提示。

- 系统页说明数据库备份范围与低峰执行建议。

- 命令面板列出可用分页命令（上一页/下一页）。

- 命令面板动态列出当前页排序字段，点击切换排序。

- 命令面板动态列出当前页面筛选按钮（全部/启用/停用等），可直接切换。

- 命令面板新增“清除当前筛选”，复用页面重置逻辑。

- 系统页新增 sqlite3 PRAGMA integrity_check 校验命令与复制。

- 点播批量刷新缓存提交期间按钮显示 spinner 并禁用。

- 直播批量断开提交期间禁用按钮并显示 spinner。

- 路径断开/删除按钮增加加载态并防重复。

- 密钥列表/详情吊销按钮增加加载态并防重复。

- SRT 列表与详情的启停/删除按钮增加加载态并防重复。

- 代理重启/探测按钮增加加载态并禁用防重复。

- 录制详情开始/停止按钮提交期间禁用并显示 spinner。

- SRT 详情支持“复制端点”，名称与 mount 预填 -copy。

- 代理详情支持“复制代理”，预填 `/path-copy` 并以 POST 创建。

- 路径详情支持“复制路径”，预填 `name-copy` 并以 POST 创建副本。

- 路径启停、录制开始/停止行内操作增加 spinner/禁用，防止重复提交。

- 密钥详情支持重新签发，预填原名称副本、角色、协议、路径与最大连接数。

- 视图导入限制文件大小 256 KB。

- 命令面板增加导入/导出视图；导入通过文件选择器，去重后合并。

- 系统页备份命令显示/复制带日期的文件名，避免覆盖。

- 构建特性徽标使用中文标签，悬停显示用途说明。

- 系统页数据库大小随在线流/运行时长一起刷新。

- 系统页每 15 秒同步在线流数量与运行时长，不重绘整页。

- SRT 表支持名称/远端/连接状态/流量排序，sort/dir 写入 hash。

- 系统页运行时长每 15 秒原地更新，离开页面清理定时器。

- 系统页安全区改为 4 项状态卡片（Cookie/CSRF/模式/传输），移动端单列。

- 320px 趋势面板标题、指标/窗口切换与速率分行，避免挤压换行。

- 视图导入增加名称去重与路由校验；播放器状态改为“正在播放”，引擎信息放入 title。

- 系统页控制台路径、HLS 前缀支持一键复制。

- 登录页增加“登录后按 ? 查看快捷键”提示。

- 移动端表格行操作改为 2×2 网格，路径行高由约 150px 降至 73px。

- 移除重复的 prefers-reduced-motion 规则。

- 用户菜单增加“键盘快捷键”入口。

- 用户菜单增加“保存当前视图”“管理视图”入口。

- 保存视图支持导入/导出 JSON（校验名称与 hash，去重后最多 12 个）。

- 修复管理视图嵌套模板导致 app.js 在浏览器中解析失败、界面空白的问题。

- 抽屉保存按钮提交期间显示加载 spinner 与 aria-busy，避免重复提交。

- 主题支持“跟随系统”，随 prefers-color-scheme 实时切换。

- 管理视图对话框点击名称直接打开对应筛选视图。

- 保存的视图支持上移/下移调整顺序。

- 保存的视图支持重命名，重名时拒绝并提示。

- 命令面板支持管理保存的视图：逐条删除或清空全部。

- 命令面板支持保存/恢复筛选视图（本地最多 12 个）。

- 数据表增加 sr-only caption，审计表补充 aria-label。

- 直播详情支持复制全部播放地址（每行一个）。

- 支持 prefers-reduced-motion，关闭过渡与循环动画。

- 全站链接、按钮、输入与可聚焦元素统一 focus-visible 焦点环。

- 网络断开/恢复提示；toast 最多同时保留 3 条。

- 审计筛选支持重置（清空搜索/动作/类型并回到第 1 页）。

- 重置筛选覆盖直播/代理/录制。

- 路径/密钥/SRT/点播在筛选生效时显示“重置”，一键清空搜索与状态筛选。

- 所有列表搜索框统一为 type=search、放大镜图标与主题化清除按钮。

- 新增 R 刷新当前页快捷键，快捷键帮助同步。

- 密钥支持有效/将过期/过期/吊销筛选并写入 hash 的 state 参数。

- 路径支持全部/启用/停用筛选并写入 hash 的 state 参数。

- SRT 支持全部/已连接/未连接筛选并写入 hash 的 conn 参数。

- 修复 SRT 列表启停按钮引用未定义变量导致无法切换的问题。

- 点播支持全部/已缓存/未缓存筛选，并写入 hash 的 cache 参数。

- 系统页 RTSP/RTMP 基地址改为单行完整显示 + 图标复制，浅色主题同步验证。

- 录制页与侧栏计数在页面隐藏时暂停轮询，返回时刷新计数。

- 直播与点播支持导出当前视图 CSV，Ctrl+E 覆盖全部列表页。

- Ctrl+E 统一导出当前视图，命令面板与快捷键帮助同步。

- 录制/代理/SRT 支持按当前筛选导出 CSV。

- 点播封面按资源 ID 生成不同色相的渐变与高光，提升库内辨识度。

- 侧栏品牌返回概览，顶栏运行状态进入系统页。

- 用户菜单增加 menu/menuitem 语义，打开聚焦首项，Esc 关闭并归还焦点。

- 路径/密钥 CSV 时间固定为 ISO 8601，不受界面相对时间偏好影响。

- 路径与密钥支持按当前筛选导出 CSV（密钥不含 secret）。

- 新增 `?` 快捷键帮助与 `/` 聚焦搜索，命令面板提供入口。

- 桌面侧栏支持收起/展开并持久化，移动端不受影响。

- 推流密钥详情抽屉：角色/协议/路径/最大连接/创建/过期，可复制 Key ID 或吊销。

- 代理详情打开期间每 2 秒刷新状态、重试、流量与错误。

- 路径列表增加停用/启用快捷操作。

- 系统页 RTSP/RTMP 基地址支持一键复制。

- 表单字段自动生成唯一 id 并与 label 关联，提升可访问性与点击聚焦。

- 概览趋势图支持 2/5/15 分钟窗口切换，坐标轴标签同步。

- 审计/录制/点播/路径/密钥/代理的筛选空状态使用对应资源图示。

- 点播多选支持复制所选播放地址（每行一个）。

- 趋势图增加时间轴，空状态使用直播/点播/路径/密钥/代理/SRT/录制对应图标。

- SRT 详情打开期间每 2 秒刷新连接状态、已传输流量与错误。

- 代理详情新增“查看直播”，跳转到 Mount 的直播筛选。

- 管理 API 增加 20 秒超时与明确网络错误提示，避免页面无限加载。

- 系统页展示 RTSP/RTMP 公共基地址。

- 播放器致命错误显示“重试”按钮，重新创建 hls.js 实例。

- 关闭播放器时销毁 hls.js、清空 video src，避免后台继续拉流。

- 路径详情新增 RTSP 访问地址，系统 API 暴露 public_rtsp。

- 直播详情新增 RTSP 播放地址（来自 public_rtsp），可直接复制到 VLC。

- 移动端录制目录使用自动换行，避免长路径横向溢出。

- 录制详情可复制录制目录，代理详情可复制全部上游地址。

- 登录密码支持显示/隐藏切换，带 aria-label 与焦点保持。

- 排序表头同步 aria-sort，toast 增加 role=status/aria-live。

- 点播/录制空状态提供跳转到录制或路径配置的入口。

- SRT 空状态可直接打开对应推/拉流新建抽屉。

- 路径/密钥/代理空状态提供直达新建抽屉的入口。

- 概览快捷操作可直接打开新建路径/密钥/代理抽屉，减少一次点击。

- 命令面板即时打开，静态命令先可用，流/路径/点播资源异步补全且不打断输入。

- 密钥与录制的搜索/状态/排序写入 hash。

- SRT 的推拉流 tab/搜索与点播的搜索/排序写入 hash。

- 路径与代理的搜索/状态/排序写入 hash，刷新或分享保持视图。

- 直播搜索、状态筛选与列排序写入 hash，刷新/分享保持视图。

- 审计搜索/类型/变更筛选/页码写入 hash，刷新与分享可保持视图。

- 审计日志支持按事件类型（路径/密钥/代理/SRT/录制/认证）筛选，并与搜索/变更筛选组合。

- 审计日志动作增加类别色点，便于快速区分认证/配置/流控制事件。

- 推流密钥状态区分有效/即将过期/已过期/已吊销，并修正有效数量统计。

- 移动端侧栏增加遮罩、Esc 关闭、背景滚动锁定与 aria-expanded 状态。

- 代理/ SRT/录制工具栏增加 streaming/已连接/录制中汇总。

- 直播/点播/路径/密钥工具栏增加总数与关键状态汇总。

- SRT 详情支持复制远端地址与跳转到对应 Mount 直播筛选。

- 概览与直播页显示“更新于 HH:mm:ss”，便于判断数据新鲜度。

- 直播流表格支持流名/状态/订阅/帧数列排序。

- 录制详情打开期间每 2 秒刷新分段与写入量，结束后可重新开始。

- 移动端直播表保留状态列，行操作收敛为 HLS/断开，详情通过流名进入。

- 确认对话框限制 Tab 焦点、默认聚焦“取消”并可靠清理 Esc 监听。

- 点播页每 10 秒原地刷新缓存状态，播放/刷新后徽标自动更新。

- 点播支持最新录制/时长/已缓存优先排序；浏览器标题随路由更新。

- 系统页支持复制/下载 TOML 配置，并可复制数据库备份命令。

- 登录提交增加“登录中…”加载态与旋转指示；异常 KPI 首次出现时带轻量入场高亮。

- 点播列表与详情展示生成缓存状态和占用大小，便于判断是否可直接播放。

- 命令面板按页面、直播流、路径、点播、操作分组展示，资源结果更易扫读。

- 命令面板接入在线流、路径与点播资源，支持直接跳转到对应筛选视图。

- 审计日志翻页浏览时自动刷新只累计“新事件”提示，避免列表跳动；点击后回到最新页。

- 登录页改为分栏品牌视图（移动端单卡），补充协议、可观测与安全说明。

- 概览趋势图支持“接收帧速率 / 订阅连接”切换，并为常量指标保留 Y 轴余量。

- 概览“需要关注”KPI 在存在异常时高亮，点播详情可直接跳到对应录制筛选。

- 点播详情抽屉展示时长/录制时间/格式/资源 ID，复制地址改为绝对 URL。

- 录制任务详情抽屉：目录、开始时间、分段、写入量、错误，并支持停止/开始与跳转点播。

- 顶栏用户菜单集中提供主题、表格密度、时间显示与退出登录，减少顶栏图标噪音。

- 直播流详情在打开期间每 3 秒刷新状态、订阅与帧/RTP 指标。

- 直播流页面支持 5 秒原地自动刷新（可关闭），保留筛选、多选与详情操作。

- 概览支持原地自动刷新（8 秒，可关闭），仅更新指标与面板，不整页重绘。

- 审计日志支持按当前筛选导出 CSV，便于离线排障与合规留档。

- 命令面板新增绝对/相对时间切换，所有表格与详情的时间显示统一生效。

- 审计日志支持事件详情抽屉，展示结构化字段与原始 JSON，并可跳转关联资源。

- 管理台支持舒适/紧凑表格密度切换，并持久化到 localStorage。

- 概览增加最近变更卡片，异常项可直接跳转到对应代理/SRT/录制筛选；活跃流可跳转直播详情。

- 路径与推流密钥页支持本地搜索、列排序；密钥新增复制 Key ID，避免输入时整页刷新。

- 路径详情抽屉展示策略/协议/地址，并可跳转到关联直播、点播与录制筛选。

- 点播页改为渐变封面卡片，增加时长/录制时间与 HLS 标识，搜索不再整页刷新。

- 点播支持多选、全选与批量刷新生成缓存。

- RTSP 代理与 SRT 页改为本地筛选/搜索，代理增加排序，SRT 切页不刷新。

- 代理详情抽屉与录制到点播的直达入口。

- 录制页增加搜索/状态筛选/排序，自动刷新保持筛选与滚动区域。

- 审计日志增加分页、自动刷新开关与固定高度表体，避免长列表把分页器推离视口。

- 直播流表格支持多选、全选与批量断开，并在筛选时保留选择。

- 直播流页面增加本地即时筛选、流详情抽屉（轨道、RTP、播放地址、操作），避免
  输入搜索时整页重绘。

- 管理台新增 `Ctrl+K` 命令面板、表单未保存确认与焦点约束；移动端顶栏/KPI/表格
  进一步适配。

- 管理控制台重构：分组侧栏、hash 路由、独立业务页面、抽屉表单、搜索/筛选、
  状态与异常聚合、只读服务配置页、深浅主题切换；前端拆分为原生 ES modules，
  无构建链依赖。

- 仓库重构为 Cargo workspace 多 crate 布局：根 `Cargo.toml` 只保留 workspace
  配置，源码迁入 `crates/<name>/src/`；`tests/`、`examples/`、`benches/` 随之
  迁入 `crates/rtflow/`，`support/` 变为 `crates/rtflow-testkit`。

- 对外 API 路径保持不变：`rtflow` 仍是唯一门面 crate，`rtflow::server`、
  `rtflow::client`、`rtflow::hls`、`rtflow::mount`、`rtflow::media` 等全部
  re-export；分层改由 Cargo 依赖图强制。

- 新增 `docs/architecture/crates.md`；分层/树形/示例/发布脚本与 CI 改为
  workspace 口径。

- SRT TSBPD 时间基重复扣除握手时间戳，导致数据包到达即被判过期：抖动缓冲
  和 ARQ 实际失效。修正后丢包可经 NAK/重传恢复（10% 丢包下 0 跳过）。

- `auth.token_secrets` 少于 32 字节时给出明确配置错误，避免启动期
  "resource limit exceeded: Digest nonce secret"。

- HLS 直播改为 MPEG-TS（`transmux::StreamingTsHlsSegmenter`）：按关键帧
  切段、每段自带 PAT/PMT、跨段 continuity counter，Firefox/Edge 的
  hls.js 均可持续播放；VOD/静态 HLS 仍使用 fMP4。

- HLS live 不再自动启动 segmenter；由首个 playlist 请求启动，修复长推流
  只产出首段、播放器缓冲停在 1.88s 的问题。

- TS 分段为每个 sample 写入稳定 duration：此前 duration 全为 0，所有 PES
  使用同一 PTS/DTS，播放器只显示首帧（1 fps）；现在视频按码流帧率
  （默认 30 fps）、AAC 按 1024 sample 计算 duration，不再依赖 RTMP 端
  被放大的时间戳。

- 管理台 HLS 播放移除会重置 currentTime 的 seek/nudge，交给 hls.js 正常
  live sync；RTMP fmt3 用显式 in_message 标记，避免续包重复累计时间戳。

- 参照 SRS/MediaMTX 审核 live/VOD：补 TS discontinuity sequence、清理
  VOD 临时目录、拒绝 `.`/`..` VOD id、处理 RTMP fmt3 extended timestamp；
  详细对照见 `docs/audits/2026-11-live-vod-srs-mediamtx.md`。

- H.265 live TS、enhanced-RTMP H.264/VP9/AV1、VOD fingerprint/HEAD/suffix Range。

- `live_vod_gateway` 新增 `--hls-segments`（默认 7）和
  `--hls-segment-seconds`（默认 1）。

- HLS live 输出 `EXT-X-PROGRAM-DATE-TIME`（UTC 毫秒，按 segmenter
  启动时间锚定）。

- RTMP 发布端连续丢帧 90 次后主动断开，避免慢订阅者拖垮 mount 队列。

- HLS live 支持 LL-HLS blocking playlist reload：`_HLS_msn` 等待目标
  media sequence，playlist 输出 `CAN-BLOCK-RELOAD=YES`（尚无 parts）。

- HLS live segment/init 支持 HEAD 与 Range（含 suffix `bytes=-N`）。

- 新增 `/llhls/{mount}/index.m3u8` LL-HLS 端点：CMAF parts、PART-INF、
  PRELOAD-HINT、200ms part target；与经典 TS HLS 并存。

- 管理台直播列表增加 “LL” 按钮，播放 LL-HLS；API `ll_hls_url`。

- RTMP 视频帧统一转为 Annex-B 后进入数据面，HLS/RTSP 可正确消费；
  RTMP 拉流输出时再转回 AVCC。修复 HLS 直播出现
  `missing picture` / `data partitioning` / hls.js `internalException`。

- HLS 新 segmenter 首帧来自 startup cache 时不再被去重逻辑跳过，
  SPS/PPS + 首个 IDR 能进入 init/segment。

- HLS 视频不再在 2×target duration 处硬切；没有 IDR 时等待下一个
  关键帧，避免 segment 从 P 帧开始导致 `Missing reference picture`。

- RTMP sequence header 生成 H.264 `fmtp`（sprop-parameter-sets），HLS
  init segment 立即携带 avcC；修复 Edge 中 `resetInitSegment` 抛
  `Cannot read properties of undefined (reading 'toString')`。

- HLS init/segment 改为 `no-store`，live playlist 内嵌 URI 带每次
  启动唯一的 `?v=` 令牌，避免浏览器磁盘缓存复用旧 init。

- HLS segmenter 在首个视频 IDR 前丢弃音频，segment 不再从音频 PTS
  开始；60 fps 短分段起播不再等待/卡顿。示例 live 窗口增至 30 段，
  hls.js 使用 3 个目标时长同步和 30 秒缓冲，给多标签页/后台节流留出
  足够回看窗口。

- HLS live 每 mount 严格单 segmenter 所有权；worker 退出只清自己的
  ring，避免两个 sequence 计数器交叉写入产生 114/115/116/115。

- HLS ring 保留 3× playlist 窗口（默认 30 段 playlist / 90 段历史），
  多标签页或后台节流导致晚到的 segment 请求仍能命中，不再反复 404
  重试同一序号。

- 管理台 hls.js 升级到 1.6.15；Firefox 在 MSE 首帧到达前 play() 失败
  时于 MANIFEST_PARSED/LEVEL_LOADED/BUFFER_APPENDED 重试，并 seek 到
  首个 buffered 区间，避免长时间停在 0 秒。

- 回退“发布后主动启动 segmenter”的实验：它会在长推流时只产出一个
  segment 并让播放器缓冲停在首段。HLS live 改为首个 playlist 请求时
  启动，确保分段持续增长。

- segment sequence 跨 segmenter 重启保持单调；SegmentRing 拒绝
  非递增序列，playlist 不会再回退。

- HLS live playlist 使用相对 URI，并在首个 segment 就绪前最多等待
  3 秒；harness/hls.js 不再因空 playlist 判为 fatal。

- 管理台播放器在 Chromium/Edge 上优先使用 hls.js，而不是信任
  `canPlayType("application/vnd.apple.mpegurl")` 的原生 HLS 分支；
  Firefox 正常而 Edge 黑屏的问题由此修复。

## [0.3.0] — 2026-11（布局与可靠性基线）

### Changed

- 模块布局：`src/` 目录与模块路径一一对应，移除全部 `#[path]`；`protocols/`
  收纳协议适配器，`rtsp/` 成为真实模块，`pipeline/` 提升为顶层。
- 依赖分层：模块依赖图无环（SCC=0），`scripts/check-layering.py` 强制；
  低层不再反向依赖 `server`/`metrics`/`proxy`。
- 公共路径规范化并保留弃用门面：`protocol`→`rtsp`、`proxy`→
  `mount::{upstream,continuity}`、`protocol_trait`→`gateway::protocol`、
  `media_pipeline`→`pipeline`+`rtp`、`server::{Mount*}`→`mount`。
- `MetricsRegistry`/`Demuxer`/`VodSource`/SDP 值类型下沉到更底层模块，
  旧路径经再导出保持可用。
- feature 语义修正：`dash` 依赖 `hls`、`webrtc` 依赖 `http`、`hmac`
  改为非可选依赖；19 个 feature 均可独立构建。
- 大文件拆分：`mount`、`metrics`、`client`、`rtp::payload`、`hls::segmenter`、
  `http_flv::mux`、`rtmp::session`、`server::{session,mod,tasks}`、`pipeline`、
  `srt`、`rtsp::auth`、`file::{mpeg_ts,raw}`、`storage::recording` 均拆为子模块；
  所有 `src/*.rs` 均 ≤600 行（最大 587），SETUP/PLAY/ANNOUNCE 已从连接循环抽取。
- 测试与示例分组：`tests/<area>/main.rs`（8 个测试二进制）、
  `examples/{server,client,protocols,gateway,embedded}/` + 显式 `[[example]]`；
  共享线束迁移到不发布的 `support/rtflow-testkit`。
- 文档重组为 `docs/{architecture,guides,audits,roadmap,archive}`，新增 ADR
  0001–0004 与 0.2→0.3 迁移指南；`tools/` 合并进 `scripts/`。

### Added

- RTSP：`rtcp-mux`（UDP 单端口/TCP 单 channel）、SDP 多 PT/`a=framerate`/
  IPv6 `c=`、绝对 `Content-Base`、`Proxy-Require` 551、随机 128-bit 会话 ID、
  `SET_PARAMETER`、PLAY `Scale/Speed` 551、客户端 3xx REDIRECT 跟随。
- 码流：VP8/VP9 SDP 往返、MP3（MPA）与 G.726 16/24/32/40 的 RTP/SDP 支持。
- RTSP 组播（`multicast`）与 SRTP（`srtp`，RTP/SAVP + a=crypto，UDP/TCP/
  组播）；两者不再属于默认 `full`，需显式启用。
- Transport `destination`/`source`/`mode` 解析与回显；SDP `a=sendonly/recvonly`、
  `a=ptime`、`a=rtcp:`、`b=AS`；AV1/JPEG/H.263/MPEG-4 Part 2 RTP/SDP。
- `test-source` feature 与 `rtflow::source::SyntheticSource`（库内实时测试源，
  覆盖全部 codec）。
- `ServerConfig::{udp_recv_buffer, embedded}` 与
  `StartupCacheConfig.max_bytes_total`（嵌入式 256 KiB UDP 缓冲、512 KiB
  启动缓存预设）；`RtpPacket::encode_into` 复用发送缓冲。
- `rtflow::prelude`。
- `scripts/{check-layering.py,check-tree.py,check-docs-paths.sh}` 布局护栏与
  CI `layout` job；CI 增加 cargo-hack 全 feature 矩阵、cargo-deny、
  cargo-semver-checks、release workflow 与 dependabot。
- `LICENSE-MIT`、`LICENSE-APACHE`（此前只有 SPDX 声明）、CHANGELOG、
  CONTRIBUTING、SECURITY、`deny.toml`。

### Fixed

- SRT TSBPD 时间基重复扣除握手时间戳，导致数据包到达即被判过期：抖动缓冲
  和 ARQ 实际失效。修正后丢包可经 NAK/重传恢复（10% 丢包下 0 跳过）。
- `auth.token_secrets` 少于 32 字节时给出明确配置错误，避免启动期
  "resource limit exceeded: Digest nonce secret"。

- RTSP：`Content-Base` 非绝对 URI、`Proxy-Require` 未处理、SDP track 无上限、
  客户端 interleaved RTCP 写无超时、服务端 UDP 接收多一次拷贝。
- RTSP client keep-alive 失败无退避（审计 R23）、控制面与媒体串行
  （RT-7/RT-8）、jitter 轮询（RT-17）。
- no-default 与单 feature 构建此前无法编译（`hmac` 可选、gateway/mount
  未按 feature 门控、`dash`/`webrtc` 缺依赖）。
- fuzz crate 依赖名与包名不一致导致目标无法编译。

- RTSP 客户端补齐 OPTIONS 能力发现、PLAY `Range/Scale/Speed`、PAUSE `Range`、
  `SET_PARAMETER`/`GET_PARAMETER`、interleaved 控制面 Digest 重试与
  `ClientOptions::low_memory()` 预设；新增 32 路并发客户端测试。
- RTSP 客户端发布：`RtspClient::publish` / `PublisherSession::push`（ANNOUNCE/SETUP/RECORD、UDP、多轨、保活、TEARDOWN）。
- RTSP 客户端发布支持 TCP interleaved；输出队列增加字节上限
  (`ClientOptions::max_output_bytes`，低内存预设 2 MiB)。
- RTSP 客户端消费 PLAY `RTP-Info`：seq 预置 jitter buffer，rtptime 锚定非零 NPT 范围的 PTS；新增解析/单测。
- RTSP 客户端支持 `Require`/`Proxy-Require`，并处理 server-initiated `REDIRECT`（回 200、上抛 `Error::Redirect` / `ClientEvent::Redirect`）。
- RTSP 发布客户端支持 SRTP（UDP/interleaved）；新增接收路径 p50/p99 延迟冒烟测试。
- RTSP 发布端周期性 RTCP SR（UDP/interleaved，SRTP 时 SRTCP 保护）。
- 发布端 RTCP SR 增加线级测试（RTP/SR 分别到达协商的 server_port）。
- RTSP 客户端连接建立阶段自动跟随 server-initiated REDIRECT（同源；跨源需显式开启）。
- REDIRECT 在 `connect_reconnecting` 中自动切换目标；551 解析为带 token 的 `Error::RtspUnsupported`。
- RTSP 客户端完成 RTSP 1.0 方法面与连接行为审计（OPTIONS/DESCRIBE/ANNOUNCE/SETUP/PLAY/PAUSE/RECORD/TEARDOWN/GET_PARAMETER/SET_PARAMETER、REDIRECT、Require、RTP-Info、Range/Scale/Speed、认证/TLS/SRTP/组播、并发与低内存基线）。
- RTCP 完整包型：APP、RTPFB/PSFB（NACK/PLI/FIR/REMB）、XR；新增反馈计数 `FeedbackSnapshot`。
- RTCP `RtcpInterval`（带宽/成员数/随机化）与 `RtcpSession::bye` compound 构造。
- RTCP 反馈动作：PLI/FIR/NACK 触发本地源关键帧请求；SSRC collision 检测、reduced-size compound、XR RRTR/DLRR。
- RTSP 服务端新增 `TimelineMode`（Relative/ServerUptime/Unix/Absolute），可选择摄像机风格的绝对 NPT 进度。
- 绝对 NPT 模式的发送端 RTCP SR NTP 与 Range/RTP-Info 使用同一时间轴。
- 安全修复：SRTP 发送 ROC 滚动与序号回绕、SRTCP replay/index、SAVP SDP、interleaved/UDP/组播 SRTCP 路径、RTCP BYE；SRTP 扩展/填充边界校验。
- 架构修复：`RtspServer::bind_with` 共享 Gateway registry；server 统一走 `MountRegistry::register_with`，`MountOptions`（queue/cache/timeline/cancel）生效；rtcp-mux 使用配置的 UDP receive buffer。
- 稳定性：RTSP 写超时、WS 写超时/帧上限、RTMP writer 退出唤醒、HTTP accept 退避、HLS ring 无 panic/样本上限、`InterleavedFrame::encode` 返回 Result、`SdpCrypto` Debug 脱敏。
- 低延迟/内存：客户端媒体队列改为字节+条目双上限、满时丢最旧帧（覆盖重连会话）；SSRC/CNAME 按会话随机/唯一；静默失败（packetize/SRTP/录制/发布 keepalive）改为计数与日志；重复 SETUP 拒绝、PLAY 播放中允许重新 PLAY、组播轨计入上限、代理 SDP 去除上游 a=rtcp。
- 性能：UDP 收包改为精确长度拷贝（避免 64 KiB 残留缓冲）、UDP SNDBUF 1 MiB、interleaved 按帧批量写、RTP 统计按帧汇总；RTMP 重组总预算 32 MiB、HLS 段样本硬上限。
- API/文档：0.3.0 版本对齐；`MediaDescription::new`；`ServerConfig`/`MountOptions` non_exhaustive；`prelude` 补全；`PushResult::Dropped`；README 可编译示例；CI 增加 experimental 测试；矩阵计数更新。
- API 可诊断性：`ClientOptions`/`ServerConfig`/`MountOptions` 增加脱敏 Debug；`MediaDescription::new`；header 大小写不敏感访问。
- Proxy 订阅者 watcher：HLS/HTTP-FLV 等非 RTSP 订阅也能触发按需上游；删除未使用的 `TrackKey`；新增 SRTP fuzz target 与 CI protocol clippy。
- 性能：客户端 RTCP 质量统计改用 std Mutex（移除每包 await），jitter earliest deadline 缓存避免每包/每定时 O(n) 扫描。
- 生命周期：`MountRegistry::cancel_all` 在 server/gateway 关闭时取消并清空 mount；Gateway 实现 Drop 取消协议任务；mount 路径统一由 registry 校验并返回 `InvalidConfig`。
- UDP 发送端支持 RFC 4585 NACK 重传缓存（512 包，仅明文 RTP；SRTP 仍走关键帧请求），PLI/FIR/NACK 触发本地源关键帧。
- RTCP `RtcpSession::with_interval` 接入动态 bandwidth interval；mount 单帧字节上限生效（超限计 dropped，不进入缓存/广播）；新增 PlaySession/RecordSession 别名。
- 路线图/发布：SRTP 接收/发布与精确收包状态更新；crate 包排除依赖未发布 testkit 的 examples；CI semver 说明。
- NACK 缓存在 SRTP 会话同样启用：重传原始受保护字节/索引，不再限制为明文 RTP。
- VOD 自然播放结束：广播样本排空后通知连接并关闭 RTSP 会话（RTSP 无 EOS 方法）。
- UDP 发送快路径：socket 可写时直接用 `try_send_to`，仅 WouldBlock 回退异步 send，减少每包 task 唤醒；NACK 重传同样使用。
- MountRegistry 以 `MountId` 为键（`paths()` 返回 `Vec<MountId>`），路径字符串仅保留在 URI/展示边界。
- 会话类型主名称改为 `PlaySession`/`RecordSession`/`ReconnectingPlaySession`，旧名保留为类型别名。
- 客户端重连/keepalive 抖动改为进程内原子 PRNG 的独立采样，避免多个客户端按 attempt 同步重连。
- RTMP chunk stream 数上限 4096，避免仅发头部造成每连接状态膨胀；新增回归测试。
- Proxy 上游重试抖动改为每次独立随机采样，避免多个 proxy mount 同步重连。
- `MountHandle.path` 改为 `MountId`，`path()` 仍返回 `&str`；RTMP/HLS/HTTP 边界显式转换。
- `MountRegistry::snapshots` 返回 `MountId`，metrics 只在展示边界转字符串。
- `ServerConfig::rtcp_report_interval` 可配置（默认 5s），UDP/interleaved/组播发送端统一使用；0 值在 validate 拒绝。
- interleaved 发送端加入 512 包 NACK 缓存；RTCP NACK 经 mount 反馈通道重传（含 SRTP），不再只请求关键帧。
- UDP/interleaved 共用 `RetransmitCache`，消除两份 512 包缓存实现；测试同步。
- `MountRegistry::paths()`/`snapshots()` 按路径稳定排序，metrics/挂载列表输出可复现。
- 新增 interleaved NACK 转发单测（PID+BLP 展开）。
- `RtspServer::bind_with` 为 Gateway 预注册的 proxy mount 启动订阅者 watcher，HLS/HTTP-FLV 在 server 绑定前注册也能按需拉流。
- 新增 RtcpSession 动态 interval 回归测试（首次固定间隔后按 RtcpInterval 计算）。
- `ClientOptions::rtcp_report_interval`（默认 5s）统一 interleaved/组播 RR tick 与 UDP 质量报告会话。
- 新增 ClientOptions::rtcp_report_interval 零值校验测试。
