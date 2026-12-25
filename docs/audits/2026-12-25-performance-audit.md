# 运行时性能、实时性与内存审查（2026-12-25，0.13.0 基线）

> 方法：只读静态审查（逐子系统回读热路径）+ 分配预算基线复跑；随后实施无公开 API 破坏的优化，并以单测/分配预算锁定。既有结论见 `2026-12-performance.md` 与 `2026-12-full-protocol-performance-audit.md`，本轮以当前 HEAD 代码为准逐条复核，不重复已落地项。

## 1. 基线（本机复跑，与既有审计一致）

`cargo test -p rtflow --test alloc --features srtp,multicast -- --nocapture`：

| 场景 | 分配 |
|---|---|
| packetize（小包） | 0.29 次/包 |
| packetize 关键帧 150KB | 5.00 次/帧 |
| WireFrame 整帧 | 2.00 次/帧 |
| HTTP-FLV（1/2 订阅者） | 0.00 / 0.00 次/帧 |
| SRTP protect/unprotect | 2.00 / 1.00 次/包 |
| depacketize 60KB AU | 3.00 次/AU |
| RTSP 请求解析 | 12.00 次/请求 |

criterion 基线沿用既有标签 `audit-2026-12-full`（本机 Ryzen AI 9 HX 370）：`rtp_packetize_1200` 838ns、`rtp_packetize_150000` 94.7µs、`depacketize FU 150K` 5.27µs、`mount_fanout 32` 581ns/帧、`flv cached 60K` 731ns。注意 bench profile 为 opt-level=3，不能直接代表 release 的 `opt-level="s"` 行为。

## 2. 本轮已落地

### 实时性与热路径 CPU

1. **启动去重不再终身哈希**（`rtflow-mount` 新增 `StartupDedup`）：RTSP 双发送端、RTMP 播放、HLS live、HTTP-FLV/WS-FLV、DASH 此前对每一帧做 `HashSet` 查找且任务生命周期内不清理。重复帧只可能是每轨投递序的前缀，助手按轨在首个非重复帧后短路，后续帧零哈希。
2. **JitterBuffer 惰性最早截止 + 可复用缓冲**（`rtflow-rtp`）：摘除最早包后不再全槽扫描刷新，改为置脏、需要时（缺口/截止查询）重算；新增 `push_at/push_into/drain_expired_into`。`Depacketizer` 新增 `push_into`（旧 `push` 签名保留）。客户端 UDP/交错/组播接收循环改用复用 scratch Vec，并把每包 jitter/NACK/质量统计的三次时钟读取收敛为一次。
3. **Packetizer 直写 WireFrame**（新增 `payload/packetize_wire.rs`）：VP8/VP9/H264/H265 与音频编解码直接把描述符+分片写入发送端 arena 并记录 range，消除「打包拷一次、组帧再拷一次」与中间 `Vec<RtpPacket>`；其余编解码走同一分段布局的回退路径。RTSP UDP/交错发送端已切换，序号/时间戳重基、SRTP 保护顺序与重传缓存（明文包按需从 wire 重建）保持不变。
4. **AV1 单遍拷贝**：`split_obus` 改为切片范围，组包与组帧各只拷一次（此前 OBU 先拷成元素再拷进入载荷/帧缓冲）。
5. **RTMP 写出向量化**：`Chunker::prepare` 只生成小头缓冲与区间，写任务用栈上 `IoSlice` 批写（载荷零拷贝）并复用单个写超时定时器（此前每消息新建 timeout 未来 + 整帧拷入 staging buffer）。
6. **HTTP 响应写出**：`ResponseWriter` 复用写超时定时器（此前每次写新建 timeout）；chunked 写改为栈上十六进制头 + 单次向量化写（一次期限、一次记账）。
7. **组播接收零拷贝**：与 UDP 路径对齐为 `recv_buf_from + split_to`，不再逐包 `copy_from_slice`。
8. **SRT NAK 查找**：由「每范围扫缓冲 + 每序列线性定位」改为单遍匹配 + 序号索引（O(窗口+丢失数)）。
9. **录制与文件源**：录制 `BufWriter` 8KiB → 256KiB，帧头改为单次 32B 写，目录 `prune` 每 16 段摊销一次（关机仍必剪）；文件源播放节奏改为复用 `Sleep` 重置，此前每样本新建 `sleep_until`。
10. **GST 阻塞助手不再持锁等待**：`Transcoder::encode()` 改为逐次短锁 `try_recv` 轮询，避免与管线 `process()` 争抢输出锁至多两帧间隔。

### 内存边界（计数上限之外补字节上限）

11. **HLS/DASH 分片环**默认总字节上限 128MiB（段数上限不变）：超限淘汰最旧段、永不淘汰最新段；新增 `SegmentRing::with_retention_and_bytes`。
12. **LL-DASH 段存储**在既有段数保留之外增加 128MiB/轨字节上限，淘汰最旧段并同步清理 complete 集合。
13. **派生载荷缓存**增加默认 32MiB 字节上限（条目数上限不变），超限淘汰最旧派生载荷、至少保留一条。
14. **WHEP 客户端接收队列**新增 `max_queued_data_bytes`（默认 16MiB，0 = 仅计数上限）：超限丢弃最新帧的语义与既有计数上限一致，不阻塞解包任务；会话 `next/next_timeout` 归还字节数。
15. **RTMP 写队列**由纯 256 条计数通道改为信号量字节预算（4MiB/连接）：发送方获取许可、写任务写完释放；关机/取消时获取可中断。
16. **SRT 缓冲**：接收 TSBPD 增加 8MiB 字节上限（与 4096 包上限并存），发送重传窗口增加 16MiB 字节上限并纳入流控等待条件。

### 运行时参数

17. **`rtflow-server` 工作线程可配置**：新增 `server.worker_threads` 配置与 `--worker-threads` CLI（0 = 可用并行度），`main` 改为手动构建多线程运行时；`>256` 由配置校验拒绝。

## 3. 评估后不做（记录结论，避免重复审查）

- **FrameBus 锁模型**：`Mutex + notify_waiters` 维持现状（既有实测 `RwLock` 更慢）；扇出成本由每订阅者唤醒主导，未测得推翻性证据前不做每订阅者唤醒结构改造。
- **接收侧内存池**：分片重组跨包持有 `Bytes` 切片，池化会让块长期不可复用，保持现状。
- **客户端 RTCP 会话本地化、`detect_losses` 增量化**：`detect_losses` 的缓存需增量维护缺口集合，当前每 10ms 全窗扫描（≤4096 包）在既有量化下约 0.1% 单核量级；收益未达改动风险门槛，本轮只做了其上游 NAK 查找的单遍化。
- **Pipeline `Element` 的 AFIT 改造**：`process()` 的 `Box::pin` 每元素每帧一次堆分配属实，但改造 trait 是破坏性 API 变更；无量化占比证据前不做。建议后续先加 pipeline 基准再决策（可放入下一个 minor 并附迁移指南）。
- **GST `Buffer::from_slice` 拷贝**：`AccessUnit.data` 为 `Bytes`，GStreamer 无零拷贝接管该类型的现成路径（`from_mut_slice` 需 `AsMut<[u8]>` 的自有缓冲，转过来仍要拷一次）；保持现状。
- **release `opt-level`**：维持全局 `s`（仅 `rtflow-rtp/srtp/rtcp` 为 3）。criterion 的 bench profile 恒为 opt-level=3，无法隔离 release 配置的收益；后续如需调整，应用 release 构建的 `fanout_threads`/端到端延时做 A/B 并兼顾嵌入式体积后再定。
- **替代分配器（mimalloc/jemalloc）**：未测得碎片导致的 RSS 漂移证据，默认不引入（体积与嵌入式成本）。

## 4. 已知残留与限制

- HTTP-FLV 标签仍按订阅者拷一次载荷（头 16B + 一次拷贝，分配预算已锁定 0 额外分配）；进一步向量化需改 `FlvMuxer` 返回头+载荷分片的 API，收益待基准确认。
- SRT 服务端单一 10ms tick 循环在多实例下有空醒成本，当前为单实例量级，可忽略。
- TURN-only（`ice_transport_policy=relay`）实测需可用 TURN 服务，本机未搭建；ARM 板端与广域网条件未在本轮复测。
- 本机 `perf_event_paranoid=4` 时无火焰图，结论基于 criterion、分配预算与代码路径分析。

## 5. 复现与验证命令

```bash
cargo test -p rtflow --test alloc --features srtp,multicast -- --nocapture
cargo test -p rtflow --test protocols --features "webrtc,http,server,logging"
./scripts/perf-baseline.sh audit-2026-12-25
cargo clippy --workspace --all-targets --all-features -- -D warnings
./scripts/release-check.sh
```
