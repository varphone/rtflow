# 架构与扩展约定

## 分层

workspace 包含 35 个 `crates/*` crate（33 个发布；`rtflow-server` 与 `rtflow-testkit` 不发布）以及 `xtask` 工具成员。依赖只允许从上往下（`cargo xtask check layering` 按各 `Cargo.toml` 的完整依赖图校验，覆盖 workspace 继承、内联/点分/表声明与 target 依赖；当前 0 违规、0 环）：

```text
  12  rtflow-server（官方应用）· 13 rtflow-testkit（dev-only）
  11  rtflow（门面：re-export + feature 开关）
  10  protocol-gateway · admin · dash · gst
   9  rtsp-server · hls · http-flv · rtmp · srt · onvif-discovery · webrtc
   8  storage · rtsp-client · test-source · capture · shm
   7  file · metrics · ha
   6  rtsp-framing · mount · pipeline · http
   5  runtime
   4  rtsp
   3  rtcp · srtp · multicast · security
   2  rtp
   1  media
   0  core
```

- `rtflow-core`（0）：`error`、`identity`、`observe`、`metrics`（无状态计数器）。
- `rtflow-media`（1）：Codec/AccessUnit/描述、位流与时钟工具、`Demuxer`/`VodSource`
  抽象、SDP 值类型（`SdpCrypto`/`SdpConnection`）。
- `rtflow-rtp`（2）、`rtflow-rtcp`/`rtflow-srtp`/`rtflow-multicast`/`rtflow-security`（3）：
  RTP 载荷编解包与 jitter、RTCP 包与统计、SRTP/SRTCP、组播与安全。
- `rtflow-rtsp`（4）：RTSP 消息、SDP、NPT Range、鉴权、Transport。
- `rtflow-runtime`（5）：任务监督、控制连接、UDP 批量发送。
- 第 6 层：`rtflow-rtsp-framing`（RTSP 消息与 `$` interleaved frame 帧化）、
  `rtflow-mount`（注册表、FrameBus、启动缓存、代理上游状态）、`rtflow-pipeline`
  （Element DAG）、`rtflow-http`。
- 第 7 层：`rtflow-file`（容器解复用、文件播放与文件源发布桥接）、`rtflow-metrics`
  （Prometheus/JSON 导出）、`rtflow-ha`（发布门禁、心跳看门狗与切换）。
- 第 8 层：`rtflow-storage`（崩溃安全录制与 VOD source）、`rtflow-rtsp-client`、
  `rtflow-test-source`（合成测试源）、`rtflow-capture`（本机摄像头/麦克风采集）、
  `rtflow-shm`（共享内存摄入）。
- 第 9 层：`rtflow-rtsp-server` 与协议适配器 `rtflow-hls`、`rtflow-http-flv`、
  `rtflow-rtmp`、`rtflow-srt`、`rtflow-onvif-discovery`、`rtflow-webrtc`。
- 第 10 层：`rtflow-dash`、`rtflow-gst`、`rtflow-admin`（可选控制台）、
  `rtflow-protocol-gateway`（多协议编排）。
- `rtflow`（11）：唯一对外稳定入口，所有路径保持 `rtflow::*`；`rtflow-server`（12）
  为官方应用；`rtflow-testkit`（13）为 dev-only 线束。

能力矩阵：服务端 [rtsp-server-matrix.md](rtsp-server-matrix.md)、客户端
[rtsp-client-matrix.md](rtsp-client-matrix.md)、RTCP [rtcp-matrix.md](rtcp-matrix.md)、
WebRTC [webrtc-matrix.md](webrtc-matrix.md)。第三方工具（FFmpeg/GStreamer/SRS/
ZLMediaKit/MediaMTX/live555）的兼容性与性能对比测试不进默认 `cargo test`，
统一索引见 [third-party-test-matrix.md](third-party-test-matrix.md)。

## 仓库结构

| 目录 | 内容 |
|---|---|
| `crates/<name>/src/` | 每个 crate 的源码；目录结构即模块结构（无 `#[path]`） |
| `crates/<name>/tests/` | 该 crate 的集成测试（`rtflow`、`rtflow-server`、`rtflow-capture`、`rtflow-gst`、`rtflow-onvif-discovery`、`rtflow-shm` 等） |
| `crates/rtflow/examples/<area>/` | 示例：`server`/`client`/`protocols`/`gateway`/`embedded`，资源在 `examples/assets/` |
| `crates/rtflow-testkit/` | 不发布的 dev 线束（测试与示例共用） |
| `tests/fixtures/` | 全仓库共用的媒体夹具 |
| `scripts/` | 发布脚本（`publish-crates.sh`、`release-check.sh`）、前端对比度检查（`check-admin-contrast.py`）与 xtask 使用的配置夹具；布局校验、示例冒烟、fixture 生成等开发工具统一收进 `xtask/` |
| `docs/` | `architecture`（含 ADR）、`guides`、`audits`、`roadmap`、`archive` |
| `benches/`、`fuzz/` | 性能基线与模糊测试（fuzz 为独立 workspace） |

布局规则由 `cargo xtask check layering`、`check tree`、`check docs` 在 CI 中强制；单文件硬上限 800 行（软目标 600 行），超限文件
登记在 `scripts/tree-baseline.json` 且只允许减少。

## API 稳定性约定（1.0 起）

- 会增长的公开枚举（错误、事件、编解码/容器格式、结果与状态类）标 `#[non_exhaustive]`；由协议规范固定集合的枚举保持穷尽，以示该集合是长期承诺。
- 公开 trait（`Muxer`/`Demuxer`/`Element`/`Authenticator` 等）新增方法视为破坏性变更；确需扩展时优先加带默认实现的方法。
- 配置与选项结构体新增字段时保持 `Default` 可用，构造点优先用 `..Default::default()`。
- 破坏性变更进入 major 发布，并同步记入 `docs/guides/migration/` 与 CHANGELOG；1.0.0 是全新基线，不保留 0.x 的兼容层。

## 数据面与所有权

0.7 起，接收侧新增 RTCP NACK（缺口重传请求）与 PLI/FIR（关键帧请求）；SDP 的
`a=ssrc` 在首包前预锚定发送端 SSRC，`a=rtcp-mux` 决定是否复用 RTCP 端口。这些都在
客户端接收任务内完成，不改变 `Bytes` 所有权模型。

`AccessUnit.data`、`RtpPacket.payload` 和 `InterleavedFrame.payload` 使用 `Bytes`。RTP 解析和 interleaved 解帧通过 slice/split 转移所有权，不复制 payload；分片重组、RTP 头拼接和 socket syscall 边界仍会分配。所有队列都有显式容量，慢消费者通过 broadcast lag 隔离，不反压实时采集线程。

设备侧建议把硬件编码输出封装成 `Bytes` 后调用 `LocalPublisher::try_push`。文件后端在专用 blocking worker 中读取，异步侧只负责节流和投递。容器样本读取会产生一个拥有所有权的缓冲区；单 NAL 长度前缀转 Annex-B 可用 `Bytes::slice` 复用该存储，多 NAL/参数集注入只做一次合并分配。进入 RTP、广播和客户端队列后继续共享 `Bytes`。不要在 Tokio IO task 中执行耗时编码、磁盘操作或同步网络访问。

## 会话与任务生命周期

每条 RTSP TCP 连接拥有独立 Session ID 和 `Init → Ready → Playing/Recording/Paused` 状态。全局 shutdown、mount unregister、连接关闭均会终止其作用域内任务。mount 的取消 token 是 server token 的子节点，因此文件 demux worker、代理和会话不会在注销后悬挂。代理只在首个 PLAY 时启动；最后一个订阅者离开并超过 `no_subscriber_grace` 后回到 Idle。文件源默认在无订阅者时保留当前位置并暂停读取（有界预取最多提前若干样本）。

## 扩展新编码

1. 在 `Codec` 添加枚举值并扩展 SDP rtpmap 映射。
2. 在 `Packetizer`/`Depacketizer` 添加 RFC 对应载荷实现。
3. 增加单 NAL、聚合、分片、畸形输入、marker/timestamp 边界测试。
4. 增加 UDP 和 TCP interleaved 端到端用例。

不要在 RTP 层引入解码器；转码应作为独立 pipeline element，通过 `AccessUnit` 连接。

## 当前边界

共享文件 mount 仍适合循环宣传片；`MountConfig::Vod` 则为每个 RTSP session 创建独立 demux、NPT Range 和 PAUSE 游标。RTSPS 保护 RTSP 控制连接及 TCP interleaved 媒体；UDP RTP 若需加密可使用 SRTP transport。组播与 SRTP 已作为可选 feature（`multicast`、`srtp`）实现；ONVIF 随默认 `full` 提供（`onvif-discovery`）；转码由外部 ffmpeg 监督器（`[[transcode]]`）接入；HA 控制面同步 keys/paths/proxies 快照（见 ADR-0007），不是完整集群状态复制。

## 决策记录与版本基线

- 架构决策见 [`docs/architecture/decisions/`](decisions/README.md)：
  多 crate 发布（0005，取代 0001）、文件=模块（0002）、分层规则（0003）、兼容与弃用（0004，仅适用于 0.x 历史）。
- 1.0 起不保留 0.x 的弃用门面（`protocol`/`proxy`/`protocol_trait`/`media_pipeline` 等均已移除），
  公共 API 规范路径唯一：协议适配器位于 crate 根（`rtflow::hls`、`rtflow::dash`…）。
  历史迁移表见 [`docs/guides/migration/`](../guides/migration/1.0.md)。
