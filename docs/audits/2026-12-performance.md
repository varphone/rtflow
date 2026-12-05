# 运行时性能与实时性审查（2026-12）

- 审查日期：2026-12
- 对象：`master` 0.4.0 之后的实现（RTSP/RTP/SRTP、mount 广播、pipeline、HTTP-FLV/WS-FLV/HLS/DASH/WHEP、RTMP/SRT）
- 方法：只读静态审查（6 路子代理分域 + 主代理逐条回读复核，含 `bytes` 1.12 源码语义验证），随后按结论实施高收益低风险项；每项以新增分配预算断言与单元测试锁定。
- 结论：架构方向正确（`Bytes`/`Arc` 零拷贝、有界队列、事件驱动 jitter、`sendmmsg`、`TCP_NODELAY` 均已具备）。真正的浪费集中在三处：**每包一次缓冲重分配**、**每订阅者重复做同一份封装**、**每写一次的锁/定时器/全局原子**。本轮修复了其中可安全落地的大部分，并纠正了审查初稿中的两处误判（见 §4）。

## 1. 实测分配预算（`cargo test -p rtflow --test alloc -- --nocapture`）

| 场景 | 修复前 | 修复后 | 说明 |
|---|---|---|---|
| H.264 I 帧 150 KB（约 127 分片）packetize | 未测（初稿误估 ≥109 次） | **5.00 次/帧** | 实测不随分片数增长（见 §4） |
| H.264 P 帧 20 KB（17 分片）packetize | 0.29 次/包 | 0.29 次/包 | 同上，帧级常数（本轮未改 packetizer） |
| UDP/interleaved 发送 26 包整帧 | 约 1 次/包（≈27 次/帧） | **2.00 次/帧** | `WireFrame` 整帧 arena + 容量保留 |
| HTTP-FLV 60 KB 帧，1 订阅者 | 每帧 ≥3 次 + 全帧 3~4 遍扫描 | **0.00 次/帧** | tag 缓冲复用 + 单遍分类/转换 |
| HTTP-FLV 60 KB 帧，2 订阅者（共享 mount） | 线性翻倍（各自转换） | **0.00 次/帧** | AVCC 负载按 `Arc` 身份在 mount 内共享 |
| SRTP protect（1200 B） | 约 4 次/包 | **2.00 次/包** | 输出缓冲原地加密 + 分段 HMAC |
| SRTP unprotect（1200 B） | 约 6 次/包（乱序时更多） | **1.00 次/包** | 不复制整包做认证，ROC 候选无分配 |
| depacketizer 60 KB AU（51 分片） | 每 AU 两遍整帧拷贝 | **3.00 次/AU** | AU 缓冲 + 偏移 `Arc` + 返回 Vec；拷贝降为一遍 |

> 断言位于 `crates/rtflow/tests/alloc/main.rs`，阈值带余量，回归即失败。

### 1.1 criterion 基线（`[profile.bench] opt-level=3`，本机 x86_64）

| bench | 结果 | 说明 |
|---|---|---|
| `rtp_packetize_1200` | 1.13 µs | 单包音频/小视频帧 |
| `rtp_packetize_15000` | 13.3 µs | 约 13 分片 |
| `rtp_packetize_150000` | 133 µs | 约 127 分片，线性于帧长 |
| `rtp_wire_frame_26_packets` | 720 ns | 26 包整帧 arena + 切片 |
| `rtp_encode_into_26_packets` | 280 ns | 仅编码，不含 arena |
| `flv_encode_cached_1200` | 55.5 ns | 共享 AVCC 负载（1.2 KB） |
| `flv_encode_cached_60000` | 699 ns | 共享 AVCC 负载（60 KB） |
| `flv_encode_uncached_60000` | 102.6 µs | 每订阅者自行转换（旧行为） |
| `mount_fanout_1` | 112 ns | 1 次 publish + 1 次 try_recv |
| `mount_fanout_8` | 222 ns | 约 16 ns/订阅者/帧 |
| `mount_fanout_32` | 621 ns | 同上，线性 |
| `srtp_protect`（200 B 载荷） | 377 ns | 原地加密，每包 2 次分配 |
| `srtp_protect_unprotect` | 741 ns | 保护 + 认证 + 解密 + 重放检查 |
| `depacketize_h264_fu_150k` | 5.90 µs | 150 KB AU / 127 分片重组（单拷贝） |
| `depacketize_h264_single_nal_1k` | 108 ns | 单 NAL AU，含偏移表 |
| `rtmp_play_tag_60k` | 28.9 µs | 60 KB 帧的 tag + chunk（含 Annex-B→AVCC 转换；缓存后仅第 1 个播放者付这份转换） |

共享 AVCC 负载的对比最有说服力：60 KB 关键帧的 Annex-B→AVCC 转换约 100 µs，
旧实现由每个订阅者各做一次；共享后每多一个订阅者只剩 16 字节 tag 头加一次 payload
拷贝（纯内存拷贝约 4 µs），转换只在 mount 内做一次。

## 2. 本轮已落地

### 实时性（正确性与延迟）

1. **FrameBus 丢唤醒**（`rtflow-mount/src/frame_bus.rs`）：`Notify::notified()` 首次 poll 才注册，而 `send` 用 `notify_waiters`（不存 permit），唤醒落在「状态检查」与「await」之间即丢失。改为 `tokio::pin!` + `Notified::enable()` 后查状态；新增 5000 轮竞争单测。
2. **WS-FLV 短写丢数据**（`rtflow-http-flv/src/ws.rs`）：`AsyncWriteExt::write_vectored` 只做一次 poll，返回值被忽略，慢客户端下尾帧被丢弃、WS 帧流错位。改为推进 iovec 直到整帧写完（tokio 无 `write_all_vectored`），并用 `interval` 取代每帧新建的 200 ms `sleep`；新增 1 字节/次的 TrickleWriter 回归测试。
3. **RTSP 写超时**（`rtflow-rtsp-server/src/timed_writer.rs`、`tasks/mod.rs`）：每次写 `Box::pin(sleep(10s))`（一次堆分配 + 一次 timer 注册），外层再套一层 `timeout`。改为每条连接复用一个 `Sleep`（`reset` 复用、空闲推到 1 h），删除外层重复超时。

### 吞吐与 CPU

4. **RTP 发送整帧 arena**（`rtflow-rtp/src/wire.rs` 新增 `WireFrame`；`tasks/udp.rs`、`tasks/interleaved.rs`）：原实现每包 `BytesMut::new + split().freeze()`，split 后缓冲已共享、尾部容量耗尽即重分配。改为整帧一个 arena、按范围切 `Bytes`，容量跨帧保留。
5. **`sendmmsg` 就绪化**（`rtflow-runtime/src/udp_batch.rs`）：原来 `WouldBlock` 直接返回错误，调用方退化为逐包 `send_to().await`（IDR 突发时正是发送缓冲写满的时刻）。改为 EAGAIN 时 `socket.writable().await` 后重试剩余包。
6. **HTTP-FLV 共享 AVCC 负载**（`rtflow-mount/src/derived.rs` 新增 `DerivedPayloadCache`；`mux/avcc.rs`、`mux/mod.rs`、`handler.rs`、`ws.rs`）：Annex-B→AVCC 与时间无关，按 `Arc<AccessUnit>` 身份在 mount 内每帧只算一次；单遍「分类→尺寸→转换」，去掉重复全帧扫描。缓存键用 `Arc::ptr_eq`，不会因指针复用读到旧负载；容量 2 帧。
7. **出口码率记账批量化**（`rtflow-security/src/guard.rs`、`rtflow-rtsp-server/src/timed_writer.rs`、`rtflow-http/src/response.rs`）：`note_egress` 原来每次写都取 `RwLock<GuardConfig>` 读锁（按值拷贝 88 B）并做一次全进程原子加。改为 `disabled: AtomicBool` 快路径 + 每条连接每 64 KiB 汇总一次；`egress_total` 按 cache line 对齐。
8. **NACK 重传缓存 O(1)**（`rtflow-rtsp-server/src/tasks/mod.rs`）：`VecDeque` 线性扫描（每个请求序号最多 512 次比较）改为 `seq & mask` 定长环，字节预算按「最旧槽位」回收；`insert` 直接接收已解析的 `RtpPacket`，不再对刚编码的包重新 `parse`。


### 第二轮（数据面与可用性）

9. **SRTP/SRTCP 原地加解密**（`rtflow-srtp/src/{cipher,auth,lib,srtcp}.rs`）：`Aes128Cm::apply` 改为栈上 16 字节块逐块 XOR（原来每包生成等长 `keystream` Vec）；认证新增 `tag_parts`/`verify_parts`，ROC 候选校验不再为每个候选复制整包；protect/unprotect 直接在输出缓冲内加密。每包分配 protect 4→2、unprotect 6→1。
10. **JitterBuffer 环形窗口**（`rtflow-rtp/src/jitter.rs`）：`BTreeMap` 每包一次节点分配/释放、释放最早包时 O(n log n) 重扫，改为 `sequence & mask` 定长环 + 计数，`refresh_earliest` 只在真正释放最早包时线性扫 128 槽。行为由现有 3 个用例（重排/去重/回绕/超时释放）锁定。
11. **组播与 SRT 收包缓冲**（`rtflow-multicast/src/lib.rs`、`rtflow-srt/src/server.rs`）：组播 socket 与 SRT 服务端此前用内核默认 `SO_RCVBUF`（约 208 KiB，20 Mbit/s 下不到 80 ms），IDR 突发直接丢包。现分别按 4 MiB 接收 / 1 MiB（组播）、4 MiB 发送 / `SrtConfig::recv_buffer_size`（SRT）设置；`SrtConfig::recv_buffer_size` 此前无任何读者。
12. **录制目录扫描移出运行时**（`rtflow-server/src/server.rs`）：每 2 s 的 `VodCatalog::refresh`（递归目录 + 逐段 `open`）与每小时 `prune` 原在 tokio worker 上同步执行，大目录会卡住数据面；改 `spawn_blocking`。
13. **小项**：`MountId: Borrow<str>`（注册表按路径查找不再为每次请求分配 `Arc<str>`）、`ElementOutput` 的 `One` 输出不再 `vec![unit]`（管线每帧每元素少一次分配）、SDES CNAME 的 `HOSTNAME` 读取改为进程内 `OnceLock`。
14. **构建**：`[profile.release.package.rtflow-{rtp,srtp,rtcp}] opt-level = 3`，其余保持 `s`；体积代价见 §3。


### 第三轮（边缘协议与分发延迟）

15. **RTMP 解块零拷贝**（`rtflow-rtmp/src/chunk.rs`）：原实现每 chunk 先 `to_vec()` 再 `extend_from_slice`（同一份数据两遍拷贝、每 chunk 一次分配）。改为把载荷从 `pending` 里 `split_to` 出来直接挂到 `chunks: Vec<Bytes>`；单 chunk 消息零拷贝直接交付，多 chunk 消息在完成时合并一次。同时补上此前**只声明未使用**的 `MAX_REASSEMBLY_BYTES` 预算检查（否则一个连接可持有 `4096 流 × 16 MB` 半成品）。新增两个内容级回归用例（跨拆分读、单 chunk 原样）。
16. **HLS 阻塞重载与 LL-HLS 通知**（`rtflow-hls/src/{segment_ring,live,ll}.rs`）：`_HLS_msn` 等待从「每 50 ms `snapshot()`（克隆整窗 + 排序）轮询」改为 `SegmentRing::latest_sequence()` + `push` 后 `Notify`，并用「先 enable 再复查」消除丢唤醒；LL-HLS `ll.rs` 原来**每帧** `notify_waiters()`（part 只有每 `part_target_ms` 才产出，5–10 倍空唤醒），改为只在真正产出 part/segment 时通知；阻塞重载由 100 ms 轮询改为一次等待剩余预算；flush 路径补上缺失的通知。
17. **`/metrics` 渲染**（`rtflow-metrics/src/lib.rs`）：`write_counter/write_gauge/write_histogram` 由每行 `format!` 改为 `writeln!` 直写（每次抓取少约 120 次小分配）。

### 第四轮（接收路径）

18. **depacketizer 单拷贝组装**（`rtflow-rtp/src/payload/depacketizer/{mod,h264,h265}.rs`）：视频 AU 改为直接在 `au: BytesMut` 里按 Annex-B 组装——FU 分片边到边写入（起始码 + 重组后的 NAL 头随首片写入），opaque 视频（AV1/JPEG/H.263/MPEG-4）同样直写；标记包处 `freeze()` 直接交付。原来是「收包时把 NAL 存进 `Vec<Bytes>`，标记包时再整帧复制一遍」，每 AU 两遍拷贝。附带收益：`AccessUnit::nal_offsets` 现在由 depacketizer 填好（`[nal_start…, len]`），代理重打包走 `split_by_offsets`，不再扫描起始码。分配 3 次/AU（60 KB、51 分片：AU 缓冲、偏移 `Arc`、返回的 `Vec`）；新增 NAL 偏移往返用例与 `depacketize` bench。

### 第五轮（RTMP 播放侧与端到端回归）

19. **RTMP 播放侧共享 AVCC 负载**（`rtflow-rtmp/src/{flv.rs,session/commands.rs}`）：播放侧每帧每订阅者原本做 3 次整帧拷贝（Annex-B→AVCC 转换、tag 缓冲、chunk 输出）。新增 `flv::build_video_tag_cached`，转换结果按 `Arc<AccessUnit>` 身份放进 mount 的 `DerivedPayloadCache`（与 HTTP-FLV 同一个缓存），同一 mount 的第 2 个及以后播放者不再转换；tag 缓冲与 chunk 输出两次拷贝由 chunk 分帧语义决定，保留。新增 `rtmp_play` bench（first player vs cached player）与缓存命中用例（`Arc::ptr_eq` 断言）。
20. **端到端互操作回归**：8 项 `--ignored` 互操作用例全绿——GStreamer `rtspsrc` 播放 interleaved H.264、FFmpeg 经 UDP/TCP 发布 H.264+AAC、编码矩阵（H.264/H.265/AAC/G.711/Opus/VP8/VP9/AV1 的 UDP+TCP 拆包）、legacy codecs（JPEG/H.263/MPEG-4，正是本轮重写的 opaque 路径）、AV1 往返、FFmpeg→GStreamer 实时链路。这覆盖了前四轮改动涉及的全部收发路径。 另外 300 s soak（`RTSP_SOAK_SECONDS=300 … --ignored soak`，会话反复 churn + fan-out）通过。

### 第六轮（VOD 请求路径的阻塞 IO）

21. **VOD `ensure()` 每请求扫描录制目录**（`rtflow-hls/src/vod.rs`、`rtflow-dash/src/vod.rs`、`rtflow-admin/src/api/views.rs`）：HLS/DASH VOD 的 `ensure()` 在**每次请求**（含每个分片请求）于运行时线程上调用 `VodSource::fingerprint()`——`RecordingVodSource::fingerprint` 会 `read_dir` + 逐文件 `metadata`，一天 10 s 分片约 8600 次 `stat`；管理台 VOD 列表的 `cache_size` 同样逐文件遍历缓存目录。改为：fingerprint 按 id 缓存 2 s 并在 `spawn_blocking` 计算（`upsert_entry`/`remove_entry` 时失效），管理台列表整体移到 `spawn_blocking`。新增「TTL 内不重扫」用例（计数型 `VodSource`）。
22. **审查手段补充**：本机 `kernel.perf_event_paranoid=4`，`perf record` 被拒绝，因此没有火焰图；本轮定位依靠代码路径分析 + 基准 + 端到端互操作/长跑，结论以可复现的命令与数字呈现，不依赖未采到的 profile。

### 第七轮（认证路径的 Argon2 放大）

23. **Argon2 校验在每请求 / 运行时线程上执行**（`rtflow-server/src/auth/mod.rs`、`keys.rs`、`rtflow-admin/src/api/mod.rs`）：配置为 `$argon2id$…` 的用户口令与流密钥，每次认证请求都会做一次 Argon2 校验（本机 release 实测 **约 30 ms/次**，弱核 ARM 更高）；而 HTTP/HLS 播放器是「每个分片一次请求」、RTSP 是每次重连，等于把 30% 单核压在一个观众身上，且未认证的登录/认证尝试可直接占满 worker 线程。修复：新增 `VerifiedSecrets` 短 TTL 缓存（接受 60 s、拒绝 10 s、上限 1024，键为 `SHA-256(身份‖口令)`，不存明文），只跳过昂贵的 Argon2 步骤，路径/角色/过期/启用等廉价检查仍逐请求执行；管理员登录的 Argon2 改到 `spawn_blocking`（不占运行时 worker）。新增缓存与 Argon2 用户口令两个用例。

### 第八轮（认证级 per-IP 限流）

24. **昂贵校验的 per-IP 配额**（`rtflow-security/src/guard.rs`、`rtflow-server/src/auth/{mod,keys,rtmp,media}.rs`、`rtflow-admin/src/api/login.rs`）：上一轮的缓存挡住了「同一凭证重复请求」，但「不断更换错误凭证」仍会每次触发一次 Argon2（约 30 ms）。新增 `Guard::admit_verification(peer)` 令牌桶（默认 10 次/秒、突发 2×，`RTFLOW_AUTH_RATE_PER_IP` 可调），**只对缓存未命中计费**——合法观众命中缓存不消耗额度，轮换凭证的来源很快耗尽。已接入全部认证入口：RTSP（Basic/Digest、`rk_` 密钥）、RTMP 发布/播放、SRT `streamid`、HTTP/HLS（Bearer/query/Basic）、管理台登录（`spawn_blocking` 前先过配额）。顺带把管理台登录处理器拆到 `api/login.rs`，`api/mod.rs` 由 894 行降到 846 行（布局债继续下降）。新增 `verification_budget_limits_expensive_checks_per_ip` 单测（默认突发 20、按 IP 隔离、随时间回填）。
25. **已知取舍**：被限流的登录返回 401（与口令错误一致），不暴露限流状态；若需要显式 429 或按账号而非 IP 计量，属后续产品决策。
## 3. 与发布门禁相关的配套

- `Cargo.toml`：新增 `[profile.bench] opt-level = 3`（此前 bench 继承 release 的 `opt-level="s"`，基线被压扁）。
- 新增 criterion bench：`rtp_send`、`mount_fanout`、`flv_mux`（`crates/rtflow/benches/`）。
- 修复既有 `srtp_protect`/`srtp_unprotect` bench：两者复用同一个序号，SRTP 的重排/重放检查会让第二次调用失败（`unwrap` panic），必须 `--features srtp` 才会跑到，因此此前无人发现。现改为每次递增序号，并把 unprotect 改为 protect+unprotect 往返（重放窗口不允许同一包解两次）。
- 新增 `scripts/perf-baseline.sh`：保存/对比 criterion 基线，可选 `perf record`（`--profile-time`）。
- `crates/rtflow/tests/alloc/main.rs`：新增 keyframe packetize、`WireFrame`、FLV（1/2 订阅者）、SRTP protect/unprotect 分配预算断言；并用进程内互斥串行化（计数是全进程的，测试并行会互相污染）。
- release 体积：`rtflow-server` 12,450,424 B（全 `opt-level="s"`）→ 12,476,664 B（热 crate `opt-level=3`），+26 240 B（+0.21%），在方案设定的 ≤3% 预算内。
- 布局债：`crates/rtflow-admin/src/api/mod.rs` 由 896 行降到 894 行（登录错误响应去重），`scripts/tree-baseline.json` 同步下调。

> 文档同步：`docs/guides/embedded.md` §6 增加「网络缓冲与构建参数」（UDP/SRT 收包缓冲、热 crate `opt-level`、mount 派生负载缓存），并把过时的 `src/mount.rs` 路径修正为 `crates/rtflow-mount/src/handle.rs`；`scripts/perf-baseline.sh` 纳入 `depacketize` 基准。

## 4. 审查初稿的修正（避免后人重复误判）

1. **RTCP 周期 RR 不是死分支缺陷**：`spawn_udp_sender_from` 只发媒体，RR 由接收侧 `RtcpSession::poll_report` 周期发送；`last_sr_ntp` 分支自始至终不可达，属死代码。本轮删除该分支与字段，未新增 RR 发送。
2. **packetizer 不是「每分片一次分配」**：`BytesMut::split_to` 会把尾部容量留在原 handle 上，后续分片继续写入这段容量，只有容量耗尽才重分配。实测 150 KB I 帧 13 次分配（含 packet 向量与 NAL 扫描），不随分片数增长。初稿的「整帧 freeze + slice」方案收益有限、需改 5 个 codec 实现，本轮未做。
3. **接收侧不能简单池化**：分片重组（H.264 FU-A / H.265 FU）会跨包持有 `Bytes` 切片，池化块因此长期不可复用，反而会在组帧期间为每个新包分配一个 64 KiB 块。保留「每包一次 `copy_from_slice`」是当前所有权模型下的正确取舍。

## 5. 下一阶段（按收益/风险排序）

1. **FrameBus 扇出模型（已决策：保持现状）**：多线程测量（`tests/system/fanout_threads.rs`）三次取样波动约 2×，`RwLock` 实测更慢并已回退；扇出由每订阅者一次唤醒 + 调度主导。
2. **pipeline relay task（0.6 已落地）**：去掉每条 link 的独立通道与中继任务，上游直接投递到目标 ingress；`queue.capacity` 改为只抬高目标 ingress 容量，`overflow`/`block_timeout` 仍在上游生效（见 `docs/guides/migration/0.5-to-0.6.md`）。`Box::pin(process)` 每帧堆分配仍受 `Arc<dyn Element>` 对象安全限制，未处理。
3. **客户端 RTCP 会话本地化（评估后不做）**：`observe_quality` 每包一把无竞争的 `Mutex`，按 350 包/s 估算约 8–14 µs/s/会话，100 路也只有 ~1 ms/s（0.1% 单核）；改造要动 3 种传输与 `PlaySession` 的公开快照语义，收益不成比例。
4. **MetricsRegistry 填充（0.6 已落地）**：原子计数字段改为 `CachePadded<AtomicU64>/<AtomicI64>`，`Deref` 保持 `.load()/.fetch_add()` 调用点不变。
5. **按账号/密钥维度的认证限流（0.6 已落地）**：`Guard::admit_verification(peer, identity)` 在 per-IP 之外增加 per-identity 桶（默认 5 次/秒、突发 2×，4096 条上限、空闲 300 s 清理），`AppAuth` 传用户名、`KeyStore` 传密钥 id、管理台登录传配置用户名。
6. **VOD 剩余阻塞点（已落地）**：`ensure()` 增加内存级「已验证」标记（与指纹同 TTL，目录变更即失效），分片请求不再每请求 `stat`+读 `.fingerprint`；缓存重建的 `remove_dir_all` 移到 `spawn_blocking`。管理台 `invalidate` 仍是同步删除（低频操作）。

> 收尾判断：目标形态（≤100 路 fan-out、嵌入式 IPC、VOD、带认证分发）下，VOD 每请求 8600 次 stat、认证每请求 30 ms Argon2 两处「量级级」问题已修复，并补上认证级 CPU 配额。剩余项都需要 0.5 的 API 决策，或缺少量化目标/目标硬件 profile 支撑。
>
> **版本归属**：`pipeline` relay/`Element` 接口、`MountHandle.description`、`MetricsRegistry` 字段填充、按账号/密钥维度的认证限流都涉及类型或 API 变更，按计划放入 **0.6.0**（见 `docs/guides/migration/0.4-to-0.5.md` 末节）；客户端 RTCP 本地化与 VOD 低频阻塞点可在 0.5.x 内做，但缺收益证据。0.5.0 已包含本轮全部兼容性改动。
## 6. 复现

```bash
# 分配预算（全进程计数，用例内部串行化）
cargo test -p rtflow --features srtp,multicast --test alloc -- --nocapture
# 单元/集成
cargo test --workspace --all-targets
# 端到端互操作（需要 ffmpeg / GStreamer）
cargo test -p rtflow --test interop -- --ignored
# 300s 长跑与多线程扇出测量
RTSP_SOAK_SECONDS=300 cargo test -p rtflow --test system -- --ignored soak
cargo test -p rtflow --test system -- --ignored --nocapture fanout_threads
# 基准
./scripts/perf-baseline.sh                               # criterion 基线
RTFLOW_PERF_SECONDS=10 ./scripts/perf-baseline.sh        # + perf 火焰图
cargo bench --bench rtmp_play --features rtmp            # RTMP 播放路径
cargo clippy --workspace --all-targets -- -D warnings
```
