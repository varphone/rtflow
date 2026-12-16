# RTSP 运行性能与传输延时审核（2026-12）

范围：RTSP 服务端 `rtflow-rtsp-server`、客户端 `rtflow-rtsp-client` 与
`rtflow-server` 的配置面，聚焦**运行性能与传输延时**。方法：静态热路径审计 +
进程内合成源的端到端延时探针（`crates/rtflow/tests/client/latency.rs`）+
`tests/alloc` / `benches` 既有基线。本机：Ryzen AI 9 HX 370（x86_64），
loopback，debug 测试 profile，tokio 4 worker。

## 1. 结论与实测

### 1.1 稳态帧延时（publish → client.next()）

90 帧 @30fps，P 帧 15 KiB、每 30 帧一个 120 KiB IDR；客户端独立线程接收。
数值为一次多线程测试进程内的分位数（调度抖动占主导，改动前后差异在噪声内）：

| 配置 | p50 | p95 | p99 |
|---|---|---|---|
| UDP，改动前 | 0.70 ms | 1.01 ms | 3.04 ms |
| UDP，改动后 | 0.84 ms | 1.37 ms | 3.25 ms |
| TCP interleaved，改动前 | 0.70 ms | 0.99 ms | 2.83 ms |
| TCP interleaved，改动后 | 0.87 ms | 1.54 ms | 3.11 ms |

既有的 `tests/client/performance.rs`（2 ms 发送间隔）为 p50 ≈ 0.12–0.13 ms，
p99 ≈ 0.3–0.8 ms。**无丢包时 jitter buffer 不引入固定等待**：顺序包在
`JitterBuffer::push` 内立即释放，40 ms 的 `max_delay` 只在出现序列缺口时生效。

### 1.2 起播（zapping）延时

合成 H.264 源，GOP = 2 s，先运行 400 ms 再让客户端 PLAY；`PLAY → 首个视频帧`：

| 服务端模式 | 源是否响应关键帧请求 | 起播延时 | 首帧 |
|---|---|---|---|
| `startup_replay=false` | 是 | 32.4 ms | IDR |
| `startup_replay=true`（默认） | 是 | 6.9 ms（命中缓存回放） | IDR |
| `startup_replay=false` | 否 | 1.58 s（等下一个 GOP IDR） | IDR |

结论：**延时的主要可控开关是启动回放模式 / 窗口**，而不是数据面微优化。
`startup_replay=true` 命中缓存时首帧最快，但播放位置最多落后 live 一个窗口；
`false` 配合会响应 PLI/FIR 的源（本仓库 GStreamer 采集源、部分摄像头）可以把
起播压到约 1 帧 + 网络 RTT。源不响应关键帧请求时只能等下一个 IDR，与服务端实现无关。

### 1.3 改动前后：CPU / 分配（按路径）

| 路径 | 改动前 | 改动后 |
|---|---|---|
| interleaved 发送，非 SRTP | 每 AU 1 次 arena 分配 + 1 次 batch 分配；每包 2 次拷贝（arena、batch） | 每 AU 1 次 arena 分配；每包 1 次拷贝（交织头与 RTP 包写在同一 arena，wire 字节不变） |
| interleaved NACK 重传 | 每次重传新建 batch | 复用 batch 缓冲 |
| 客户端接收循环（UDP / interleaved） | 每轮迭代新建 jitter / NACK 两个 `sleep_until`（每收一包都重建）；interleaved 每包 O(tracks) 扫描 | 两个可复用 `Sleep`，仅 deadline 变化时 reset；每包不再插入定时器轮 |
| 客户端关键帧请求 | SDP `a=ssrc` 已匹配时 `media_ssrc` 仍为 0 → PLI/FIR 被静默丢弃，直到首包到达（或永远不生效） | 从 `a=ssrc` 预置 SSRC；PLAY 后无需等首包即可发出 PLI/FIR（UDP 与 interleaved） |

未改动但已核对：UDP 发送已用复用的 `WireFrame` arena + `sendmmsg`，发送缓冲 4 MiB；
TCP 连接已设 `TCP_NODELAY`；`TimedWriter` 每连接一个可复用写超时定时器；
RTSP interleaved 每 AU 一次锁 + 一次写；NACK 缓存按 `seq & mask` O(1) 查找；
SR 首次发送已修、周期默认 2 s。UDP 发送循环每帧会顺带 poll 一次 RTCP
`recv_from`（一次非阻塞系统调用），为保持 NACK/SR 响应性而保留，未改动。

## 2. 已落地的改动

1. **interleaved 发送热路径**（`tasks/interleaved.rs`）：非 SRTP 时把 4 字节
   `$`+长度头直接写进 `WireFrame` arena（`push_bytes` + `push_packet`），
   一次性 `freeze()` 后 `write_all`，去掉每 AU 的 batch 分配与整帧二次拷贝；
   NACK 重传复用 batch；SRTP 路径保留（保护后本身就是新分配）。
2. **客户端接收循环定时器复用**（`setup/mod.rs`、`udp.rs`、`interleaved.rs`）：
   新增 `DeadlineTimer`，jitter/NACK 各一个 `Sleep`，仅 deadline 变化时
   `reset`；删除每包的 `sleep_until` 构造。
3. **早期关键帧请求**（`udp.rs`、`interleaved.rs`）：初始化媒体 SSRC 时
   使用 RFC 5576 `a=ssrc`；interleaved 的 `server_ssrc` 也由 SDP 预填。
   这修复了"服务端 SDP 带 `a=ssrc` 时客户端 PLI/FIR 永不发出"的功能缺陷，
   并缩短起播等待。
4. **低延时配置面**：
   - `Mount::subscribe_with_startup_window(track_id, Option<Duration>)`：按订阅者
     指定的窗口裁剪启动快照，不改 mount 全局值。
   - `ServerConfig.startup_window`（默认 500 ms）与 builder
     `startup_window()` / `low_latency()`；`rtflow-server` 的 `[rtsp]` 新增
     `startup_replay`（默认 true）与 `startup_window`（默认 `500ms`），
     向后兼容。
   - `ClientOptions`：新增 `nack_first_delay`（默认 15 ms）、`nack_retry`
     （默认 30 ms）及 builder；新增 `ClientOptions::low_latency()` 预设
     （jitter 30 ms / NACK 10/15 ms / 输出队列 16 帧 / 2 MiB；UDP 接收缓冲保持
     默认 4 MiB）。`ClientOptions::low_memory()` 不变。
5. **修复因近期提交而过时的测试**（c911f5f RTP 时间戳按会话归零、4d89c17
   增加 5 s 保活宽限之后，HEAD 上已有 5 个失败用例）：
   - `gop_alignment`、`variable_frame_rate`：用载荷内嵌的源序号识别帧，不再
     断言绝对 RTP 时间戳；VFR 线性性改为按首包相对校验。
   - `session_state`：RTP-Info 的 `rtptime` 断言改为 `0`（与首包归零一致）。
   - `conformance::expired_session_is_454`：等待时间覆盖 `timeout + 5s`
     保活宽限（与 C 实现 `RTSP_KEEPALIVE_MS` 一致）。
6. **新增测试**：`tests/client/latency.rs`（稳态 p50/p95/p99/p999、起播、
   低延时预设端到端）；`ssrc_anchor::keyframe_request_uses_advertised_ssrc_before_media`；
   `gop_alignment::zero_startup_window_waits_for_next_idr`；
   `rtflow-server` 配置解析测试；`ClientOptions::low_latency()` 单测。

## 3. 使用建议（低延时配方）

服务端（`rtflow-server` 配置或库 API）：

```toml
[rtsp]
listen = "0.0.0.0:8554"
startup_replay = false          # 新观众从下一个实时 IDR 开始
# startup_window = "500ms"      # 仅 startup_replay = true 时生效
```

库调用：`ServerConfig::builder(addr).low_latency().build()`；
客户端：`ClientOptions::low_latency()`。配合会响应关键帧请求的源（GStreamer
采集源默认响应 `GstForceKeyUnit`，服务端每次 PLAY 都会请求 IDR）效果最好；
源不响应时把 GOP 调小（如 0.5 s）仍是最可靠的兜底。播放器自身缓冲（VLC 默认约
1 s）需另行用 `--network-caching=200` 调整，不在本仓库控制范围。

## 4. 剩余项（非本轮目标）

- 客户端 jitter `drain_contiguous` 每包返回一个短 `Vec`，丢包/重排时还有
  `NackTracker` 等分配；在当前帧率下远小于调度开销，未改动。
- 启动时"先等短暂窗口看是否有响应关键帧请求的新 IDR，没有再回放缓存"的混合策略
  可以进一步优化默认模式，但会复杂化 sender 启动与 RTP-Info 语义，留作后续评估。
- 多播路径不支持按订阅者发送关键帧请求（单播 RTCP 反馈语义不同）。
- 主时钟/RTC 等平台层面、传播时延测量（跨机、TURN、8h soak）沿用既有未覆盖项。