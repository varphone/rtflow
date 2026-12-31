# rtflow 文档索引

> 适用版本：1.0.x。文档与代码同仓维护，所有命令默认在仓库根目录执行。

## 阅读路径

| 你是 | 从这里开始 |
|---|---|
| 第一次接触 rtflow | 根 [README](../README.md) → [guides/examples.md](guides/examples.md) → [architecture/overview.md](architecture/overview.md) |
| 部署 `rtflow-server` | [guides/server.md](guides/server.md) → [guides/admin.md](guides/admin.md) → [guides/logging.md](guides/logging.md) |
| 接入摄像头 / 做拉流代理 | [guides/camera.md](guides/camera.md) → [guides/proxy.md](guides/proxy.md) → [guides/embedded.md](guides/embedded.md) |
| 改协议 / 加模块 | [architecture/overview.md](architecture/overview.md) → [architecture/decisions/0003-layering-rules.md](architecture/decisions/0003-layering-rules.md) → [guides/testing.md](guides/testing.md) |
| 升级版本 | 对应版本的 [guides/migration/](guides/migration/1.0.md) |
| 发版 | [guides/release.md](guides/release.md) |

## 架构与能力矩阵

| 文档 | 内容 |
|---|---|
| [architecture/overview.md](architecture/overview.md) | 分层、模块职责、数据面与所有权约定 |
| [architecture/crates.md](architecture/crates.md) | workspace 内各 crate 的职责与依赖方向 |
| [architecture/configuration.md](architecture/configuration.md) | 配置文件体系：格式矩阵、优先级、state_dir 文件地图与迁移规则 |
| [architecture/rtsp-server-matrix.md](architecture/rtsp-server-matrix.md) | RTSP 服务端：方法/状态码/传输/SDP/资源上限 |
| [architecture/rtsp-client-matrix.md](architecture/rtsp-client-matrix.md) | RTSP 客户端：方法、传输回退、保活、弱网反馈、发布 |
| [architecture/rtcp-matrix.md](architecture/rtcp-matrix.md) | RTCP：报文类型、复合包校验、反馈与统计 |
| [architecture/webrtc-matrix.md](architecture/webrtc-matrix.md) | WebRTC（WHIP/WHEP）：端点/状态码/编解码/媒体面 |
| [architecture/rtmp-srt-http-matrix.md](architecture/rtmp-srt-http-matrix.md) | RTMP/SRT/HLS/DASH/HTTP-FLV：方向/编解码/加密/限流 |
| [architecture/protocol-codec-matrix.md](architecture/protocol-codec-matrix.md) | 协议 × 编解码 × 方向总矩阵（单一口径） |
| [architecture/features-matrix.md](architecture/features-matrix.md) | Cargo feature 分组、默认开启与裁剪配方 |
| [architecture/third-party-test-matrix.md](architecture/third-party-test-matrix.md) | 外部工具（FFmpeg/GStreamer/竞品）测试入口与前置条件 |
| [architecture/decisions/](architecture/decisions/README.md) | ADR：单发布 crate、文件=模块、分层规则、兼容策略 |

## 使用指南

| 文档 | 内容 |
|---|---|
| [guides/server.md](guides/server.md) | `rtflow-server` 配置、路径注册、部署 |
| [guides/admin.md](guides/admin.md) | 管理控制台：登录、直播/点播管理、Web 播放器 |
| [guides/proxy.md](guides/proxy.md) | RTSP 拉流代理：按需拉流、故障转移、jitter、关键帧转发 |
| [guides/webrtc.md](guides/webrtc.md) | WebRTC 接入：WHEP 播放、WHIP 推流、STUN/TURN |
| [guides/dash.md](guides/dash.md) | DASH 直播输出 |
| [guides/file-streaming.md](guides/file-streaming.md) | 文件源与 VOD：容器/格式矩阵、循环与定位 |
| [guides/shared-memory-push.md](guides/shared-memory-push.md) | 共享内存推流：不集成框架，经 memfd 环向 server 直推编码帧 |
| [guides/absolute-timeline.md](guides/absolute-timeline.md) | 绝对时间进度（NPT/clock）模式 |
| [guides/storage.md](guides/storage.md) | 业务数据、SQLite 与录制索引 |
| [guides/logging.md](guides/logging.md) | 日志级别、字段与排查方法 |
| [guides/embedded.md](guides/embedded.md) | 嵌入式交叉编译、`server-bundle` 功能集、资源预算 |
| [guides/camera.md](guides/camera.md) | 本机摄像头（V4L2）与麦克风（ALSA）采集、格式与排查 |
| [guides/test-source.md](guides/test-source.md) | 内置编码源：codec 覆盖与用法 |
| [guides/examples.md](guides/examples.md) | 示例导航与联调命令 |
| [guides/testing.md](guides/testing.md) | 测试布局、进程级约定、常见「单跑通过整套失败」 |

## 发布与维护

| 文档 | 内容 |
|---|---|
| [guides/release.md](guides/release.md) | 发版流程：门禁、打包、crates.io 限速发布、GitHub Release、回滚 |
| [ops/README.md](ops/README.md) | Prometheus 告警、Grafana 仪表盘、TLS 续期、HA 与备灾运维 |
| [CONTRIBUTING.md](../CONTRIBUTING.md) | 开发环境、提交前检查、模块规则、提交信息 |
| [SECURITY.md](../SECURITY.md) | 支持版本、漏洞报告、安全设计基线 |
| [CHANGELOG.md](../CHANGELOG.md) | 版本变更记录 |

## 迁移指南

| 文档 | 内容 |
|---|---|
| [0.1 → 0.2](guides/migration/0.1-to-0.2.md) · [0.2 → 0.3](guides/migration/0.2-to-0.3.md) | 布局重构、弃用路径、feature 语义 |
| [0.3 → 0.4](guides/migration/0.3-to-0.4.md) · [0.4 → 0.5](guides/migration/0.4-to-0.5.md) | MSRV 与依赖基线、TLS provider、性能与实时性 |
| [0.5 → 0.6](guides/migration/0.5-to-0.6.md) | Arc 化描述、`MetricsRegistry` 填充、pipeline 去 relay |
| [0.6 → 0.7](guides/migration/0.6-to-0.7.md) | Digest `stale`/托管 nonce 校验、505/Date 头、NACK 与 PLI/FIR |
| [0.7 → 0.8](guides/migration/0.7-to-0.8.md) | Gateway HTTP 句柄、RTSP 时间戳归零/鉴权/保活、AmfError::TooDeep、低延时配置 |
| [0.8 → 0.9](guides/migration/0.8-to-0.9.md) | SRT 边界/重连、RTSP Digest/Auto/发布 PAUSE、统一时钟、WHEP 鉴权、RTP 边界 |
| [0.9 → 0.10](guides/migration/0.9-to-0.10.md) | SRT NAK/尾丢包/密钥刷新、RTP 描述符与 MP3/H.263、RTMP 增强、HLS 热重配/过滤、SRTP SSRC 边界 |
| [0.10 → 0.11](guides/migration/0.10-to-0.11.md) | DASH/LL-DASH 热重配与缓存 token、WHIP/file 事件等待、SRT 31 位序号 |
| [0.11 → 0.12](guides/migration/0.11-to-0.12.md) | 事件驱动收尾、RTSP/SRT 性能与正确性、RTCP/API 收口 |
| [0.12 → 0.13](guides/migration/0.12-to-0.13.md) | WebRTC DataChannel 控制面、客户端预协商/重协商、ICE restart 与浏览器验证 |
| [0.12 → 1.0](guides/migration/1.0.md) | schema v1 基线、移除 0.x 兼容导入、只读模式、管理 API 一致性修复 |

## 路线图

| 文档 | 内容 |
|---|---|
| [roadmap/README.md](roadmap/README.md) | 路线图总览与状态约定 |
| [roadmap/client.md](roadmap/client.md) | 客户端 M0–M7 能力清单 |
| [roadmap/proxy.md](roadmap/proxy.md) | 拉流代理完善项 |

## 审计与历史

审计文档是**当时**的审查记录，结论有效期以文内标注为准；不要把旧文里的「未修」当成现状。

| 文档 | 内容 |
|---|---|
| [audits/README.md](audits/README.md) | 审计索引、状态与布局重构后的处置 |
| 2026-12 | [RTSP 一致性](audits/2026-12-rtsp-conformance.md) · [运行时性能](audits/2026-12-performance.md) · [全协议审核](audits/2026-12-full-protocol-performance-audit.md) |
| 2026-12 复核 | [性能与实时性](audits/2026-12-25-performance-audit.md) · [竞品基准](audits/2026-12-26-competitor-benchmark.md) · [live555 互通](audits/2026-12-26-live555-rtsp-conformance.md) |
| 2026-11 | [SRS/MediaMTX 对照](audits/2026-11-live-vod-srs-mediamtx.md) · [重构状态](audits/2026-11-refactor.md) · [发布前审查](audits/2026-11-release-readiness.md) · [SRT/ffmpeg 验证](audits/2026-11-srt-ffmpeg-verification.md) |
| 早期 | [代码](audits/code.md) · [功能](audits/functionality.md) · [可用性](audits/usability.md) · [实时兼容](audits/realtime-compat.md) · [嵌入式资源](audits/embedded-resource.md) · [一期验收](audits/completion.md) |
| [archive/](archive/) | 已完成阶段的计划快照（phase-2、phase-3） |

## 术语约定

文档与代码注释统一使用下表的叫法，避免同一概念多种写法：

| 术语 | 含义 | 不要写成 |
|---|---|---|
| Mount / 挂载点 | 一个可被播放或发布的媒体路径（`/live/cam`） | 频道、通道、stream |
| Publisher / 发布端 | 向 Mount 写入帧的一方（RTSP RECORD、WHIP、RTMP、文件源） | 推流器、输入 |
| Subscriber / 订阅端 | 从 Mount 读取帧的一方（RTSP PLAY、WHEP、HTTP-FLV、HLS） | 拉流器、输出 |
| 拉流代理 | `proxy` 挂载点：由本进程从上游拉流再分发给本地订阅端 | 转发、中继 |
| 关键帧请求 | 通过 RTCP PLI/FIR 请求上游立即出 IDR | PLI 请求、强制关键帧 |
| 接入防护 | `rtflow_security::guard` 的连接/认证限流 | 限流器、防火墙 |
| 绝对时间进度 | `Range: clock=` / NPT 的绝对时间轴模式 | 时间戳模式 |

## 文档规范

- **文件命名**：全部小写 kebab-case；能力矩阵用 `<协议>-<角色>-matrix.md`，审计用 `<YYYY-MM>-<主题>.md`。
- **标题**：每篇一个 `#` 标题，中文为主、英文技术名词保留原文；不再用 `RTSP 1.0 client support matrix` 这类全英文标题。
- **首段**：一句话说明范围与适用版本（如「本文是 RTSP 客户端 1.0 的能力口径清单」）。
- **代码块**：命令标 `bash`，配置标 `toml`，协议报文标 `text`，Rust 标 `rust`。
- **链接**：使用相对路径，链接文字用目标文档标题；重命名或新增文档必须同步更新本索引。
- **表格**：首行表头，分隔行固定 `|---|`；状态列用 ✅/❌/— 或「已修/未修/不适用」。
- **版本**：正文不写死历史版本路径；客户端/服务端能力以 `architecture/*-matrix.md` 为准。

## 维护约定

- 新增文档先在本索引登记，再提交；跨文档引用使用相对链接。
- 审计条目修复后更新 [audits/README.md](audits/README.md) 的状态表，不改写历史结论。
- 阶段计划完成后移入 [archive/](archive/)，不删除历史。
- CI 的 `layout` job 会运行 `cargo xtask check layering`、`check tree`、`check docs` 与
  `check versions`；其中 `check docs` 覆盖 crate/feature 名、旧引用、相对链接/锚点与 H1。
