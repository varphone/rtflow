# 审计索引与状态

> 审计是**当时**的审查快照，路径与结论有效期以文内标注为准。0.3 布局重构后，
> 旧文里的 `src/*.rs` 路径与「未修」结论不要直接当成现状；当前能力以
> [architecture/](../architecture/overview.md) 的矩阵为准。

## 审计列表

| 审计 | 范围 | 状态 |
|---|---|---|
| [2026-12-full-protocol-performance-audit.md](2026-12-full-protocol-performance-audit.md) | 全协议完整性 + 运行性能全面审核（13 面矩阵、5 项修复、backlog） | 本轮已落地修复项见 §1 |
| [2026-12-26-live555-rtsp-conformance.md](2026-12-26-live555-rtsp-conformance.md) | 以 live555 为参考的 RTSP 双向互通、对话探针与鉴权 | 14 通过 / 0 失败 / 4 预期失败 |
| [2026-12-26-competitor-benchmark.md](2026-12-26-competitor-benchmark.md) | 与 SRS / ZLMediaKit / MediaMTX 的延时与 CPU 对比 | 结果与剩余差距见文内 |
| [2026-12-25-performance-audit.md](2026-12-25-performance-audit.md) | 运行时性能、实时性与内存复核（0.13.0 基线） | 本轮优化与实测见文内 |
| [2026-12-rtsp-latency.md](2026-12-rtsp-latency.md) | RTSP 服务端/客户端运行性能与传输延时（数据面/起播/配置面） | 本轮改动与实测见文内 |
| [2026-12-rtsp-conformance.md](2026-12-rtsp-conformance.md) | RTSP 服务端/客户端 RFC 2326 与事实标准一致性 | 已按优先级修复，见「修复状态」 |
| [2026-12-performance.md](2026-12-performance.md) | 运行时性能与实时性（分配/锁/定时器/扇出） | 本轮修复已落地，路线见 §5 |
| [2026-11-live-vod-srs-mediamtx.md](2026-11-live-vod-srs-mediamtx.md) | 推流/直播/点播与 SRS、MediaMTX 对照 | 历史对照 |
| [2026-11-refactor.md](2026-11-refactor.md) | 布局重构与模块收敛 | 历史记录 |
| [2026-11-release-readiness.md](2026-11-release-readiness.md) | 0.4.0 发布前全面审查 | 历史记录 |
| [2026-11-srt-ffmpeg-verification.md](2026-11-srt-ffmpeg-verification.md) | SRT 与 ffmpeg 互操作验证 | 历史记录 |
| [code.md](code.md) | 代码级问题（R1–R25）与修复状态 | 见文内标注 |
| [functionality.md](functionality.md) | 功能完整性/协议矩阵 | 已收敛，遗留项见文内 |
| [usability.md](usability.md) | 可用性 H/M/L 项 | H1–H4 已落地 |
| [realtime-compat.md](realtime-compat.md) | 实时链路兼容性（RT-*） | 多数已修复/列入路线图 |
| [embedded-resource.md](embedded-resource.md) | 嵌入式内存/CPU/二进制尺寸 | P0/P1 已落地 |
| [completion.md](completion.md) | 第一期交付完整性核对 | 历史快照 |

## 布局重构相关（2026-11，0.3）

| 审计条目 | 处置 |
|---|---|
| R23 RTSP keep-alive 无退避 | 已修复：指数退避 + GET_PARAMETER→OPTIONS 降级；回归测试 `client_edge::keep_alive_failures_back_off` |
| RT-7/RT-8 keep-alive 与媒体串行 | 已修复：控制面独立任务 |
| RT-9 冷启动多 RTT | 客户端侧 461 回退复用连接；预热/跳过 DESCRIBE 见 [roadmap/client.md](../roadmap/client.md) |
| RT-17 jitter 轮询 | 已修复：事件驱动 `next_deadline()` + 满队列丢弃 |
| 布局类问题 | 见 [architecture/overview.md](../architecture/overview.md) 与 ADR-0001–0004 |