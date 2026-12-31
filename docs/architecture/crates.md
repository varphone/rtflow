# 工作区 crate 参考

仓库是 Cargo workspace，根 `Cargo.toml` 只包含 `[workspace]`、`[workspace.package]`、
`[workspace.dependencies]` 与 profile 配置。所有源码位于 `crates/<name>/src/`。

**对外只承诺 `rtflow` 门面 crate 的路径**；其余 crate 视为实现细节，可能在小版本中
调整（名称、模块、`#[doc(hidden)]` 项）。应用代码请依赖 `rtflow`。

> 命名提示：`rtflow::server` 是门面导出的 `rtflow-rtsp-server`（RTSP 服务端库），
> `rtflow-server` 是官方应用 crate；`rtflow::ConfigError` 是 RTSP 服务端配置错误，
> 应用配置错误类型为 `rtflow_server::ConfigError`。`rtflow-shm` 通过门面 `shm` feature
> 导出为 `rtflow::shm`；`rtflow::admin` 与 `rtflow::protocol_gateway` 同理由门面 feature 导出。

## 层级（数字越小越底层，只能向下依赖）

| 层 | crate | 职责 | 主要 feature |
|---|---|---|---|
| 0 | `rtflow-core` | `Error`/`Result`/`ErrorCode`、`MountId`/`SessionId`、`FrameworkEvent`、`MetricsRegistry` | — |
| 1 | `rtflow-media` | `Codec`/`AccessUnit`/`MediaDescription`、位流与时钟、`Demuxer`/`VodSource` 抽象、SDP 值类型 | `mp4`, `mkv` |
| 2 | `rtflow-rtp` | RTP 打包/解包、jitter buffer | — |
| 3 | `rtflow-rtcp` | RTCP 包、接收统计、RTT | — |
| 3 | `rtflow-srtp` | SRTP/SRTCP 上下文与密钥派生 | — |
| 3 | `rtflow-multicast` | 组播 socket 配置 | — |
| 3 | `rtflow-security` | IP ACL、连接限流、TLS 配置 | `tls` |
| 4 | `rtflow-rtsp` | RTSP 消息、SDP、Range、鉴权、Transport | `srtp`, `multicast`, `tls` |
| 5 | `rtflow-runtime` | 任务监督、时钟抽象、控制连接、UDP 批量发送 | — |
| 6 | `rtflow-rtsp-framing` | RTSP/interleaved 帧化 | — |
| 6 | `rtflow-mount` | 流注册表、FrameBus、启动缓存、代理上游状态 | `tls`, `metrics` |
| 6 | `rtflow-pipeline` | Element DAG 管线 | — |
| 6 | `rtflow-http` | HTTP/1.1 服务、路由、鉴权中间件 | `metrics`, `tls` |
| 7 | `rtflow-file` | 容器解复用、文件播放与发布桥接（依赖 mount/pipeline，故位于第 7 层） | `mp4`, `mkv` |
| 7 | `rtflow-metrics` | Prometheus/JSON 导出与 `/metrics`、`/stats` | — |
| 7 | `rtflow-ha` | 双实例主备：发布门禁消费方、心跳看门狗、提升/降级与 drain | — |
| 8 | `rtflow-storage` | 崩溃安全录制、恢复索引、VOD source（依赖 rtflow-file） | — |
| 8 | `rtflow-rtsp-client` | RTSP 播放/发布客户端 | `tls`, `srtp`, `multicast`, `webrtc` |
| 8 | `rtflow-test-source` | 内置合成测试源 | — |
| 8 | `rtflow-shm` | 共享内存摄入（memfd ring + eventfd；Linux 功能，其他平台存根） | — |
| 8 | `rtflow-capture` | 本机摄像头（V4L2）与麦克风（ALSA）采集 | `camera`, `microphone` |
| 9 | `rtflow-rtsp-server` | RTSP 服务端会话、代理、VOD（依赖 storage/rtsp-client，故位于第 9 层） | `tls`, `srtp`, `multicast`, `file-storage`, `metrics` |
| 9 | `rtflow-hls` | HLS live（注册表路径 MPEG-TS 优先、fMP4 回退；经典路径 fMP4）、VOD（fMP4）、LL-HLS | `metrics` |
| 9 | `rtflow-http-flv` | HTTP-FLV / WS-FLV | `ws`, `metrics` |
| 9 | `rtflow-rtmp` | RTMP 推拉流 | `metrics`, `tls` |
| 9 | `rtflow-srt` | SRT ingest | `metrics` |
| 9 | `rtflow-onvif-discovery` | ONVIF WS-Discovery 与 SOAP 客户端 | — |
| 9 | `rtflow-webrtc` | WHIP/WHEP（可选内置 TURN 中继） | `turn`, `metrics` |
| 10 | `rtflow-gst` | GStreamer 源/汇（依赖 rtflow-rtsp-server，故位于第 10 层） | — |
| 10 | `rtflow-dash` | DASH MPD 与分片端点 | `metrics` |
| 10 | `rtflow-admin` | 管理控制台（会话/视图处理器、SPA 与路由表；官方服务由 `rtflow-server` 统一挂载） | — |
| 10 | `rtflow-protocol-gateway` | 多协议编排 | — |
| 11 | `rtflow` | 门面：re-export 全部公开路径与 feature 开关 | 见下表 |
| 12 | `rtflow-server` | 官方应用：协议编排、录制/VOD、路径控制面、部署资产 | — |
| 13 | `rtflow-testkit` | dev-only 测试线束（不发布） | — |

## 门面 feature 与子 crate 的对应

| `rtflow` feature | 打开的子 crate / feature |
|---|---|
| `rtsp-client` | `rtflow-rtsp-client` |
| `rtsp-server` | `rtflow-rtsp-server` |
| `http-server` | `rtflow-http` |
| `metrics` | `rtflow-metrics` + mount/http/http-flv/hls/dash/rtmp/srt/webrtc/rtsp-server 的 `metrics` 子 feature |
| `file-storage` | `rtflow-file` + `rtflow-storage` |
| `mp4` / `mkv` | `rtflow-file/{mp4,mkv}` |
| `hls` | `rtflow-hls`（并启用 `http-server`、`mp4`） |
| `dash` | `rtflow-dash`（并启用 `hls`） |
| `http-flv` | `rtflow-http-flv` |
| `ws-flv` | `rtflow-http-flv/ws` |
| `rtmp` / `srt` / `onvif-discovery` | `rtflow-rtmp` / `rtflow-srt` / `rtflow-onvif-discovery` |
| `webrtc` | `rtflow-rtsp-client/webrtc` + `rtflow-webrtc`（并启用其 `turn`） |
| `ha` | `rtflow-ha`（双实例主备看门狗/心跳） |
| `protocol-gateway` | `rtflow-protocol-gateway`（多协议编排） |
| `srtp` | `rtflow-srtp` + RTSP/客户端/服务端 `srtp` |
| `multicast` | rtsp/client/server `multicast`（RTSP 组播 RTP 交付） |
| `tls` | `rtflow-security/tls` + client/server/mount/http `tls` |
| `test-source` | `rtflow-test-source` |
| `rtsp-framing` | `rtflow-rtsp-framing`（低层帧器，fuzz/工具用） |
| `third-party` | 空标记（第三方互通测试专用，默认不编译） |
| `shm` | `rtflow-shm`（memfd 共享内存摄入，Linux 功能，其他平台存根） |
| `capture-camera` / `capture-microphone` | `rtflow-capture/{camera,microphone}`（仅 Linux 有设备后端）；`capture` 为两者聚合别名 |
| `gstreamer` | `rtflow-gst` |
| `admin` | `rtflow-admin`（并启用 `http-server`、`rtsp-server`、`hls`） |
| `logging` | `tracing-subscriber` + `rtflow::logging`（`full` 默认包含） |
| `full`（默认） | 生产常用集合（`srtp`/`multicast` 仍为显式 opt-in） |
| `server-bundle` | `protocol-gateway` + rtsp-client/rtsp-server + TLS + metrics + HTTP-FLV/WS-FLV + HLS + RTMP + SRT |
| `media-protocols` | DASH、RTMP、SRT、WebRTC（`full` 已包含） |

## 发布顺序

发布由 [scripts/publish-crates.sh](../../scripts/publish-crates.sh) 完成：按内部依赖拓扑序
（`cargo xtask publish-order` 内部命令）逐个 `cargo publish`，
跳过已发布版本、按 60 s 节奏并回退 429（crates.io 对新 crate 限速）。`rtflow-server`
（二进制应用）与 `rtflow-testkit`（dev 线束）为 `publish = false`，不参与发布；
其余 33 个 crate 发布（工作区共 35 个 crate 目录，外加 `xtask` 工具成员）。

## 校验

```bash
cargo xtask check layering --matrix          # 分层与无环
cargo xtask check tree                       # #[path]、文件行数、根目录
cargo xtask check docs                       # 文档语义（crate/feature/矩阵覆盖）、旧引用、链接/锚点与 H1
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo package --workspace --allow-dirty
```
