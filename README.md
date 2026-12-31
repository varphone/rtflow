# rtflow

[![CI](https://github.com/varphone/rtflow/actions/workflows/ci.yml/badge.svg)](https://github.com/varphone/rtflow/actions/workflows/ci.yml)
[![Release](https://github.com/varphone/rtflow/actions/workflows/release.yml/badge.svg)](https://github.com/varphone/rtflow/releases)
[![crates.io](https://img.shields.io/crates/v/rtflow.svg)](https://crates.io/crates/rtflow)

**通用实时流媒体框架**：一个 Rust workspace，覆盖 RTSP/RTP/RTCP/SRTP、RTMP、SRT、
WebRTC（WHIP/WHEP）、HLS/LL-HLS、DASH、HTTP-FLV/WS-FLV，以及开箱即用的服务端、
客户端 SDK、拉流代理、录制/VOD 与运维面。

- **零转码数据面**：只传递编码后的 `bytes::Bytes`，不解码、不转码；从硬件编码器、
  DMA 缓冲或自定义管线进来的帧，经一次所有权转移即可到达所有订阅端。
- **两种用法**：直接运行单进程 `rtflow-server`（配置/管理台/指标齐全），或作为库嵌入
  自己的服务（门面 crate `rtflow`；workspace 共 35 个 crate，其中 33 个可发布）。
- **面向生产**：有界队列与背压、会话/连接/内存上限、RTCP 质量统计、弱网重传与关键帧
  请求、鉴权与 TLS/SRTP、结构化日志与 Prometheus 指标。
- **嵌入式同样一等公民**：`server-bundle` feature 组合、HiMPP 示例、可裁剪 feature；
  Linux 与 Windows 均有预编译 `rtflow-server`。

当前版本 **1.0.0**（MSRV 1.95）。完整文档入口：[docs/README.md](docs/README.md)。

## 能力总览

| 层 | 能力 |
|---|---|
| **本地设备** | 本机摄像头（V4L2：MJPEG 直通 RTSP/JPEG，NV12/YUYV 交给应用编码器）与麦克风（ALSA → G.711）；默认 640x480@30；`cargo run --example camera_live --features "capture,rtsp-server,logging"` 一键开播 |
| **协议接入** | RTSP 1.0 服务端/客户端（RFC 2326，含 `Range: clock`、505、`Require`、REDIRECT、RTP-Info）；RTMP 推拉流；SRT ingest；WebRTC WHIP 发布 / WHEP 播放（含 DataChannel）；ONVIF 发现；MP4/MKV/TS/WAV 文件源与内置测试源 |
| **媒体分发** | HLS（MPEG-TS live、fMP4 VOD、LL-HLS CMAF parts）、DASH、HTTP-FLV、WS-FLV；录制（崩溃安全分段 + 恢复索引）与 VOD（每会话独立 NPT 游标）；RTSP 组播与 SRTP |
| **服务端能力** | mount 注册与 `dynamic_publishers` 动态发布、按需拉流代理（故障转移/描述缓存/`idle_grace`/热更新）、多协议 gateway 编排、鉴权（Basic/Digest/token/ACL）、连接与字节限流 |
| **运行时** | `Bytes` 零拷贝广播、Element DAG 管线、有界队列与溢出策略、慢消费者隔离、任务监督与有期限 shutdown、可配置 jitter buffer、RTCP NACK 重传缓存、PLI/FIR 关键帧请求 |
| **运维面** | 单进程 `rtflow-server`、TOML 配置与 SIGHUP 热更新、管理控制台（登录/直播/点播/状态）、Prometheus `/metrics`、结构化日志与逐会话排查 |

## 快速开始

### 1. 运行服务端（推荐入口）

```bash
cargo run -p rtflow-server -- --init-config     # 生成 rtflow.toml
cargo run -p rtflow-server -- --config rtflow.toml
```

默认监听：RTSP `8554`、RTMP `1935`、SRT `9000/udp`、HTTP `3000`、WS-FLV `8088`。
配置项、路径注册/发现、录制/VOD、管理 API 与部署见
[服务端指南](docs/guides/server.md)。

预编译二进制（Linux tar.gz / Windows zip，含 sha256）在
[GitHub Releases](https://github.com/varphone/rtflow/releases) 下载：

```bash
./rtflow-server --version
./rtflow-server --config rtflow.toml
```

### 2. 作为库嵌入

```rust,no_run
use bytes::Bytes;
use rtflow::{
    AccessUnit, Codec, MediaDescription, MountConfig, RtspServer, ServerConfig,
    TrackDescription,
};
use std::{sync::Arc, time::Duration};

#[tokio::main]
async fn main() -> rtflow::Result<()> {
    let server = RtspServer::bind(ServerConfig::new("0.0.0.0:8554".parse().unwrap())).await?;
    let mount = server
        .register_mount(
            Arc::from("/camera"),
            MountConfig::Local {
                description: MediaDescription::new(
                    "camera",
                    vec![TrackDescription::h264_video(0, &[], &[], 1920, 1080, 30)],
                ),
            },
        )
        .await?;
    let publisher = mount.publisher()?;
    publisher.try_push(AccessUnit {
        track_id: 0,
        codec: Codec::H264,
        pts: Duration::ZERO,
        dts: None,
        rtp_timestamp: 0,
        is_keyframe: true,
        data: Bytes::from_static(&[0x65, 0x00]),
        nal_offsets: None,
    })?;
    server.shutdown().await
}
```

```toml
# Cargo.toml
rtflow = "1.0"   # 默认 full；嵌入式用 --no-default-features --features server-bundle
```

### 3. 拉流代理与浏览器播放

```toml
[[proxy.mounts]]
path = "/cameras/front"

[[proxy.mounts.upstreams]]
url = "rtsp://admin:secret@192.168.1.10/Streaming/Channels/101"
transport = "tcp"
jitter = { max_delay = "20ms", max_packets = 128, max_reorder_window = 64 }
```

代理在首个下游 PLAY 时拉流，最后一个订阅者离开并超过 `idle_grace` 后停止；
观众加入时通过 RTCP PLI/FIR 请求上游立即出 IDR。浏览器可直接用 WHEP；`webrtc_server` 示例提供 WHIP/WHEP 端点（`/whip/*`、`/whep/*`）：

```bash
cargo run --example webrtc_server --features "webrtc,http-server,rtsp-server"
```

详见 [代理指南](docs/guides/proxy.md) 与 [WebRTC 指南](docs/guides/webrtc.md)。

## 协议与成熟度

| 协议 | 角色 | 成熟度 | 说明 |
|---|---|---|---|
| RTSP 1.0 | 服务端 / 客户端 / 代理 | 生产 | 20+ 方法/传输组合、Digest/Basic、SRTP、组播、`Range: npt`/`clock`；矩阵见 [rtsp-server-matrix.md](docs/architecture/rtsp-server-matrix.md)、[rtsp-client-matrix.md](docs/architecture/rtsp-client-matrix.md) |
| HLS / LL-HLS | 分发 | 生产 | MPEG-TS live、fMP4 VOD、CMAF parts、ETag/304 缓存协商 |
| HTTP-FLV / WS-FLV | 分发 | 生产 | H.264/H.265 + AAC，enhanced-RTMP 封装，浏览器低延迟播放 |
| RTMP | 接入 / 分发 | 可用 | 推拉流、H.264/AAC；OBS 等工具互通 |
| SRT | 接入 / 发布 | 可用 | listener/caller/sender 角色；`full` 默认经 `media-protocols` 启用，裁剪时需显式开启 |
| DASH | 分发 | 可用 | MPD 与分片端点，复用 HLS 切片 |
| WebRTC | 接入 / 分发 | 实验（互操作持续验证） | WHIP 发布、WHEP 播放、WHEP Rust 客户端；ICE/DTLS/SRTP 基于 `webrtc` 0.21，跨 NAT 需 STUN/TURN |
| ONVIF | 发现 | 实验 | WS-Discovery + SOAP 客户端 |

RTMP/SRT/DASH/WebRTC 由 `media-protocols` 聚合（默认 `full` 包含）或各自 feature 开启；ONVIF 由 `onvif-discovery`
提供（同样包含在默认 `full` 中）。上线前按功能做独立评审。RTSP 2.0（RFC 7826）明确不支持（非 1.0 请求返回 505）。

## 架构一览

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

- **35 个 crate**（33 个发布到 crates.io；`rtflow-server` 与 `rtflow-testkit` 不发布），
  依赖只从上层指向下层，由 `cargo xtask check layering` 强制无环。
- 单文件硬上限 800 行；目录结构即模块结构（ADR-0002/0003）。详见
  [架构与扩展约定](docs/architecture/overview.md) 与 [crate 参考](docs/architecture/crates.md)。

## 面向生产

**实时与弱网**

- 接收侧 RTCP NACK：缺口后 15 ms 首发、30 ms 重试、每序列 3 次；UDP/`rtcp-mux`/interleaved
  三条路径，SRTP 会话走 SRTCP。
- 关键帧请求：观众加入或解码失败时同时发送 PLI（RFC 4585）与 FIR（RFC 5104），
  代理向它自己的上游转发；不响应 PLI/FIR 的相机会自然退回按 GOP 出帧。
- SDP `a=ssrc` 预锚定发送端 SSRC（首包前即可拒绝杂包），`a=rtcp-mux` 自动协商。
- 可配置 jitter buffer（每上游/每客户端）、乱序/重复/序号回绕、视频丢包后等待关键帧。

**安全**

- RTSPS（rustls）、SRTP/SRTCP（`RTP/SAVP` + `a=crypto`）、IPv4/IPv6 ACL。
- Basic/Digest（MD5/SHA-256、`qop=auth`、nonce TTL 与重放计数、`stale=true`）、
  Bearer token、per-path 角色 ACL、按路径的 HTTP body 限额。
- 连接/会话/字节/轨道上限，接入防护（每 IP 连接与认证速率），HTTP 响应写超时。

**可观测性**

- Prometheus `/metrics` 与 `/stats`：会话、帧收/发/丢、RTCP SR/RR/NACK、代理状态。
- `tracing` 结构化日志：生命周期 `info`、协议/session `debug`、逐帧 `trace`；
  见 [日志与调试](docs/guides/logging.md)。
- 客户端 `quality_snapshot()`、代理 `ProxyState`、管理台实时状态。

**规模与资源（本机实测，Linux release）**

| 场景 | CPU | RSS |
|---|---|---|
| 1080p30 H.264 相机拉流（仅 ingest） | 1.10% 单核 | 19.2 MB |
| +1 路 WHEP 观众 | 1.65% | 24.2 MB |
| +4 路 WHEP 观众 | 4.65% | 30.5 MB |
| 4 会话 × 2 track（RTSP UDP） | — | 8.2–8.4 MB |
| 50 代理 + 200 路 HLS | — | ~212 MB |

WHEP 起播：首帧约 0.5 s，首关键帧 1.2–1.5 s（取决于编码器 GOP 与是否响应 PLI/FIR）；
稳态 30 fps、jitter 1–2 ms、服务端零丢包。数据与复现方法见
[2026-12 性能审查](docs/audits/2026-12-performance.md)。

## 嵌入式

嵌入式仍是重点场景，但不再是框架的唯一定位：

- `--no-default-features --features server-bundle`：RTSP + TLS + metrics +
  HTTP-FLV + HLS 的最小生产集；
- HiMPP/V4L2 硬件编码帧直接推入 RTSP 的最小路径见
  `crates/rtflow/examples/embedded/ipc_camera.rs` 与
  [嵌入式集成指南](docs/guides/embedded.md)；
- 内存预算、可裁剪 feature 与无依赖测试源（17 种 codec 的真实编码样本）见
  [测试源](docs/guides/test-source.md)。

## 示例

```bash
cargo run --example camera_live --features "capture,rtsp-server,logging"   # 本机摄像头直播
cargo run --example live_stream_demo            # FFmpeg → rtflow → GStreamer 全链路
cargo run --example ipc_camera                  # IPC 双码流 + 网页播放
cargo run --example play_client -- rtsp://127.0.0.1:8554/cam/main
cargo run --example proxy_server -- rtsp://192.168.1.10/live --mount /proxy
cargo run --example live_vod_gateway \
  --features "protocol-gateway,rtsp-server,rtmp,hls,http-flv,file-storage,mp4,mkv,admin"   # RTMP + HLS + VOD + 管理台
```

全部 25 个示例（服务端/客户端/网关/嵌入式/协议联调）见
[示例与联调指南](docs/guides/examples.md)。

## 文档

| 文档 | 内容 |
|---|---|
| [docs/README.md](docs/README.md) | 文档索引、阅读路径、术语与文档规范 |
| [服务端](docs/guides/server.md) · [管理台](docs/guides/admin.md) | `rtflow-server` 配置、路径、录制/VOD、控制台 |
| [代理](docs/guides/proxy.md) · [WebRTC](docs/guides/webrtc.md) | 按需拉流、故障转移、jitter、WHIP/WHEP |
| [文件源/VOD](docs/guides/file-streaming.md) · [绝对时间](docs/guides/absolute-timeline.md) | 容器矩阵、循环/定位、`clock=` 时间轴 |
| [本机摄像头/麦克风](docs/guides/camera.md) | V4L2/ALSA 采集、MJPEG 直通、G.711 音频 |
| [嵌入式](docs/guides/embedded.md) · [测试源](docs/guides/test-source.md) | 交叉编译、内存预算、内置编码源 |
| [架构](docs/architecture/overview.md) · [能力矩阵](docs/architecture/rtsp-server-matrix.md) | 分层、crate 职责、协议口径 |
| [迁移](docs/guides/migration/0.6-to-0.7.md) · [发布](docs/guides/release.md) | 版本升级、发版与回滚 |

## 验证

```bash
cargo test --workspace --all-targets
cargo clippy --workspace --all-targets -- -D warnings
cargo build --examples
./scripts/release-check.sh        # fmt/clippy/tests/doc/布局/依赖/打包/文档链接
```

默认测试使用仓库内确定性媒体夹具，不依赖 FFmpeg/GStreamer；真实互操作测试标记为
`ignored`，由 CI 的 `media-interop` 任务安装工具后强制执行。

## 状态与许可

- 版本：`1.0.0`（1.x 起遵循 SemVer：破坏性变更进入 major；1.0.0 不兼容预发布 0.x 的配置与状态 DB，请全新部署）。MSRV 为
  Rust 1.95（edition 2024），以 CI 的 `msrv` job 为准。
- 平台：Linux 为主要目标；Windows 提供 `rtflow-server` 预编译二进制；嵌入式 Linux/Yocto
  使用 `server-bundle` 功能集。
- 许可：[MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE)。
- 参与：[CONTRIBUTING.md](CONTRIBUTING.md)；漏洞报告：[SECURITY.md](SECURITY.md)；
  变更记录：[CHANGELOG.md](CHANGELOG.md)。
