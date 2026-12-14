# RTCP 能力矩阵（RFC 3550 / 4585 / 5104）

本文是 RTCP 实现（`crates/rtflow-rtcp`）在 0.7 的能力口径清单：报文类型、复合包
校验、反馈与统计。

## 1. 报文类型

| 报文 | 状态 | 说明 |
|---|---|---|
| SR / SR+RR（PT 200） | ✅ | NTP、RTP 时间戳、包/字节计数、report block |
| RR / RR+SR（PT 201） | ✅ | fraction/cumulative loss、EHSN、jitter、LSR/DLSR |
| SDES（PT 202） | ✅ | 任意 item/chunk；报告中带 CNAME |
| BYE（PT 203） | ✅ | 多 SSRC + reason |
| APP（PT 204） | ✅ | subtype、4 字节 name、padded data |
| RTPFB（PT 205） | ✅ | 通用 FCI；NACK（FMT 1）类型化 helper |
| PSFB（PT 206） | ✅ | 通用 FCI；PLI（FMT 1）、FIR（FMT 4）、REMB（FMT 15） |
| XR（PT 207） | ✅ | 通用 extended report block；另有 RTTR/DLRR 类型化构造器 |
| 未知 PT | ✅ | 保留为 `Unknown`，不影响复合包其余部分 |

## 2. 复合包与校验

- 版本 2、32 位对齐、padding、count/body length 校验。
- 复合包必须以 SR/RR 开头（`CompoundPacket::new` 强制；`pub packets` 字段的 struct 字面量构造可绕过，`try_encode` 不复验）。
- report block 上限 31（5 位 count）。
- SDES chunk/item 长度、BYE reason 有界校验。
- 反馈 FCI 与 XR block 必须 32 位对齐且在包内。
- 缩减复合包（reduced-size RTCP）通过 `CompoundPacket::new_reduced` 提供，
  不强制 profile 互操作。

## 3. 统计与反馈

- **接收侧**：包/期望/丢失、EHSN、到达间隔抖动、LSR/DLSR、RTT。
- **`RtcpSession`**：按计划发送 RR + SDES CNAME；`FeedbackSnapshot` 统计 NACK 条目、
  PLI、FIR、APP，并记录最近一次 REMB 码率。
- **服务端**：发布端按 `ServerConfig::rtcp_report_interval`（默认 5 s）发送 SR；
  发布方向回 RR（SDES）；`rtcp_publisher_sender_reports` 暴露已收 SR 数。
- **客户端**（0.7）：接收 RR/SDES；NACK 由缺口驱动（见
  [rtsp-client-matrix.md](rtsp-client-matrix.md)）；关键帧请求发送 PLI + FIR。
- **NACK 重传**：UDP 发送端维护 512 包受保护缓存，按 NACK 重传（SRTP 复用原索引）；
  interleaved 发送端通过 mount 级 NACK 反馈通道使用同一缓存策略。

## 4. 已知边界

| 项 | 现状 |
|---|---|
| `RtcpInterval` 自适应 | 可选；会话默认使用配置的固定间隔 |
| SSRC 冲突 | 检测到冲突，但自动切换/重启留给应用层 |
| XR VoIP 指标块 | 以不透明 XR payload 暴露（RTTR/DLRR 已类型化，其余块仍为不透明 payload） |
| 缩减复合包 | API 可用，未做 profile 互操作验证 |

## 5. 验证入口

```bash
cargo test -p rtflow-rtcp
cargo test -p rtflow --test rtsp          # 会话级 RTCP（SR/RR/NACK/PLI）
cargo test -p rtflow --features srtp --test alloc
```
