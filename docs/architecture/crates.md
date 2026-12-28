# 工作区 crate 参考

仓库是 Cargo workspace，根 `Cargo.toml` 只包含 `[workspace]`、`[workspace.package]`、
`[workspace.dependencies]` 与 profile 配置。所有源码位于 `crates/<name>/src/`。

**对外只承诺 `rtflow` 门面 crate 的路径**；其余 crate 视为实现细节，可能在小版本中
调整（名称、模块、`#[doc(hidden)]` 项）。应用代码请依赖 `rtflow`。

## 层级（数字越小越底层，只能向下依赖）

| 层 | crate | 职责 | 主要 feature |
|---|---|---|---|
| 0 | `rtflow-core` | `Error`/`Result`/`ErrorCode`、`MountId`/`SessionId`、`FrameworkEvent`、`MetricsRegistry` | — |
| 1 | `rtflow-media` | `Codec`/`AccessUnit`/`MediaDescription`、位流与时钟、`Demuxer`/`VodSource` 抽象、SDP 值类型 | `mp4`, `mkv`, `multicast` |
| 2 | `rtflow-rtp` | RTP 打包/解包、jitter buffer | — |
| 3 | `rtflow-rtcp` | RTCP 包、接收统计、RTT | — |
| 3 | `rtflow-srtp` | SRTP/SRTCP 上下文与密钥派生 | — |
| 3 | `rtflow-multicast` | 组播 socket 配置 | — |
| 3 | `rtflow-security` | IP ACL、连接限流、TLS 配置 | `tls` |
| 4 | `rtflow-rtsp` | RTSP 消息、SDP、Range、鉴权、Transport | `srtp`, `multicast`, `tls` |
| 5 | `rtflow-runtime` | 任务监督、时钟抽象、控制连接、UDP 批量发送 | — |
| 6 | `rtflow-rtsp-framing` | RTSP/interleaved 帧化 | — |
| 6 | `rtflow-mount` | 流注册表、FrameBus、启动缓存、代理上游状态 | `tls`, `multicast` |
| 6 | `rtflow-pipeline` | Element DAG 管线 | — |
| 6 | `rtflow-http` | HTTP/1.1 服务、路由、鉴权中间件 | — |
| 6 | `rtflow-file` | 容器解复用与文件播放 | `mp4`, `mkv` |
| 7 | `rtflow-storage` | 崩溃安全录制、恢复索引、VOD source | — |
| 7 | `rtflow-metrics` | Prometheus/JSON 导出与 `/metrics`、`/stats` | — |
| 7 | `rtflow-ha` | 双实例主备：发布门禁消费方、心跳看门狗、提升/降级与 drain | — |
| 8 | `rtflow-rtsp-client` | RTSP 播放/发布客户端 | `tls`, `srtp`, `multicast` |
| 8 | `rtflow-rtsp-server` | RTSP 服务端会话、代理、VOD | `tls`, `srtp`, `multicast`, `file-storage`, `metrics` |
| 8 | `rtflow-test-source` | 内置合成测试源 | — |
| 8 | `rtflow-shm` | 共享内存摄入（memfd ring + eventfd；Linux 功能，其他平台存根） | — |
| 8 | `rtflow-capture` | 本机摄像头（V4L2）与麦克风（ALSA）采集 | `camera`, `microphone` |
| 9 | `rtflow-hls` | HLS live（注册表路径 MPEG-TS 优先、fMP4 回退；经典路径 fMP4）、VOD（fMP4）、LL-HLS | `multicast` |
| 9 | `rtflow-http-flv` | HTTP-FLV / WS-FLV | `ws` |
| 9 | `rtflow-rtmp` | RTMP 推拉流 | — |
| 9 | `rtflow-srt` | SRT ingest | — |
| 9 | `rtflow-onvif-discovery` | ONVIF WS-Discovery 与 SOAP 客户端 | — |
| 9 | `rtflow-webrtc` | WHIP/WHEP（可选内置 TURN 中继） | `turn`, `metrics` |
| 9 | `rtflow-gst` | GStreamer 源/汇 | — |
| 10 | `rtflow-dash` | DASH MPD 与分片端点 | — |
| 10 | `rtflow-admin` | 管理控制台（API + SPA） | — |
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
| `metrics` | `rtflow-metrics` |
| `file-storage` | `rtflow-file` + `rtflow-storage` |
| `mp4` / `mkv` | `rtflow-file/{mp4,mkv}` |
| `hls` | `rtflow-hls`（并启用 `http-server`、`mp4`） |
| `dash` | `rtflow-dash`（并启用 `hls`） |
| `http-flv` | `rtflow-http-flv` |
| `ws-flv` | `rtflow-http-flv/ws` |
| `rtmp` / `srt` / `onvif-discovery` | `rtflow-rtmp` / `rtflow-srt` / `rtflow-onvif-discovery` |
| `webrtc` | `rtflow-webrtc`（并启用其 `turn`） |
| `ha` | `rtflow-ha`（双实例主备看门狗/心跳） |
| `gateway` | `rtflow-protocol-gateway`（多协议编排） |
| `srtp` | `rtflow-srtp` + RTSP/客户端/服务端 `srtp` |
| `multicast` | media/rtsp/client/server/mount/hls `multicast` |
| `tls` | `rtflow-security/tls` + client/server/mount `tls` |
| `test-source` | `rtflow-test-source` |
| `capture-camera` / `capture-microphone` | `rtflow-capture/{camera,microphone}`（仅 Linux 有设备后端）；`capture` 为两者聚合别名 |
| `gstreamer` | `rtflow-gst` |
| `admin` | `rtflow-admin`（并启用 `http-server`、`rtsp-server`、`hls`） |
| `logging` | `tracing-subscriber` + `rtflow::logging`（`full` 默认包含） |
| `full`（默认） | 生产常用集合（`srtp`/`multicast` 仍为显式 opt-in） |
| `server-bundle` | gateway + RTSP + TLS + metrics + HTTP-FLV + HLS + RTMP + SRT |
| `media-protocols` | DASH、RTMP、SRT、WebRTC（`full` 已包含） |

## 发布顺序

发布由 [scripts/publish-crates.sh](../../scripts/publish-crates.sh) 完成：按内部依赖拓扑序
（`cargo xtask publish-order` 内部命令）逐个 `cargo publish`，
跳过已发布版本、按 60 s 节奏并回退 429（crates.io 对新 crate 限速）。`rtflow-server`
（二进制应用）与 `rtflow-testkit`（dev 线束）为 `publish = false`，不参与发布；
其余 32 个 crate 发布。

## 校验

```bash
python3 scripts/check-layering.py --matrix   # 分层与无环
python3 scripts/check-tree.py                # #[path]、文件行数、根目录
cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo package --workspace --allow-dirty
```
